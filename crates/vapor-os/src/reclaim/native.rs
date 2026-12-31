// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use rustix::fd::OwnedFd;
use rustix::fs::{self, AtFlags, Dir, FileType, Mode, OFlags, RenameFlags};
use rustix::io::Errno;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::ffi::{CStr, CString};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

type Id = (u64, u64);
type Check<T> = Result<T, &'static str>;
type Handles = fn(&Path, &OwnedFd, &HashSet<Id>) -> Check<()>;

const CHANGED: &str = "The folder or its contents changed. Preview it again.";
const UNKNOWN: &str = "Couldn’t verify the folder. Check the mount and permissions.";
const LEFT: &str = "Inspect the .vapor-reclaim- sibling before trying again.";
const RECENT: &str = "The cache contains recent changes.";
const UNSAFE: &str = "The folder has a link, mount, special file, or shared permissions.";
const PRIVATE: &str = "The cache includes project files, credentials, or a saved app.";
const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

fn id(stat: &fs::Stat) -> Id {
    // Match private_file::directory_identity on Darwin, including signed dev_t.
    #[cfg(target_os = "macos")]
    let device = u64::from(stat.st_dev.cast_unsigned());
    #[cfg(target_os = "linux")]
    let device = stat.st_dev;
    (device, stat.st_ino)
}

fn owned(stat: &fs::Stat, device: u64) -> Check<()> {
    // SAFETY: geteuid only reads this process’s effective user ID.
    if stat.st_uid != unsafe { libc::geteuid() }
        || stat.st_mode & 0o022 != 0
        || id(stat).0 != device
    {
        return Err(UNSAFE);
    }
    Ok(())
}

// Linux bind mounts can keep the same device. Ask the kernel to reject
// mount crossings below the chosen project, including on the deletion pass.
fn child(parent: &OwnedFd, name: &CStr) -> Check<OwnedFd> {
    #[cfg(target_os = "linux")]
    let result = fs::openat2(
        parent,
        name,
        DIR_FLAGS,
        Mode::empty(),
        fs::ResolveFlags::NO_XDEV,
    );
    #[cfg(target_os = "macos")]
    let result = fs::openat(parent, name, DIR_FLAGS, Mode::empty());
    result.map_err(|_| UNKNOWN)
}

fn stat_at(parent: &OwnedFd, name: &CStr) -> Check<fs::Stat> {
    #[cfg(target_os = "linux")]
    {
        let fd = fs::openat2(
            parent,
            name,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
            fs::ResolveFlags::NO_XDEV,
        )
        .map_err(|_| UNKNOWN)?;
        fs::fstat(fd).map_err(|_| UNKNOWN)
    }
    #[cfg(target_os = "macos")]
    fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| UNKNOWN)
}

fn missing(parent: &OwnedFd, name: &CStr) -> bool {
    matches!(
        fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW),
        Err(Errno::NOENT)
    )
}

fn directory_id(fd: &OwnedFd, device: u64) -> Check<Id> {
    let stat = fs::fstat(fd).map_err(|_| UNKNOWN)?;
    owned(&stat, device)?;
    Ok(id(&stat))
}

fn component(part: Component<'_>) -> Check<CString> {
    let Component::Normal(name) = part else {
        return Err(UNSAFE);
    };
    CString::new(name.as_encoded_bytes()).map_err(|_| UNSAFE)
}

fn open_parent(root: &Path, relative: &Path, expected: Id) -> Check<OwnedFd> {
    let mut parts = root.components();
    if parts.next() != Some(Component::RootDir) || root.parent().is_none() {
        return Err(UNSAFE);
    }
    let mut dir = fs::open("/", DIR_FLAGS, Mode::empty()).map_err(|_| UNKNOWN)?;
    for part in parts {
        dir = fs::openat(&dir, component(part)?, DIR_FLAGS, Mode::empty()).map_err(|_| UNKNOWN)?;
    }
    if directory_id(&dir, expected.0)? != expected {
        return Err(CHANGED);
    }
    for part in relative.parent().ok_or(UNSAFE)?.components() {
        dir = child(&dir, &component(part)?)?;
        directory_id(&dir, expected.0)?;
        if [c".git", c".hg", c".svn"]
            .into_iter()
            .any(|name| !missing(&dir, name))
        {
            return Err(PRIVATE);
        }
    }
    Ok(dir)
}

// These names are grounds to decline a recognized cache even when Git
// ignores the whole tree. No file contents enter the preview.
fn protected(name: &CStr) -> bool {
    let Ok(name) = name.to_str() else { return true };
    let lower = name.to_ascii_lowercase();
    let name = lower.as_str();
    matches!(
        name,
        ".git"
            | ".hg"
            | ".svn"
            | ".bzr"
            | ".jj"
            | ".ssh"
            | ".aws"
            | ".gnupg"
            | ".npmrc"
            | ".netrc"
            | "credentials"
            | "id_rsa"
            | "id_ed25519"
            | "cargo.toml"
            | "cargo.lock"
            | "package.swift"
            | "package.json"
            | "go.mod"
            | "pyproject.toml"
            | "pom.xml"
            | "cmakelists.txt"
            | "checkouts"
            | "sourcepackages"
            | "node_modules"
            | "repositories"
    ) || name.starts_with(".env")
        || name.starts_with(".vapor-reclaim-")
        || [
            ".app",
            ".xcodeproj",
            ".xcworkspace",
            ".key",
            ".pem",
            ".p12",
            ".rs",
            ".swift",
        ]
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

#[derive(Eq, PartialEq)]
struct Stamp {
    id: Id,
    mode: fs::RawMode,
    size: i64,
    blocks: u64,
    modified: (i64, u32),
    changed: (i64, u32),
}

impl Stamp {
    fn read(stat: fs::Stat, device: u64) -> Check<Self> {
        owned(&stat, device)?;
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::Directory => {}
            FileType::RegularFile if stat.st_nlink == 1 => {}
            _ => return Err(UNSAFE),
        }
        Ok(Self {
            id: id(&stat),
            mode: stat.st_mode,
            size: stat.st_size,
            blocks: u64::try_from(stat.st_blocks).map_err(|_| UNKNOWN)?,
            modified: (
                stat.st_mtime,
                stat.st_mtime_nsec.try_into().map_err(|_| UNKNOWN)?,
            ),
            changed: (
                stat.st_ctime,
                stat.st_ctime_nsec.try_into().map_err(|_| UNKNOWN)?,
            ),
        })
    }

    fn directory(&self) -> bool {
        FileType::from_raw_mode(self.mode) == FileType::Directory
    }
}

#[derive(Eq, PartialEq)]
struct Entry {
    stamp: Stamp,
    children: BTreeMap<CString, Entry>,
}

#[derive(Default)]
struct Scan {
    worktree: bool,
    latest: u64,
    ids: HashSet<Id>,
    bytes: u64,
}

impl Scan {
    fn read(
        &mut self,
        parent: &OwnedFd,
        name: &CStr,
        device: u64,
        cutoff: (i64, u32),
        depth: usize,
    ) -> Check<Entry> {
        if self.ids.len() >= 100_000 || depth > 48 {
            return Err("The folder exceeds 100,000 entries or 48 levels.");
        }
        let stamp = Stamp::read(stat_at(parent, name)?, device)?;
        if stamp.modified > cutoff {
            return Err(RECENT);
        }
        if self.worktree {
            let (secs, nanos) = stamp.modified.max(stamp.changed);
            let secs = u64::try_from(secs).map_err(|_| UNKNOWN)?;
            self.latest = self.latest.max(secs + u64::from(nanos != 0));
        }
        if !self.ids.insert(stamp.id) {
            return Err(UNSAFE);
        }
        let mut children = BTreeMap::new();
        if stamp.directory() {
            let dir = child(parent, name)?;
            if directory_id(&dir, device)? != stamp.id {
                return Err(CHANGED);
            }
            for item in Dir::read_from(&dir).map_err(|_| UNKNOWN)? {
                let item = item.map_err(|_| UNKNOWN)?;
                let child_name = item.file_name();
                if matches!(child_name.to_bytes(), b"." | b"..") {
                    continue;
                }
                if !self.worktree && protected(child_name) {
                    return Err(PRIVATE);
                }
                let entry = self.read(&dir, child_name, device, cutoff, depth + 1)?;
                if children.insert(child_name.to_owned(), entry).is_some() {
                    return Err(CHANGED);
                }
            }
            if Stamp::read(fs::fstat(&dir).map_err(|_| UNKNOWN)?, device)? != stamp {
                return Err(CHANGED);
            }
        } else {
            self.bytes = self
                .bytes
                .checked_add(stamp.blocks.checked_mul(512).ok_or(UNKNOWN)?)
                .ok_or(UNKNOWN)?;
        }
        Ok(Entry { stamp, children })
    }
}

impl Entry {
    // A worktree must contain exactly the regular files in the index and
    // its Git pointer. Match every directory too, including empty ones.
    fn tracked(&self, prefix: &Path, files: &mut HashSet<PathBuf>) -> Check<()> {
        const EXTRA: &str = "The worktree contains files or folders outside the Git index.";
        if !self.stamp.directory() {
            return files.remove(prefix).then_some(()).ok_or(EXTRA);
        }
        if self.children.is_empty() {
            return Err(EXTRA);
        }
        for (name, child) in &self.children {
            child.tracked(&prefix.join(name.to_str().map_err(|_| EXTRA)?), files)?;
        }
        Ok(())
    }

    // A worktree registration is private to one linked checkout. A lock,
    // pending Git operation, private ref, or unknown layout keeps it intact.
    fn registration(&self) -> Check<()> {
        const KEEP: &str = "The worktree is locked, busy, or has extra Git metadata.";
        for name in [c"HEAD", c"index", c"commondir", c"gitdir"] {
            if !self.children.contains_key(name) {
                return Err(KEEP);
            }
        }
        for (name, child) in &self.children {
            match name.to_bytes() {
                b"HEAD" | b"index" | b"gitdir" | b"commondir" | b"ORIG_HEAD"
                | b"COMMIT_EDITMSG" | b"FETCH_HEAD"
                    if !child.stamp.directory() => {}
                b"logs"
                    if child.stamp.directory()
                        && child.children.iter().all(|(n, file)| {
                            n.as_bytes() == b"HEAD" && !file.stamp.directory()
                        }) => {}
                b"refs" if child.stamp.directory() && child.children.is_empty() => {}
                _ => return Err(KEEP),
            }
        }
        Ok(())
    }

    fn hash(&self, hash: &mut Sha256) {
        let s = &self.stamp;
        hash.update(s.id.0.to_le_bytes());
        hash.update(s.id.1.to_le_bytes());
        hash.update(s.mode.to_le_bytes());
        hash.update(s.size.to_le_bytes());
        hash.update(s.blocks.to_le_bytes());
        for (sec, nanos) in [s.modified, s.changed] {
            hash.update(sec.to_le_bytes());
            hash.update(nanos.to_le_bytes());
        }
        hash.update((self.children.len() as u64).to_le_bytes());
        for (name, child) in &self.children {
            hash.update(name.as_bytes_with_nul());
            child.hash(hash);
        }
    }

    // Remove only reviewed names. A late addition makes rmdir fail and
    // leaves the rest in the staging folder for the person to inspect.
    fn remove(&self, parent: &OwnedFd, name: &CStr, started: &mut bool) -> Check<()> {
        let device = self.stamp.id.0;
        if Stamp::read(stat_at(parent, name)?, device)? != self.stamp {
            return Err(CHANGED);
        }
        let flags = if self.stamp.directory() {
            let dir = child(parent, name)?;
            if Stamp::read(fs::fstat(&dir).map_err(|_| UNKNOWN)?, device)? != self.stamp {
                return Err(CHANGED);
            }
            for (child_name, entry) in &self.children {
                entry.remove(&dir, child_name, started)?;
            }
            if id(&stat_at(parent, name)?) != self.stamp.id {
                return Err(CHANGED);
            }
            AtFlags::REMOVEDIR
        } else {
            AtFlags::empty()
        };
        fs::unlinkat(parent, name, flags).map_err(|_| LEFT)?;
        *started = true;
        Ok(())
    }
}

enum Contents<'a> {
    Cache,
    Tracked(&'a [&'a str]),
    Registration,
}

/// One preview of the folder and its parent. No file contents are copied.
pub struct Candidate {
    root: PathBuf,
    relative: PathBuf,
    project: Id,
    parent: Id,
    leaf: CString,
    stage: CString,
    cutoff: (i64, u32),
    scan: Scan,
    tree: Entry,
    handles: Handles,
}

/// The caller supplies an exact, approved relative directory below the
/// selected checkout. Neither shell parsing nor glob expansion takes place.
pub fn inspect(
    root: &Path,
    relative: &Path,
    expected_root: Id,
    cutoff: SystemTime,
) -> Check<Candidate> {
    inspect_with(
        root,
        relative,
        expected_root,
        cutoff,
        super::handles::check,
        Contents::Cache,
    )
}

/// The caller verifies the branch, commit, index, and clean status. Refuse
/// every extra entry, even when Git would silently discard an ignored file.
pub fn inspect_worktree(at: &Path, expected: Id, tracked: &[&str]) -> Check<Candidate> {
    let candidate = linked(at, Contents::Tracked(tracked))?;
    if candidate.tree.stamp.id != expected {
        return Err(CHANGED);
    }
    Ok(candidate)
}

/// Inspect only the linked copy's administrative directory. Its parent
/// and all shared objects, branches, and other registrations stay in place.
pub fn inspect_registration(at: &Path) -> Check<Candidate> {
    let parent = at.parent().ok_or(UNSAFE)?;
    if !parent.ends_with(".git/worktrees") {
        return Err(UNSAFE);
    }
    linked(at, Contents::Registration)
}

fn linked(at: &Path, contents: Contents<'_>) -> Check<Candidate> {
    let root = at.parent().ok_or(UNSAFE)?;
    let parent =
        crate::private_file::directory_identity(&root.symlink_metadata().map_err(|_| UNKNOWN)?)
            .ok_or(UNKNOWN)?;
    let leaf = Path::new(at.file_name().ok_or(UNSAFE)?);
    inspect_with(
        root,
        leaf,
        parent,
        SystemTime::now(),
        super::handles::check,
        contents,
    )
}

fn inspect_with(
    root: &Path,
    relative: &Path,
    project: Id,
    cutoff: SystemTime,
    handles: Handles,
    contents: Contents<'_>,
) -> Check<Candidate> {
    let seconds = cutoff.duration_since(UNIX_EPOCH).map_err(|_| UNKNOWN)?;
    let cutoff = (
        seconds.as_secs().try_into().map_err(|_| UNKNOWN)?,
        seconds.subsec_nanos(),
    );
    let leaf = component(relative.components().next_back().ok_or(UNSAFE)?)?;
    let stage = CString::new(format!(
        ".vapor-reclaim-{}",
        leaf.to_str().map_err(|_| UNSAFE)?
    ))
    .map_err(|_| UNSAFE)?;
    let parent = open_parent(root, relative, project)?;
    if !missing(&parent, &stage) {
        return Err(LEFT);
    }
    let mut scan = Scan {
        worktree: !matches!(contents, Contents::Cache),
        ..Scan::default()
    };
    let tree = scan.read(&parent, &leaf, project.0, cutoff, 0)?;
    if !tree.stamp.directory() {
        return Err(UNSAFE);
    }
    if matches!(contents, Contents::Registration) {
        tree.registration()?;
    }
    if let Contents::Tracked(tracked) = contents {
        let mut names = HashSet::from([PathBuf::from(".git")]);
        for name in tracked {
            let path = Path::new(name);
            if path
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
                || !names.insert(path.to_owned())
            {
                return Err(UNSAFE);
            }
        }
        tree.tracked(Path::new(""), &mut names)?;
        if !names.is_empty() {
            return Err(CHANGED);
        }
    }
    handles(root, &parent, &scan.ids)?;
    Ok(Candidate {
        root: root.to_owned(),
        relative: relative.to_owned(),
        project,
        parent: directory_id(&parent, project.0)?,
        leaf,
        stage,
        cutoff,
        scan,
        tree,
        handles,
    })
}

impl Candidate {
    /// Was this regular file already in the snapshot's state by the given
    /// time? Moving or replacing a Git pointer changes its inode timestamps.
    pub fn unchanged_by(&self, name: &CStr, seconds: u64) -> bool {
        self.tree.children.get(name).is_some_and(|entry| {
            let stamp = &entry.stamp;
            let (sec, nanos) = stamp.modified.max(stamp.changed);
            !stamp.directory()
                && u64::try_from(sec).is_ok_and(|s| s + u64::from(nanos != 0) <= seconds)
        })
    }

    /// Latest worktree modification or metadata change, rounded up.
    pub fn latest_secs(&self) -> u64 {
        self.scan.latest
    }

    fn rescan(&self, parent: &OwnedFd, name: &CStr) -> Check<Entry> {
        Scan {
            worktree: self.scan.worktree,
            ..Scan::default()
        }
        .read(parent, name, self.project.0, self.cutoff, 0)
    }

    /// Allocated bytes of regular files. Snapshots and clones can share blocks.
    pub fn bytes(&self) -> u64 {
        self.scan.bytes
    }

    /// A stable digest of names, identities, sizes, modes, and timestamps.
    pub fn fingerprint(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(self.relative.as_os_str().as_encoded_bytes());
        hash.update([0]);
        for (device, inode) in [self.project, self.parent] {
            hash.update(device.to_le_bytes());
            hash.update(inode.to_le_bytes());
        }
        self.tree.hash(&mut hash);
        format!("{:x}", hash.finalize())
    }

    fn parent(&self) -> Check<OwnedFd> {
        let dir = open_parent(&self.root, &self.relative, self.project)?;
        if directory_id(&dir, self.project.0)? != self.parent {
            return Err(CHANGED);
        }
        Ok(dir)
    }

    /// Recheck a related registration before removing any working files.
    pub fn verify(&self) -> Check<()> {
        let parent = self.parent()?;
        (self.handles)(&self.root, &parent, &self.scan.ids)?;
        if self.rescan(&parent, &self.leaf)? != self.tree {
            return Err(CHANGED);
        }
        Ok(())
    }

    /// The callback checks the project before staging and again before
    /// deletion. Neither the move nor its rollback may replace another name.
    pub fn apply(mut self, mut recheck: impl FnMut() -> Check<()>) -> Check<()> {
        self.verify()?;
        recheck()?;
        let parent = self.parent()?;
        if Stamp::read(stat_at(&parent, &self.leaf)?, self.project.0)? != self.tree.stamp {
            return Err(CHANGED);
        }
        let rename = |src: &CStr, dest: &CStr| {
            fs::renameat_with(&parent, src, &parent, dest, RenameFlags::NOREPLACE)
        };
        rename(&self.leaf, &self.stage).map_err(|_| LEFT)?;
        let mut started = false;
        let mut remove = || {
            (self.handles)(&self.root, &parent, &self.scan.ids)?;
            let current = self.rescan(&parent, &self.stage)?;
            // Only the staged directory's change time moves with the rename.
            self.tree.stamp.changed = current.stamp.changed;
            if current != self.tree {
                return Err(CHANGED);
            }
            recheck()?;
            if !missing(&self.parent()?, &self.leaf)
                || Stamp::read(stat_at(&parent, &self.stage)?, self.project.0)? != self.tree.stamp
            {
                return Err(CHANGED);
            }
            self.tree.remove(&parent, &self.stage, &mut started)
        };
        if let Err(why) = remove() {
            if !started
                && stat_at(&parent, &self.stage).is_ok_and(|s| id(&s) == self.tree.stamp.id)
                && rename(&self.stage, &self.leaf).is_ok()
            {
                return Err(why);
            }
            return Err(LEFT);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
