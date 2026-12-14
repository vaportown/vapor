// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A local, person-only backup. No daemon request, account lookup, import, or
//! launch occurs here. Only a completely verified quarantine can be published.

mod database;
mod stream;

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::{NamedTempFile, TempDir};
use vapor_files::backup::{self, Capture, Inventory};
use vapor_os::{
    object_dir::ObjectDir,
    private_file::{self, Create},
};
use zeroize::Zeroizing;

const HELP: &str = "Back up the local Vapor database and file library.

  vapor backup create --to <new-file> --key-file <new-key-file>
  vapor backup verify --from <file> --key-file <key-file>
  vapor backup restore --from <file> --key-file <key-file> --to <new-folder>

Run from your own terminal. Create generates a new private key for each
backup. Use separate folders for the encrypted backup and the key, both
outside the Vapor data folder. Losing either file prevents recovery.
Anyone with both can read your data.

The copy includes unsent edits, database secrets, and every file in the
library, including trash, files held for review, and imported transcripts.
It skips purged objects, loose files, external credentials, the separate
Apps library, search.db, and the original transcript folders. Deleting
something later leaves it in the backup.

Create and verify need room for one private database copy in temporary
storage. Restore needs room for the database and files. Use trusted local
storage. A crash can leave a private temporary copy behind.

Restore checks every file and writes plaintext to a new quarantine folder.
It never replaces your live store, restores the session-view witness, syncs
edits, or starts work. Read RECOVERY.txt before using recovered data.";

const RECOVERY: &str = "This private folder holds a recovered copy of your local data.

Inspect quarantined.sqlite with a read-only SQLite viewer. The files folder,
when present, belongs to this database and contains the original file bytes.
Keep this folder private. The backup key does not protect this plaintext.

Keep this copy separate from any running host. Do not point a daemon at it
or copy it over live data. The independent session-view witness and its
journals are deliberately absent. Never restore an old witness with this
database. Doing so can revive withdrawn grants.

Before moving edits to a live host, reconcile later edits and deletions,
device identity, clock, group keys, current permissions, and previous sends
or launches. Review pending work on the original host if available. A
backup cannot tell you whether an outside action has already happened.

This folder excludes external credentials, raw transcript folders, the
separate Apps library, search.db, and files purged before capture. It
includes imported transcripts, files held for review, and trash.";

const USAGE: &str = "run vapor backup --help for command usage";

#[derive(Debug, Eq, PartialEq)]
enum Action<'a> {
    Create {
        archive: &'a str,
        key: &'a str,
    },
    Read {
        archive: &'a str,
        key: &'a str,
        restore: Option<&'a str>,
    },
}

fn parse(args: &[String]) -> Result<Option<Action<'_>>, &'static str> {
    let Some((cmd, flags)) = args.split_first() else {
        return Ok(None);
    };
    if (matches!(cmd.as_str(), "-h" | "--help" | "help") && flags.is_empty())
        || matches!(flags, [arg] if matches!(arg.as_str(), "-h" | "--help"))
    {
        return Ok(None);
    }
    let (mut from, mut to, mut key) = (None, None, None);
    for pair in flags.chunks(2) {
        let [flag, path] = pair else {
            return Err(USAGE);
        };
        if path.is_empty() || path.starts_with('-') {
            return Err(USAGE);
        }
        let slot = match flag.as_str() {
            "--from" => &mut from,
            "--to" => &mut to,
            "--key-file" => &mut key,
            _ => return Err(USAGE),
        };
        if slot.replace(path.as_str()).is_some() {
            return Err(USAGE);
        }
    }
    let key = key.ok_or(USAGE)?;
    Ok(Some(match (cmd.as_str(), from, to) {
        ("create", None, Some(archive)) => Action::Create { archive, key },
        ("verify", Some(archive), None) | ("restore", Some(archive), Some(_)) => Action::Read {
            archive,
            key,
            restore: to,
        },
        _ => return Err(USAGE),
    }))
}

pub(crate) fn run(args: &[String]) -> Result<i32, String> {
    let Some(action) = parse(args)? else {
        println!("{HELP}");
        return Ok(0);
    };
    let home = crate::client::local_history_home("Local backup")?;
    if !home.is_absolute() {
        return Err("local backup requires an absolute home folder".into());
    }
    let path = vapor_store::default_vapor_db_path(&home);
    let data = path.parent().ok_or("missing local data folder")?;
    let summary = execute(data, action).map_err(|err| {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            "the backup or its source was cut short".to_owned()
        } else {
            format!("backup failed. {err}")
        }
    })?;
    println!("{summary}");
    Ok(0)
}

fn execute(data: &Path, action: Action<'_>) -> io::Result<String> {
    match action {
        Action::Create { archive, key } => {
            let archive = new_path(archive, data)?;
            let key = new_path(key, data)?;
            if vapor_os::object_dir::same_file(
                &File::open(archive.parent().unwrap())?,
                &File::open(key.parent().unwrap())?,
            )? {
                return Err(io::Error::other(
                    "choose separate folders for the backup and key",
                ));
            }
            let receipt = create(data, &archive, &key)?;
            Ok(format!(
                "Created and verified an encrypted backup. {receipt}\nKeep the recovery key separate. Losing it prevents recovery."
            ))
        }
        Action::Read {
            archive,
            key,
            restore,
        } => {
            let key = load_key(&resolve(key)?)?;
            let archive = open_regular(&resolve(archive)?)?;
            let target = restore.map(|dir| new_path(dir, data)).transpose()?;
            let receipt = check(archive, &key, target.as_deref())?;
            Ok(if target.is_some() {
                format!(
                    "Recovered a private plaintext copy in quarantine. {receipt}\nRead RECOVERY.txt before using the data. Keep it away from running hosts."
                )
            } else {
                format!("Verified the encrypted backup. {receipt}")
            })
        }
    }
}

/// Canonicalize only the parent. A symlink at the final name is always refused.
fn resolve(raw: &str) -> io::Result<PathBuf> {
    let path = Path::new(raw);
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("expected a file or folder name"))?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(parent.canonicalize()?.join(name))
}

fn new_path(raw: &str, data: &Path) -> io::Result<PathBuf> {
    let path = resolve(raw)?;
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
        Ok(_) => {
            return Err(io::Error::other(
                "choose a new destination, the name is taken",
            ));
        }
    }
    // A replacement host may not have a data directory yet. Resolve through
    // the deepest directory that exists, including platform aliases like /var.
    let mut ancestor = data;
    while !ancestor.try_exists()? {
        ancestor = ancestor
            .parent()
            .ok_or_else(|| io::Error::other("unknown data folder"))?;
    }
    let live = ancestor
        .canonicalize()?
        .join(data.strip_prefix(ancestor).unwrap());
    if path.starts_with(&live) || live.starts_with(&path) {
        return Err(io::Error::other(
            "choose a destination outside the live Vapor data folder",
        ));
    }
    Ok(path)
}

fn open_regular(path: &Path) -> io::Result<File> {
    private_file::open_regular_below(path.parent().unwrap(), path.file_name().unwrap().as_ref())
}

fn load_key(path: &Path) -> io::Result<Zeroizing<[u8; 32]>> {
    let mut file = open_regular(path)?;
    if !private_file::owned_private_regular(&file)? || file.metadata()?.len() != 32 {
        return Err(io::Error::other(
            "use the original 32-byte recovery key in a private file you own",
        ));
    }
    let mut key = Zeroizing::new([0; 32]);
    file.read_exact(&mut *key)?;
    Ok(key)
}

fn scratch(parent: Option<&Path>) -> io::Result<TempDir> {
    let mut builder = tempfile::Builder::new();
    builder
        .prefix(".vapor-private-")
        .permissions(private_file::directory_permissions()?);
    let temp = match parent {
        Some(parent) => builder.tempdir_in(parent),
        None => builder.tempdir(),
    }?;
    if private_file::is_private(&temp.path().symlink_metadata()?) != Some(true) {
        return Err(io::Error::other(
            "the destination must support private folders",
        ));
    }
    Ok(temp)
}

fn stage(target: &Path) -> io::Result<NamedTempFile> {
    let file = NamedTempFile::new_in(target.parent().unwrap())?;
    if !private_file::owned_private_regular(file.as_file())? {
        return Err(io::Error::other(
            "the destination must support private files",
        ));
    }
    Ok(file)
}

fn publish(file: NamedTempFile, target: &Path) -> io::Result<()> {
    file.persist_noclobber(target).map_err(|err| err.error)?;
    File::open(target.parent().unwrap())?.sync_all()
}

fn create(data: &Path, archive: &Path, key_path: &Path) -> io::Result<Receipt> {
    let dir = data.canonicalize()?;
    let mut bundle = stage(archive)?;
    let key = stream::fresh_key()?;
    let mut output = stream::Seal::new(bundle.as_file_mut(), &key)?;
    let temp = scratch(None)?;
    let scratch = temp.path().canonicalize()?;
    let files = Capture::lock(&dir)?;
    let created = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs();
    output.write_all(&created.to_be_bytes())?;
    let snapshot = database::capture(&dir, &scratch, &mut output)?;
    let inventory = files.write(&snapshot.db, &mut output)?;
    output.finish()?;
    bundle.as_file().sync_all()?;
    let receipt = Receipt::new(
        created,
        snapshot,
        inventory,
        bundle.as_file().metadata()?.len(),
    );
    temp.close()?;

    let mut key_file = stage(key_path)?;
    key_file.write_all(&*key)?;
    key_file.as_file().sync_all()?;
    let saved_key = load_key(key_file.path())?;
    // Read both staged files back before publishing either. Publish the key
    // first so even a crash cannot expose a finished archive without its key.
    let verified = check(bundle.reopen()?, &saved_key, None)?;
    if verified != receipt {
        return Err(io::Error::other(
            "backup totals changed during verification",
        ));
    }
    publish(key_file, key_path)?;
    publish(bundle, archive).map_err(|_| io::Error::other("the key was saved, but backup publication could not be confirmed. Check both paths before retrying"))?;
    Ok(receipt)
}

fn check(archive: File, key: &[u8; 32], target: Option<&Path>) -> io::Result<Receipt> {
    let length = archive.metadata()?.len();
    let mut input = stream::Open::new(archive, key)?;
    let created = database::read_u64(&mut input)?;
    let temp = scratch(target.and_then(Path::parent))?;
    let dir = temp.path().canonicalize()?;
    let snapshot = database::recover(&dir, &mut input, length)?;
    let inventory = backup::recover(&dir, &snapshot.db, &mut input, target.is_some())?;
    input.finish()?;
    let receipt = Receipt::new(created, snapshot, inventory, length);
    if let Some(target) = target {
        let mut guide = private_file::open(&dir.join("RECOVERY.txt"), Create::New)?;
        writeln!(guide, "{RECOVERY}\n\n{receipt}")?;
        guide.sync_all()?;
        File::open(&dir)?.sync_all()?;
        ObjectDir::publish_sibling(
            target.parent().unwrap(),
            dir.file_name().unwrap(),
            target.file_name().unwrap(),
        )?;
        let _ = temp.keep();
    } else {
        temp.close()?;
    }
    Ok(receipt)
}

#[derive(Debug, Eq, PartialEq)]
struct Receipt {
    created: u64,
    pending: u64,
    database_bytes: u64,
    inventory: Inventory,
    archive_bytes: u64,
}

impl Receipt {
    fn new(
        created: u64,
        snapshot: database::Snapshot,
        inventory: Inventory,
        archive_bytes: u64,
    ) -> Self {
        Self {
            created,
            pending: snapshot.pending,
            database_bytes: snapshot.bytes,
            inventory,
            archive_bytes,
        }
    }
}

impl std::fmt::Display for Receipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Snapshot time {} (Unix seconds).\nDatabase bytes {}. Pending edits {}. Files {} ({} in trash). File bytes {}. Backup bytes {}.",
            self.created,
            self.database_bytes,
            self.pending,
            self.inventory.files,
            self.inventory.trash,
            self.inventory.bytes,
            self.archive_bytes
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parser_requires_one_explicit_key_path_and_exact_destinations() {
        let parsed = |args: &str| {
            parse(
                &args
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect::<Vec<_>>(),
            )
            .is_ok()
        };
        assert!(parsed("create --key-file key --to copy"));
        assert!(parsed("restore --to fresh --from copy --key-file key"));
        for bad in [
            "create --to archive --key secret",
            "create --to first --to second --key-file key",
            "restore --from copy --key-file key",
            "verify --from copy --key-file key --to fresh",
            "create --to --key-file key",
            "restore --from copy --key-file key --to",
        ] {
            assert!(!parsed(bad));
        }
    }
}
