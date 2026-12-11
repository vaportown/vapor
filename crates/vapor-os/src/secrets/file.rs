// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The file store: one file per item, `<key>.item`, in a folder only this user can
//! read (`0700`, files `0600`). Linux uses it; it is also how the store's behaviour is
//! tested, in temporary folders.
//!
//! - A write never leaves a named file that holds the item behind a crash, where the
//!   system allows it. On Linux the bytes go to an unnamed private file in the folder
//!   (`O_TMPFILE`), which a crash takes with it; it is given a name only once it is
//!   whole, and renamed over the item. Elsewhere, or where the file system has no
//!   unnamed files, the bytes go to a private file named `.<key>.<nonce>.new`.
//! - Such a leftover name, from a crash between naming and renaming, is overwritten
//!   with zeros and removed when the store is opened, whenever it is listed, and when
//!   its key is deleted.
//! - The folder is synced after every rename and removal, so an answered change
//!   survives a power loss.
//! - A delete moves the whole item to a temporary name and syncs the folder before wiping
//!   it. A crash leaves a whole item or a committed deletion. A second link keeps its bytes.
//!   The file system may keep old blocks until it reuses them.
//! - A read opens the file without following a link, checks the open file (regular,
//!   private, at most 64 KiB), and reads exactly its length into one zeroing buffer.
//! - An existing folder that others could read is made private (`0700`) first.

// Only Linux opens it outside tests.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::fs;
use std::io::{self, Read as _, Write as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use zeroize::Zeroizing;

use super::{Backend, MAX_ITEM_BYTES, SecretBytes, SecretStore, check_item, check_key};
use crate::private_file::{self, Create};

const SUFFIX: &str = ".item";
const LEFTOVER_SUFFIX: &str = ".new";

pub(crate) struct FileStore {
    directory: Mutex<LockedFolder>,
}

/// The directory flock lasts for the daemon's entire use of the store. Multi-item rotations
/// and guess counters in a second daemon must never interleave with the first daemon's work.
/// Linux resolves item paths through the open directory even if its name changes.
struct LockedFolder {
    _directory: fs::File,
    path: PathBuf,
}

impl FileStore {
    pub(crate) fn at(folder: PathBuf) -> io::Result<Self> {
        private_file::create_dir(&folder, true)?;
        let directory = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&folder)?;
        loop {
            // SAFETY: the descriptor stays open for the lifetime of the store.
            if unsafe { libc::flock(directory.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                break;
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
        let meta = directory.metadata()?;
        // SAFETY: geteuid takes no arguments.
        if meta.uid() != unsafe { libc::geteuid() } {
            return Err(refused("the connection folder has another owner"));
        }
        if meta.mode() & 0o777 != 0o700 {
            directory.set_permissions(fs::Permissions::from_mode(0o700))?;
        }
        #[cfg(target_os = "linux")]
        let path = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
        // Outside Linux the file store is only built for tests in private temporary folders.
        #[cfg(not(target_os = "linux"))]
        let path = folder;
        let folder = LockedFolder {
            _directory: directory,
            path,
        };
        folder.sweep(None)?;
        Ok(Self {
            directory: Mutex::new(folder),
        })
    }

    fn folder(&self) -> MutexGuard<'_, LockedFolder> {
        self.directory.lock().unwrap_or_else(|err| err.into_inner())
    }

    #[cfg(test)]
    fn path(&self, key: &str) -> PathBuf {
        self.folder().item(key)
    }

    #[cfg(test)]
    fn leftover_path(&self, key: &str, nonce: &str) -> PathBuf {
        self.folder()
            .path
            .join(format!(".{key}.{nonce}{LEFTOVER_SUFFIX}"))
    }
}

impl LockedFolder {
    fn item(&self, key: &str) -> PathBuf {
        self.path.join(format!("{key}{SUFFIX}"))
    }

    fn temporary_path(&self, key: &str) -> io::Result<PathBuf> {
        let mut nonce = [0u8; 8];
        super::fill_random(&mut nonce)?;
        let nonce: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
        Ok(self.path.join(format!(".{key}.{nonce}{LEFTOVER_SUFFIX}")))
    }

    /// Commit the disappearance of the item's name before its bytes can be changed.
    /// If the process stops here, the next sweep finishes the wipe.
    fn stage_delete(&self, key: &str) -> io::Result<Option<PathBuf>> {
        let path = self.item(key);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() || meta.is_symlink() => {}
            Ok(_) => return Err(refused("a connection item is not a regular file")),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        }
        let temp = self.temporary_path(key)?;
        // Reserve the destination so even a nonce collision cannot replace another item.
        private_file::open(&temp, Create::New)?;
        if let Err(err) = fs::rename(&path, &temp) {
            let _ = fs::remove_file(&temp);
            return Err(err);
        }
        sync_folder(&self.path)?;
        Ok(Some(temp))
    }

    /// Overwrites and removes leftover write files: every one, or only `key`'s.
    fn sweep(&self, key: Option<&str>) -> io::Result<usize> {
        self.sweep_with_sync(key, sync_folder)
    }

    fn sweep_with_sync(
        &self,
        key: Option<&str>,
        sync: impl Fn(&Path) -> io::Result<()>,
    ) -> io::Result<usize> {
        let entries = match fs::read_dir(&self.path) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(err) => return Err(err),
        };
        let mut swept = 0;
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(rest) = name
                .strip_prefix('.')
                .and_then(|n| n.strip_suffix(LEFTOVER_SUFFIX))
            else {
                continue;
            };
            let Some((leftover_key, nonce)) = rest.rsplit_once('.') else {
                continue;
            };
            if key.is_some_and(|k| k != leftover_key)
                || !super::valid_key(leftover_key)
                || nonce.len() != 16
                || !nonce
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                continue;
            }
            // A prior process may have stopped after renaming a live item but before
            // syncing the directory. Commit that rename before changing its bytes.
            if swept == 0 {
                sync(&self.path)?;
            }
            let path = entry.path();
            let _ = overwrite(&path);
            match fs::remove_file(&path) {
                Ok(()) => swept += 1,
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
        }
        if swept > 0 {
            sync(&self.path)?;
        }
        Ok(swept)
    }
}

fn refused(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, what.to_owned())
}

/// Syncs a folder, so the names in it survive a power loss.
#[cfg(unix)]
fn sync_folder(folder: &Path) -> io::Result<()> {
    fs::File::open(folder)?.sync_all()
}

#[cfg(not(unix))]
fn sync_folder(_folder: &Path) -> io::Result<()> {
    Ok(())
}

/// Opens an existing file for reading without following a link at its name.
fn open_no_follow(path: &Path, write: bool) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(write);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    options.open(path)
}

/// Overwrites a regular file's bytes with zeros, in place, and syncs it.
fn overwrite(path: &Path) -> io::Result<()> {
    let mut file = open_no_follow(path, true)?;
    let meta = file.metadata()?;
    // A second name may be outside the store. Only overwrite a private, bounded item
    // solely owned by this name; unlinking the store name still releases its reference.
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.len() > MAX_ITEM_BYTES as u64
        || private_file::is_private(&meta) != Some(true)
        // SAFETY: geteuid takes no arguments.
        || meta.uid() != unsafe { libc::geteuid() }
    {
        return Ok(());
    }
    let zeros = [0u8; 4096];
    let mut left = meta.len();
    while left > 0 {
        let n = left.min(zeros.len() as u64) as usize;
        file.write_all(&zeros[..n])?;
        left -= n as u64;
    }
    file.sync_all()
}

/// Reads a whole item into one zeroing buffer of exactly the open file's length, so
/// the read never grows (and leaves behind) a smaller buffer.
fn read_item(path: &Path) -> io::Result<Option<SecretBytes>> {
    let file = match open_no_follow(path, false) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) if is_link_refusal(&err) => {
            return Err(refused("a connection item is a link"));
        }
        Err(err) => return Err(err),
    };
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(refused("a connection item is not a regular file"));
    }
    // SAFETY: geteuid takes no arguments.
    if private_file::is_private(&meta) != Some(true)
        || meta.nlink() != 1
        || meta.uid() != unsafe { libc::geteuid() }
    {
        return Err(refused(
            "a connection item must be private and have one owner and one name",
        ));
    }
    let len = usize::try_from(meta.len()).unwrap_or(usize::MAX);
    if len > MAX_ITEM_BYTES {
        return Err(refused("a connection item is larger than 64 KiB"));
    }
    let mut out = Zeroizing::new(vec![0u8; len]);
    (&file).read_exact(&mut out[..])?;
    Ok(Some(SecretBytes::from_zeroizing(out)))
}

/// Whether opening failed because a link is at the name (`O_NOFOLLOW`).
fn is_link_refusal(err: &io::Error) -> bool {
    #[cfg(unix)]
    {
        err.raw_os_error() == Some(libc::ELOOP)
    }
    #[cfg(not(unix))]
    {
        let _ = err;
        false
    }
}

/// Writes `bytes` to an unnamed private file in `folder` and names it `temp` once it
/// is whole. `Ok(false)` when this file system has no unnamed files.
#[cfg(target_os = "linux")]
fn write_unnamed(folder: &Path, temp: &Path, bytes: &[u8]) -> io::Result<bool> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd as _, FromRawFd as _};
    use std::os::unix::ffi::OsStrExt as _;

    let dir = CString::new(folder.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // SAFETY: a valid C path; the flags and mode ask for a new unnamed file.
    let fd = unsafe {
        libc::open(
            dir.as_ptr(),
            libc::O_TMPFILE | libc::O_WRONLY | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        let err = io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(libc::EOPNOTSUPP | libc::EISDIR | libc::EINVAL | libc::ENOENT) => Ok(false),
            _ => Err(err),
        };
    }
    // SAFETY: `fd` was just opened and is owned here.
    let mut file = unsafe { fs::File::from_raw_fd(fd) };
    file.write_all(bytes)?;
    file.sync_all()?;
    let proc_path =
        CString::new(format!("/proc/self/fd/{}", file.as_raw_fd())).map_err(io::Error::other)?;
    let target = CString::new(temp.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // SAFETY: both paths are valid C strings; linking the open file by its /proc entry
    // gives the unnamed file its first name.
    let linked = unsafe {
        libc::linkat(
            libc::AT_FDCWD,
            proc_path.as_ptr(),
            libc::AT_FDCWD,
            target.as_ptr(),
            libc::AT_SYMLINK_FOLLOW,
        )
    };
    if linked != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(true)
}

#[cfg(not(target_os = "linux"))]
fn write_unnamed(_folder: &Path, _temp: &Path, _bytes: &[u8]) -> io::Result<bool> {
    Ok(false)
}

fn write_named(temp: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = private_file::open(temp, Create::New)?;
    if let Err(err) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        let _ = overwrite(temp);
        let _ = fs::remove_file(temp);
        return Err(err);
    }
    Ok(())
}

impl SecretStore for FileStore {
    fn backend(&self) -> Backend {
        Backend::File
    }

    fn put(&self, key: &str, item: &SecretBytes) -> io::Result<()> {
        check_key(key)?;
        check_item(item)?;
        let folder = self.folder();
        let temp = folder.temporary_path(key)?;
        if !write_unnamed(&folder.path, &temp, item.expose())? {
            write_named(&temp, item.expose())?;
        }
        if let Err(err) = fs::rename(&temp, folder.item(key)) {
            // The temporary name belongs to this write only after creation succeeded.
            let _ = overwrite(&temp);
            let _ = fs::remove_file(&temp);
            return Err(err);
        }
        sync_folder(&folder.path)
    }

    fn get(&self, key: &str) -> io::Result<Option<SecretBytes>> {
        check_key(key)?;
        let folder = self.folder();
        read_item(&folder.item(key))
    }

    fn delete(&self, key: &str) -> io::Result<bool> {
        check_key(key)?;
        let folder = self.folder();
        folder.sweep(Some(key))?;
        let Some(temp) = folder.stage_delete(key)? else {
            return Ok(false);
        };
        let _ = overwrite(&temp);
        fs::remove_file(temp)?;
        sync_folder(&folder.path)?;
        Ok(true)
    }

    fn keys(&self) -> io::Result<Vec<String>> {
        let folder = self.folder();
        folder.sweep(None)?;
        let entries = fs::read_dir(&folder.path)?;
        let mut keys = Vec::new();
        for entry in entries {
            let name = entry?.file_name();
            if let Some(key) = name.to_str().and_then(|n| n.strip_suffix(SUFFIX))
                && super::valid_key(key)
            {
                keys.push(key.to_owned());
            }
        }
        keys.sort();
        Ok(keys)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn temp_folder(name: &str) -> PathBuf {
        let mut nonce = [0u8; 8];
        super::super::fill_random(&mut nonce).unwrap();
        let hex: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
        std::env::temp_dir().join(format!("vapor-os-secrets-{name}-{hex}"))
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn items_are_private_files_replaced_whole() {
        let root = temp_folder("file");
        let store = FileStore::at(root.join("connections")).unwrap();
        assert!(store.keys().unwrap().is_empty());
        assert!(store.get("cn_a").unwrap().is_none());
        store.put("cn_a", &SecretBytes::copy_of(b"one")).unwrap();
        store.put("cn_a", &SecretBytes::copy_of(b"two")).unwrap();
        store.put("rt_b", &SecretBytes::copy_of(b"three")).unwrap();
        assert_eq!(store.get("cn_a").unwrap().unwrap().expose(), b"two");
        assert_eq!(store.keys().unwrap(), ["cn_a", "rt_b"]);
        assert_eq!(mode(&root.join("connections")), 0o700);
        assert_eq!(mode(&store.path("cn_a")), 0o600);
        // No temporary file is left behind.
        assert_eq!(fs::read_dir(root.join("connections")).unwrap().count(), 2);
        assert!(store.delete("cn_a").unwrap());
        assert!(!store.delete("cn_a").unwrap());
        assert_eq!(store.keys().unwrap(), ["rt_b"]);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_readable_file_or_a_link_is_refused() {
        let root = temp_folder("perm");
        let store = FileStore::at(root.clone()).unwrap();
        store.put("cn_a", &SecretBytes::copy_of(b"one")).unwrap();
        fs::set_permissions(store.path("cn_a"), fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            store.get("cn_a").err().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
        std::os::unix::fs::symlink(store.path("cn_a"), store.path("cn_b")).unwrap();
        assert_eq!(
            store.get("cn_b").err().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn leftovers_of_a_crashed_write_are_swept() {
        crate::isolated_ownership_test(|| {
            let root = temp_folder("sweep");
            let folder = root.join("connections");
            let store = FileStore::at(folder.clone()).unwrap();
            store.put("cn_a", &SecretBytes::copy_of(b"kept")).unwrap();
            // What a crash between naming and renaming leaves, for two keys.
            for (key, nonce) in [("cn_a", "00000000000000aa"), ("rt_b", "00000000000011bb")] {
                write_named(&store.leftover_path(key, nonce), b"vcanary_value").unwrap();
            }
            // Another file starting with a dot is not the store's, and stays.
            write_named(&folder.join(".other"), b"x").unwrap();
            let other = folder.join(".cn_a.backup.new");
            write_named(&other, b"unfinished note").unwrap();
            // Deleting a key takes its own leftovers.
            assert!(!store.delete("rt_b").unwrap());
            assert!(!store.leftover_path("rt_b", "00000000000011bb").exists());
            assert!(store.leftover_path("cn_a", "00000000000000aa").exists());
            // Listing takes the rest.
            assert_eq!(store.keys().unwrap(), ["cn_a"]);
            assert!(!store.leftover_path("cn_a", "00000000000000aa").exists());
            assert!(folder.join(".other").exists());
            assert_eq!(fs::read(other).unwrap(), b"unfinished note");
            // So does opening the store.
            write_named(
                &store.leftover_path("cn_a", "00000000000022cc"),
                b"vcanary_value",
            )
            .unwrap();
            drop(store);
            let reopened = FileStore::at(folder.clone()).unwrap();
            assert!(!reopened.leftover_path("cn_a", "00000000000022cc").exists());
            assert_eq!(reopened.get("cn_a").unwrap().unwrap().expose(), b"kept");
            fs::remove_dir_all(&root).unwrap();
        });
    }

    #[test]
    fn reopening_finishes_an_interrupted_deletion_without_reading_a_partial_item() {
        crate::isolated_ownership_test(|| {
            let root = temp_folder("interrupted-delete");
            let store = FileStore::at(root.clone()).unwrap();
            store
                .put("cn_a", &SecretBytes::copy_of(b"fixture"))
                .unwrap();
            let mut handle = fs::File::open(store.path("cn_a")).unwrap();
            let folder = store.folder();
            let pending = folder.stage_delete("cn_a").unwrap().unwrap();
            assert_eq!(fs::read(&pending).unwrap(), b"fixture");
            drop(folder);
            drop(store);
            let reopened = FileStore::at(root.clone()).unwrap();
            assert!(reopened.get("cn_a").unwrap().is_none());
            assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
            let mut bytes = Vec::new();
            handle.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes, [0; 7]);
            fs::remove_dir_all(root).unwrap();
        });
    }

    #[test]
    fn a_failed_recovery_sync_preserves_the_entire_staged_item_for_retry() {
        let root = temp_folder("delete-sync");
        let store = FileStore::at(root.clone()).unwrap();
        store
            .put("cn_a", &SecretBytes::copy_of(b"fixture"))
            .unwrap();
        let pending = store.leftover_path("cn_a", "000000000000001a");
        // A previous process stopped between the rename and the directory sync.
        fs::rename(store.path("cn_a"), &pending).unwrap();
        let folder = store.folder();
        let result =
            folder.sweep_with_sync(None, |_| Err(io::Error::other("injected sync failure")));
        assert!(result.is_err());
        assert_eq!(fs::read(&pending).unwrap(), b"fixture");
        assert_eq!(folder.sweep(None).unwrap(), 1);
        assert!(!pending.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn one_daemon_owns_the_store_until_its_last_handle_closes() {
        crate::isolated_ownership_test(|| {
            let root = temp_folder("exclusive");
            let first = FileStore::at(root.clone()).unwrap();
            assert!(
                matches!(FileStore::at(root.clone()), Err(e) if e.kind() == io::ErrorKind::WouldBlock)
            );
            drop(first);
            let next = FileStore::at(root.clone()).unwrap();
            assert!(next.keys().unwrap().is_empty());
            fs::remove_dir_all(root).unwrap();
        });
    }

    #[test]
    fn deleting_one_name_preserves_a_linked_backup() {
        let root = temp_folder("backup");
        let store = FileStore::at(root.clone()).unwrap();
        store
            .put("cn_a", &SecretBytes::copy_of(b"fixture"))
            .unwrap();
        let backup = root.join("backup");
        fs::hard_link(store.path("cn_a"), &backup).unwrap();
        assert!(store.get("cn_a").is_err());
        assert!(store.delete("cn_a").unwrap());
        assert_eq!(fs::read(backup).unwrap(), b"fixture");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_open_folder_is_made_private_and_a_delete_overwrites_first() {
        let root = temp_folder("open");
        fs::create_dir_all(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        let store = FileStore::at(root.clone()).unwrap();
        store
            .put("cn_a", &SecretBytes::copy_of(b"vcanary_value"))
            .unwrap();
        assert_eq!(mode(&root), 0o700);
        // The open handle observes the erased bytes after the only name is gone.
        let mut handle = fs::File::open(store.path("cn_a")).unwrap();
        assert!(store.delete("cn_a").unwrap());
        let mut bytes = Vec::new();
        handle.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, [0u8; 13]);
        fs::remove_dir_all(&root).unwrap();
    }
}
