// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Files and folders only the person running Vapor can read.
//!
//! On Unix a private folder is created with mode 0700 and a private file with mode 0600.
//! Private files and directories on Windows use an explicit per-user ACL.

use std::fs::{File, Metadata};
use std::io;
use std::path::Path;

pub mod profile;

#[cfg(unix)]
mod copy_tree;
#[cfg(windows)]
pub(crate) mod windows;
#[cfg(windows)]
pub use windows::hold_private_dir;

/// The outcome of copying regular files without replacing anything.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TreeCopy {
    pub copied: usize,
    pub kept: usize,
    pub skipped: usize,
}

/// A copy made for a launch that may be declined. Dropping it takes back only
/// unchanged additions. Keep it after the destination accepts the conversation.
#[derive(Default)]
pub struct StagedTreeCopy {
    report: TreeCopy,
    #[cfg(unix)]
    created: Vec<copy_tree::Created>,
}

impl StagedTreeCopy {
    pub fn keep(self) -> TreeCopy {
        #[cfg(unix)]
        {
            let mut kept = self;
            kept.created.clear();
            kept.report
        }
        #[cfg(not(unix))]
        {
            self.report
        }
    }
}

impl Drop for StagedTreeCopy {
    fn drop(&mut self) {
        #[cfg(unix)]
        for entry in self.created.drain(..).rev() {
            entry.take_back();
        }
    }
}

/// Copies named subtrees between profiles. The roots can be aliases supplied by the
/// operator. Everything beneath them is opened relative to directory descriptors, so a
/// symlink or a replaced path cannot redirect reads or writes.
pub fn copy_subtrees(
    source: &Path,
    destination: &Path,
    source_parts: &[&str],
    destination_parts: &[&str],
    folders: &[&str],
    depth: usize,
) -> io::Result<StagedTreeCopy> {
    #[cfg(unix)]
    {
        copy_tree::copy_subtrees(
            source,
            destination,
            source_parts,
            destination_parts,
            folders,
            depth,
        )
    }
    #[cfg(not(unix))]
    {
        let _ = (
            source,
            destination,
            source_parts,
            destination_parts,
            folders,
            depth,
        );
        Err(crate::unsupported("copying private subtrees"))
    }
}

/// A newly staged transcript. Keep it after the destination opens, or drop it
/// to withdraw the unchanged snapshot and restore the destination's older copy.
pub struct StagedTranscript {
    #[cfg(unix)]
    replacement: Option<copy_tree::Replacement>,
}

impl StagedTranscript {
    pub fn keep(self) {
        #[cfg(unix)]
        if let Some(replacement) = self.replacement {
            replacement.keep();
        }
    }
}

/// Stage an already inspected transcript inside a configured profile. Each
/// folder beneath the profile is opened with symlinks disabled.
pub fn stage_transcript(
    source: File,
    profile: &Path,
    folders: &[&str],
    name: &str,
    backup_name: &str,
) -> io::Result<StagedTranscript> {
    #[cfg(unix)]
    {
        copy_tree::stage_transcript(source, profile, folders, name, backup_name)
    }
    #[cfg(not(unix))]
    {
        let _ = (source, profile, folders, name, backup_name);
        Err(crate::unsupported("staging a transcript"))
    }
}

/// How [`open`] treats a file that is already there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Create {
    /// Create a new file, open for writing; fail with `AlreadyExists` when the name is
    /// taken, by a file or by a link.
    New,
    /// Open the file for reading and writing, creating it when it is missing and keeping
    /// what it holds. A link at the name is refused.
    OpenOrCreate,
    /// Open the file for appending, creating it when it is missing and keeping what it
    /// holds; every write goes to the end. A link at the name is refused.
    Append,
}

/// Syncs a folder, so the names in it survive a power loss. Windows cannot
/// sync a folder opened this way and records the rename in its own journal.
pub fn sync_dir(dir: &std::path::Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// Supply this mode when a caller chooses the directory name through a temporary-file builder.
pub fn directory_permissions() -> io::Result<std::fs::Permissions> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Ok(std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        Err(crate::unsupported("creating a private folder"))
    }
}

/// Creates the folder `path` readable only by this user. With `recursive`, missing parent
/// folders are created the same way and a folder that is already there is accepted, as
/// [`std::fs::DirBuilder::recursive`] does; folders that already existed keep their mode.
/// A link at `path` is refused either way, even one that leads to a folder.
pub fn create_dir(path: &Path, recursive: bool) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(recursive)
            .create(path)?;
        if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "a link is at the private folder's name",
            ));
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        windows::create_dir(path, recursive)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, recursive);
        Err(crate::unsupported("creating a private folder"))
    }
}

/// Makes a link at `at` that leads to `target`, whether or not something is there. A name that
/// is taken keeps what it has, and the call fails with `AlreadyExists`.
pub fn link(target: &Path, at: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, at)
    }
    #[cfg(not(unix))]
    {
        let _ = (target, at);
        Err(crate::unsupported("making a link"))
    }
}

/// Opens `path` as a file readable only by this user, as `how` says. A file this call
/// creates gets the private mode; a file that is already there keeps its own.
pub fn open(path: &Path, how: Create) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut options = std::fs::OpenOptions::new();
        options.mode(0o600);
        match how {
            Create::New => options.write(true).create_new(true),
            Create::OpenOrCreate => options
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .custom_flags(libc::O_NOFOLLOW),
            Create::Append => options
                .append(true)
                .create(true)
                .custom_flags(libc::O_NOFOLLOW),
        };
        options.open(path)
    }
    #[cfg(windows)]
    {
        windows::open(path, how)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, how);
        Err(crate::unsupported("creating a private file"))
    }
}

/// Opens a named pipe to write to it. Neither this nor a write waits for a reader: a full pipe
/// answers [`io::ErrorKind::WouldBlock`].
pub fn open_pipe(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Without a reader of its own, the open would fail until another one is there.
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Err(crate::unsupported("opening a named pipe"))
    }
}

#[cfg(unix)]
fn effective_uid() -> libc::uid_t {
    // SAFETY: geteuid takes no arguments and only reads the caller's effective uid.
    unsafe { libc::geteuid() }
}

#[cfg(unix)]
fn owned_regular(m: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    m.is_file() && m.uid() == effective_uid()
}

/// Check a database without opening another descriptor. Closing one on
/// Unix drops the process's record locks, including locks held by SQLite.
/// Do not change permissions by name. A restore could replace the file.
pub fn private_database(path: &Path) -> io::Result<Option<(u64, u64)>> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.permissions().readonly() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        if !owned_regular(&metadata) || metadata.mode() & 0o7777 != 0o600 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Vapor needs a database owned by the current user with permissions 0600",
            ));
        }
    }
    Ok(file_identity(&metadata))
}

/// Inspect a file for cleanup without following links or reading its contents.
/// Leave files with another owner or another name alone.
pub fn owned_single_file(path: &Path) -> io::Result<Option<Metadata>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::symlink_metadata(path)?;
        Ok((owned_regular(&m) && m.nlink() == 1).then_some(m))
    }
    #[cfg(not(unix))]
    {
        let file = open_regular(path)?;
        if !owned_private_regular(&file)? {
            return Ok(None);
        }
        file.metadata().map(Some)
    }
}

/// Check a credential file on its open descriptor before writing or consuming a secret.
pub fn owned_private_regular(file: &File) -> io::Result<bool> {
    #[cfg(unix)]
    {
        let m = file.metadata()?;
        Ok(owned_regular(&m) && is_private(&m) == Some(true))
    }
    #[cfg(windows)]
    {
        windows::owned_private_regular(file)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        Ok(false)
    }
}

/// A connection policy may be readable by others. Only its owner may change it.
/// Check the folder and the open file, with root as the owner for managed policy.
pub fn trusted_config(metadata: &Metadata, managed: bool) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let owner = if managed { 0 } else { effective_uid() };
        metadata.uid() == owner
            && metadata.mode() & 0o022 == 0
            && (metadata.is_dir() || (metadata.is_file() && metadata.nlink() == 1))
    }
    #[cfg(not(unix))]
    {
        let _ = (metadata, managed);
        false
    }
}

/// Open a regular file read-only, refusing a link at its name. On Unix
/// check the name at open and never wait for a writer on a substituted pipe.
pub fn open_regular(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        open_regular_below(parent, Path::new(name))
    }
    #[cfg(windows)]
    {
        windows::open_regular(path)
    }
    #[cfg(not(any(unix, windows)))]
    {
        if !std::fs::symlink_metadata(path)?.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let file = File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(file)
    }
}

/// Opens a regular file below a configured directory, refusing links in every
/// descendant name. The configured root can itself be an operator-supplied alias.
pub fn open_regular_below(root: &Path, relative: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::OpenOptionsExt;
        use std::path::Component;

        let flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NONBLOCK;
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(flags | libc::O_DIRECTORY)
            .open(root)?;
        let mut parts = relative.components().peekable();
        while let Some(part) = parts.next() {
            let Component::Normal(name) = part else {
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            };
            let name = CString::new(name.as_bytes())?;
            let flags = flags
                | libc::O_NOFOLLOW
                | if parts.peek().is_some() {
                    libc::O_DIRECTORY
                } else {
                    0
                };
            // SAFETY: the parent descriptor and NUL-terminated name are live for this
            // call. O_CREAT is absent, so openat takes no mode argument.
            let fd = unsafe { libc::openat(file.as_raw_fd(), name.as_ptr(), flags) };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: a successful openat returned a new descriptor owned by this call.
            file = unsafe { File::from_raw_fd(fd) };
        }
        if file.metadata()?.file_type().is_file() {
            Ok(file)
        } else {
            Err(io::Error::from(io::ErrorKind::InvalidInput))
        }
    }
    #[cfg(windows)]
    {
        windows::open_regular_below(root, relative)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (root, relative);
        Err(crate::unsupported(
            "opening a regular file below a directory",
        ))
    }
}

/// [missions.reads-only] Return the approved bytes to pass to the shell on
/// stdin. Reopening the path after verification could run a replacement.
pub fn verified_script(root: &Path, relative: &Path, sha256: &str) -> io::Result<Vec<u8>> {
    use sha2::{Digest as _, Sha256};
    use std::io::Read;

    const MAX: u64 = 64 * 1024;
    let file = open_regular_below(root, relative)?;
    let before = file.metadata()?;
    if !(1..=MAX).contains(&before.len()) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::with_capacity(before.len() as usize);
    (&file).take(MAX + 1).read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    if bytes.len() as u64 != before.len()
        || after.len() != before.len()
        || after.modified()? != before.modified()?
        || file_change_time(&after) != file_change_time(&before)
        || bytes.contains(&0)
        || format!("{:x}", Sha256::digest(&bytes)) != sha256
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

/// [missions.reads-only] Lists immediate names from a pinned directory. The
/// configured root can be an alias. No descendant component can be a link.
/// Returns an error on overflow so a partial list cannot pass a comparison.
pub fn entries_below(root: &Path, relative: &Path, max: usize) -> io::Result<Vec<Vec<u8>>> {
    #[cfg(unix)]
    {
        use rustix::fs::{Dir, Mode, OFlags, open, openat};
        use std::path::Component;

        if relative.as_os_str().is_empty() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::DIRECTORY;
        let mut dir = open(root, flags, Mode::empty())?;
        for part in relative.components() {
            let Component::Normal(name) = part else {
                return Err(io::ErrorKind::InvalidInput.into());
            };
            dir = openat(&dir, name, flags | OFlags::NOFOLLOW, Mode::empty())?;
        }
        let mut names = Vec::new();
        for entry in Dir::read_from(&dir)? {
            let entry = entry?;
            let name = entry.file_name().to_bytes();
            if matches!(name, b"." | b"..") {
                continue;
            }
            if names.len() == max {
                return Err(io::ErrorKind::InvalidData.into());
            }
            names.push(name.to_vec());
        }
        Ok(names)
    }
    #[cfg(not(unix))]
    {
        let _ = (root, relative, max);
        Err(crate::unsupported(
            "listing a directory without following links",
        ))
    }
}

/// Serialize edits to config.toml across the updater and the defaults editor.
/// Hold a separate file because both writers rename over the settings file.
pub fn lock_config(dir: &Path) -> io::Result<File> {
    create_dir(dir, true)?;
    lock(&dir.join("config.lock"))
}

/// Opens (creating, owner-only) the lock file `path` and takes an exclusive lock on
/// it, waiting for other holders. The lock is released when the returned file is dropped.
pub fn lock(path: &Path) -> io::Result<File> {
    let file = open(path, Create::OpenOrCreate)?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        loop {
            // SAFETY: the descriptor belongs to `file`, which is open for this call.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
                return Ok(file);
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }
    #[cfg(windows)]
    {
        file.lock()?;
        Ok(file)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        Err(crate::unsupported("locking a file"))
    }
}

/// Whether no one but the owner may read, write, or enter the file or folder `metadata`
/// describes. `None` where this platform cannot tell.
pub fn is_private(metadata: &Metadata) -> Option<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(metadata.permissions().mode() & 0o077 == 0)
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

/// The time of the last metadata change, where available. It can
/// distinguish writes that preserve both byte count and modification time.
pub fn file_change_time(metadata: &Metadata) -> Option<(i64, i64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((metadata.ctime(), metadata.ctime_nsec()))
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

/// The unsigned device and inode of a directory, as reported by stat(1).
/// Keep regular files and links out of directory comparisons.
pub fn directory_identity(metadata: &Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.is_dir().then(|| {
            // Darwin dev_t is signed. Use its 32-bit representation even if
            // MetadataExt has widened a negative device number.
            let device = if cfg!(target_os = "macos") {
                metadata.dev() & u64::from(u32::MAX)
            } else {
                metadata.dev()
            };
            (device, metadata.ino())
        })
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

/// The device and inode of a regular file, where the platform exposes both.
/// Writes to that file keep its identity. Copying the bytes creates another file.
pub fn file_identity(metadata: &Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.is_file().then(|| (metadata.dev(), metadata.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn temp(label: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!(
            "vapor-os-private-{label}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        Temp(dir)
    }
    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    }

    #[test]
    fn a_database_requires_private_owner_access_and_refuses_links() {
        let Temp(ref root) = temp("database");
        let path = root.join("state.db");
        let link = root.join("link");
        std::fs::write(&path, b"retained").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(private_database(&link).is_err());
        assert_eq!(mode(&path), 0o644);
        assert!(private_database(&path).is_err());
        assert_eq!(mode(&path), 0o644);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        private_database(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
        assert!(private_database(&path).is_err());
        assert_eq!(mode(&path), 0o400);
        assert_eq!(std::fs::read(&path).unwrap(), b"retained");
    }

    // [missions.reads-only]
    #[test]
    fn script_verification_rejects_invalid_bytes_even_with_a_matching_digest() {
        use sha2::{Digest as _, Sha256};
        let Temp(ref root) = temp("script-bytes");
        let relative = Path::new("probe");
        let check = |bytes: &[u8]| {
            std::fs::write(root.join(relative), bytes).unwrap();
            verified_script(root, relative, &format!("{:x}", Sha256::digest(bytes)))
        };
        assert!(check(b"").is_err());
        assert!(check(b"echo true\0echo false").is_err());
        let mut full = vec![b'#'; 64 * 1024];
        assert_eq!(check(&full).unwrap(), full);
        full.push(b'\n');
        assert!(check(&full).is_err());
    }

    // [missions.reads-only]
    #[test]
    fn a_verified_script_is_a_snapshot_and_rejects_links_at_any_depth() {
        use sha2::{Digest as _, Sha256};
        let Temp(ref root) = temp("script-snapshot");
        let relative = Path::new("checks/probe");
        let bytes = b"printf true";
        let digest = format!("{:x}", Sha256::digest(bytes));
        let verify = |path: &Path| verified_script(root, path, &digest);
        std::fs::create_dir(root.join("checks")).unwrap();
        assert!(verify(relative).is_err());
        std::fs::write(root.join(relative), bytes).unwrap();
        link(Path::new("checks"), &root.join("alias")).unwrap();
        link(relative, &root.join("link")).unwrap();
        for bad in ["alias/probe", "link", "checks/../checks/probe", "checks"] {
            assert!(verify(Path::new(bad)).is_err());
        }
        assert!(verify(&root.join(relative)).is_err());
        let snapshot = verify(relative).unwrap();
        std::fs::write(root.join(relative), b"printf fake").unwrap();
        assert!(verify(relative).is_err());
        assert_eq!(snapshot, bytes);
    }

    // [missions.reads-only]
    #[test]
    fn a_listing_stays_below_the_root_and_refuses_partial_results() {
        use std::os::unix::fs::symlink;
        let Temp(ref dir) = temp("listing");
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        std::fs::write(dir.join("a/b/one"), b"").unwrap();
        symlink("a", dir.join("link")).unwrap();
        symlink("a/b", dir.join("last")).unwrap();
        assert_eq!(
            entries_below(dir, Path::new("a/b"), 1).unwrap(),
            vec![b"one".to_vec()]
        );
        for bad in ["link/b", "last", "a/../a/b", "/a/b", "", "a/b/one"] {
            assert!(entries_below(dir, Path::new(bad), 1).is_err());
        }
        std::fs::write(dir.join("a/b/two"), b"").unwrap();
        assert!(entries_below(dir, Path::new("a/b"), 1).is_err());
    }

    #[test]
    fn a_named_pipe_never_keeps_its_writer_waiting() {
        let root = temp("pipe");
        let path = root.0.join("pipe");
        let made = std::process::Command::new("mkfifo").arg(&path).status();
        assert!(made.unwrap().success());
        let mut pipe = open_pipe(&path).unwrap();
        // Nobody reads. A pipe holds a few pages at most.
        let full = (0..1024).find_map(|_| pipe.write(&[0; 4096]).err());
        assert_eq!(full.unwrap().kind(), io::ErrorKind::WouldBlock);
        // It opens no link that somebody else left there.
        let link = root.0.join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(open_pipe(&link).is_err());
    }

    #[test]
    fn a_replacement_folder_cannot_reuse_an_open_directory_identity() {
        let root = temp("directory-identity");
        let path = root.0.join("chosen");
        std::fs::create_dir(&path).unwrap();
        let identity = || directory_identity(&std::fs::symlink_metadata(&path).unwrap());
        let original = File::open(&path).unwrap();
        let first = identity().unwrap();
        std::fs::rename(&path, root.0.join("renamed")).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_ne!(identity().unwrap(), first);
        assert_eq!(
            directory_identity(&original.metadata().unwrap()),
            Some(first)
        );
        let link = root.0.join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert_eq!(
            directory_identity(&std::fs::symlink_metadata(&link).unwrap()),
            None
        );
        let file = root.0.join("file");
        std::fs::write(&file, b"").unwrap();
        assert_eq!(directory_identity(&std::fs::metadata(&file).unwrap()), None);
    }

    #[test]
    fn a_regular_file_keeps_its_identity_across_writes_but_a_copy_has_its_own() {
        let root = temp("identity");
        let id = |path: &Path| file_identity(&std::fs::metadata(path).unwrap());
        let source = root.0.join("original");
        let copy = root.0.join("copy");
        let mut file = open(&source, Create::New).unwrap();
        file.write_all(b"one").unwrap();
        let first = id(&source).unwrap();
        file.write_all(b"two").unwrap();
        let mut other = open(&copy, Create::New).unwrap();
        std::io::copy(&mut File::open(&source).unwrap(), &mut other).unwrap();
        assert_eq!(id(&source), Some(first));
        assert_ne!(id(&copy).unwrap(), first);
        assert_eq!(id(&root.0), None);
    }

    #[test]
    fn regular_reader_checks_the_last_name_and_type() {
        let root = temp("read-regular");
        let log = root.0.join("log");
        let link = root.0.join("link");
        open(&log, Create::New)
            .unwrap()
            .write_all(b"original")
            .unwrap();
        std::os::unix::fs::symlink(&log, &link).unwrap();
        let mut text = String::new();
        super::open_regular(&log)
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "original");
        assert!(super::open_regular(&root.0).is_err());
        assert!(super::open_regular(&link).is_err());
    }

    #[test]
    fn readable_config_requires_one_owner_and_one_name() {
        use std::os::unix::fs::MetadataExt;
        let root = temp("trusted-config");
        let path = root.0.join("policy");
        let file = open(&path, Create::New).unwrap();
        file.set_permissions(std::fs::Permissions::from_mode(0o644))
            .unwrap();
        let metadata = file.metadata().unwrap();
        assert!(trusted_config(&metadata, false));
        assert_eq!(trusted_config(&metadata, true), metadata.uid() == 0);
        for mode in [0o664, 0o606] {
            file.set_permissions(std::fs::Permissions::from_mode(mode))
                .unwrap();
            assert!(!trusted_config(&file.metadata().unwrap(), false));
        }
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .unwrap();
        std::fs::hard_link(&path, root.0.join("other")).unwrap();
        assert!(!trusted_config(&file.metadata().unwrap(), false));
        std::fs::set_permissions(&root.0, directory_permissions().unwrap()).unwrap();
        assert!(trusted_config(&root.0.metadata().unwrap(), false));
    }

    #[test]
    fn private_reader_files_require_owner_only_permissions_on_the_open_file() {
        let root = temp("reader");
        let dir = &root.0;
        let file = super::open(&dir.join("read"), Create::New).unwrap();
        assert!(super::owned_private_regular(&file).unwrap());
        file.set_permissions(std::fs::Permissions::from_mode(0o644))
            .unwrap();
        assert!(!super::owned_private_regular(&file).unwrap());
        assert!(!super::owned_private_regular(&std::fs::File::open(dir).unwrap()).unwrap());
    }

    #[test]
    fn folders_are_created_owner_only() {
        let root = temp("dir");
        let nested = root.0.join("a/b");
        create_dir(&nested, true).unwrap();
        assert_eq!(mode(&root.0.join("a")), 0o700);
        assert_eq!(mode(&nested), 0o700);
        // Recursive creation accepts a folder that is there; a single one does not.
        create_dir(&nested, true).unwrap();
        let err = create_dir(&nested, false).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(is_private(&std::fs::metadata(&nested).unwrap()), Some(true));
        std::fs::set_permissions(&nested, std::fs::Permissions::from_mode(0o750)).unwrap();
        assert_eq!(
            is_private(&std::fs::metadata(&nested).unwrap()),
            Some(false)
        );
    }

    #[test]
    fn a_link_at_a_folder_name_is_refused_even_when_it_leads_to_a_folder() {
        let root = temp("dirlink");
        let real = root.0.join("real");
        create_dir(&real, false).unwrap();
        let link = root.0.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        for recursive in [true, false] {
            let err = create_dir(&link, recursive).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::AlreadyExists, "{recursive}");
        }
    }

    #[test]
    fn new_files_are_owner_only_and_never_replace_a_name() {
        let root = temp("new");
        let path = root.0.join("secret");
        open(&path, Create::New).unwrap().write_all(b"one").unwrap();
        assert_eq!(mode(&path), 0o600);
        let err = open(&path, Create::New).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        // A link at the name is refused too, and the file it points at is untouched.
        let link = root.0.join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert_eq!(
            open(&link, Create::New).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"one");
    }

    #[test]
    fn open_or_create_keeps_contents_and_refuses_a_link() {
        let root = temp("open");
        let path = root.0.join("stamp");
        open(&path, Create::OpenOrCreate)
            .unwrap()
            .write_all(b"kept")
            .unwrap();
        assert_eq!(mode(&path), 0o600);
        let mut text = String::new();
        open(&path, Create::OpenOrCreate)
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "kept");
        let link = root.0.join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(open(&link, Create::OpenOrCreate).is_err());
    }

    #[test]
    fn append_creates_owner_only_and_adds_to_the_end() {
        let root = temp("append");
        let path = root.0.join("spool");
        open(&path, Create::Append)
            .unwrap()
            .write_all(b"a")
            .unwrap();
        open(&path, Create::Append)
            .unwrap()
            .write_all(b"b")
            .unwrap();
        assert_eq!(mode(&path), 0o600);
        assert_eq!(std::fs::read(&path).unwrap(), b"ab");
        let link = root.0.join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(open(&link, Create::Append).is_err());
    }

    #[test]
    fn lock_files_are_owner_only_and_exclusive() {
        let root = temp("lock");
        let path = root.0.join("x.lock");
        let held = lock(&path).unwrap();
        assert_eq!(mode(&path), 0o600);
        let (tx, rx) = std::sync::mpsc::channel();
        let other = path.clone();
        let waiter = std::thread::spawn(move || {
            let _second = lock(&other).unwrap();
            tx.send(()).unwrap();
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(50))
                .is_err()
        );
        drop(held);
        rx.recv().unwrap();
        waiter.join().unwrap();
    }

    #[test]
    fn config_lock_survives_replacing_config_and_rejects_a_link() {
        let root = temp("config-lock");
        let dir = root.0.join("vapor");
        let held = lock_config(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        let path = dir.join("config.lock");
        assert_eq!(mode(&path), 0o600);
        std::fs::write(dir.join("config.toml"), b"[defaults]").unwrap();
        assert!(File::open(&path).unwrap().try_lock().is_err());
        drop(held);
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(dir.join("config.toml"), &path).unwrap();
        assert!(lock_config(&dir).is_err());
    }
}
