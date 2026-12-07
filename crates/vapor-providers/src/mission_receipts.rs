//! Private host files join a wrapper's verified transcript identity to one Mission pass.
use serde::{Deserialize, Serialize};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use vapor_proto::LeaseToken;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Source {
    pub harness: String,
    pub id: String,
    pub path: PathBuf,
}

pub fn run_dir(home: &Path, run: &str) -> io::Result<PathBuf> {
    if !run
        .strip_prefix("mission-")
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Mission pass ID",
        ));
    }
    Ok(home.join(".local/state/vapor/mission-runs").join(run))
}

fn private_directory(path: &Path) -> io::Result<()> {
    DirBuilder::new().mode(0o700).recursive(true).create(path)?;
    let metadata = path.symlink_metadata()?;
    if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Mission pass directory must be private",
        ));
    }
    Ok(())
}

/// Publish a fully written immutable file. Power loss cannot leave half a receipt.
pub(crate) fn publish(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing receipt directory"))?;
    let temporary = parent.join(format!(".write-{:032x}", rand::random::<u128>()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::hard_link(&temporary, path)?;
        File::open(parent)?.sync_all()
    })();
    let _ = fs::remove_file(temporary);
    result
}

pub fn prepare(home: &Path, run: &str) -> io::Result<()> {
    let dir = run_dir(home, run)?;
    private_directory(&dir)?;
    let token = format!(
        "{:032x}{:032x}",
        rand::random::<u128>(),
        rand::random::<u128>()
    );
    match publish(&dir.join("capability"), token.as_bytes()) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => capability(home, run).map(drop),
        result => result,
    }
}

pub fn capability(home: &Path, run: &str) -> io::Result<String> {
    let path = run_dir(home, run)?.join("capability");
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.len() != 64 || meta.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::other("invalid Mission pass capability file"));
    }
    fs::read_to_string(path)
}

pub fn checkpointed(home: &Path, run: &str) -> bool {
    run_dir(home, run).is_ok_and(|d| d.join("checkpoint").is_file())
}

fn mark(path: &Path) -> io::Result<()> {
    if path.is_file() {
        return Ok(());
    }
    match publish(path, b"1") {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        result => result,
    }
}

pub fn mark_checkpoint(home: &Path, run: &str) -> io::Result<()> {
    mark(&run_dir(home, run)?.join("checkpoint"))
}

pub fn start_segment(home: &Path, run: &str, token: LeaseToken) -> io::Result<()> {
    mark(&run_dir(home, run)?.join(format!("segment-{}", token.0)))
}

pub fn observe(home: &Path, run: &str, token: LeaseToken, source: &Source) -> io::Result<()> {
    let dir = run_dir(home, run)?;
    let path = dir.join(format!("source-{}", token.0));
    let bytes = serde_json::to_vec(source)?;
    if let Ok(previous) = fs::read(&path) {
        if previous != bytes {
            mark(&dir.join("ambiguous"))?;
        }
        return Ok(());
    }
    match publish(&path, &bytes) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if fs::read(path)? != bytes {
                mark(&dir.join("ambiguous"))?;
            }
            Ok(())
        }
        result => result,
    }
}

pub fn sources(home: &Path, run: &str) -> io::Result<Option<Vec<(LeaseToken, Source)>>> {
    let dir = run_dir(home, run)?;
    if dir.join("ambiguous").exists() {
        return Ok(None);
    }
    let mut result = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(token) = name.to_str().and_then(|n| n.strip_prefix("segment-")) else {
            continue;
        };
        let path = dir.join(format!("source-{token}"));
        let Ok(token) = token.parse::<u64>() else {
            return Ok(None);
        };
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return Ok(None);
        };
        if !meta.is_file() || meta.len() > 16384 || result.len() >= 128 {
            return Ok(None);
        }
        result.push((LeaseToken(token), serde_json::from_slice(&fs::read(path)?)?));
    }
    Ok((!result.is_empty()).then_some(result))
}

pub fn claim_wrapper(home: &Path, run: &str, pid: u32) -> io::Result<()> {
    if pid == 0 {
        return Err(io::Error::other("missing wrapper process"));
    }
    publish(
        &run_dir(home, run)?.join("wrapper"),
        pid.to_string().as_bytes(),
    )
}

const FENCED: &[u8] = b"fenced-before-start";

pub fn wrapper_claimed(home: &Path, run: &str) -> io::Result<bool> {
    match fs::read(run_dir(home, run)?.join("wrapper")) {
        Ok(receipt) => Ok(receipt != FENCED),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// Win the same immutable gate as /context, or recognize an earlier recovery
/// that won it and crashed before refunding SQLite. A recorded PID, including
/// a dead or reused one, always belongs to the original wrapper.
pub fn fence_unstarted_wrapper(home: &Path, run: &str) -> io::Result<bool> {
    let path = run_dir(home, run)?.join("wrapper");
    match fs::read(&path) {
        Ok(receipt) => return Ok(receipt == FENCED),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    match publish(&path, FENCED) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(fs::read(path)? == FENCED),
        Err(err) => Err(err),
    }
}

pub fn finish_wrapper(home: &Path, run: &str, pid: u32, success: bool) -> io::Result<()> {
    let dir = run_dir(home, run)?;
    if fs::read_to_string(dir.join("wrapper"))? != pid.to_string() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Mission pass has another wrapper",
        ));
    }
    publish(
        &dir.join("finished"),
        if success { b"ok" } else { b"failed" },
    )
}

pub fn finished(home: &Path, run: &str) -> Option<bool> {
    match fs::read(run_dir(home, run).ok()?.join("finished"))
        .ok()?
        .as_slice()
    {
        b"ok" => Some(true),
        b"failed" => Some(false),
        _ => None,
    }
}

pub fn record_rex(home: &Path, run: &str, session: &str, block: &str) -> io::Result<()> {
    publish(
        &run_dir(home, run)?.join("rex"),
        &serde_json::to_vec(&(session, block))?,
    )
}

pub fn rex_identity(home: &Path, run: &str) -> Option<(String, String)> {
    serde_json::from_slice(&fs::read(run_dir(home, run).ok()?.join("rex")).ok()?).ok()
}
