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
//! - A delete overwrites the item with zeros before removing it. The file system may
//!   still keep old blocks until it reuses them.
//! - A read opens the file without following a link, checks the open file (regular,
//!   private, at most 64 KiB), and reads exactly its length into one zeroing buffer.
//! - An existing folder that others could read is made private (`0700`) first.

// Only Linux opens it outside tests.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use zeroize::Zeroizing;

use super::{Backend, MAX_ITEM_BYTES, SecretBytes, SecretStore, check_item, check_key};
use crate::private_file::{self, Create};

const SUFFIX: &str = ".item";
const LEFTOVER_SUFFIX: &str = ".new";

pub(crate) struct FileStore {
    folder: PathBuf,
    /// Held by every change and listing, so a sweep never takes a file a write of this
    /// process is still filling.
    busy: Mutex<()>,
}

impl FileStore {
    /// The store in `folder`. Leftovers of an earlier crash are swept at once.
    pub(crate) fn at(folder: PathBuf) -> Self {
        let store = Self {
            folder,
            busy: Mutex::new(()),
        };
        let _ = store.sweep(None);
        store
    }

    fn path(&self, key: &str) -> PathBuf {
        self.folder.join(format!("{key}{SUFFIX}"))
    }

    fn hold(&self) -> std::sync::MutexGuard<'_, ()> {
        self.busy.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Creates the folder, or makes an existing one private.
    fn ready_folder(&self) -> io::Result<()> {
        private_file::create_dir(&self.folder, true)?;
        let meta = fs::symlink_metadata(&self.folder)?;
        if !meta.file_type().is_dir() {
            return Err(refused("the connection folder is not a folder"));
        }
        if private_file::is_private(&meta) == Some(false) {
            make_private_folder(&self.folder)?;
        }
        Ok(())
    }

    /// Overwrites and removes leftover write files: every one, or only `key`'s.
    fn sweep(&self, key: Option<&str>) -> io::Result<usize> {
        let entries = match fs::read_dir(&self.folder) {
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
            let Some((leftover_key, _nonce)) = rest.rsplit_once('.') else {
                continue;
            };
            if key.is_some_and(|k| k != leftover_key) || !super::valid_key(leftover_key) {
                continue;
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
            sync_folder(&self.folder)?;
        }
        Ok(swept)
    }

    #[cfg(test)]
    fn leftover_path(&self, key: &str, nonce: &str) -> PathBuf {
        self.folder.join(format!(".{key}.{nonce}{LEFTOVER_SUFFIX}"))
    }
}

fn refused(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, what.to_owned())
}

#[cfg(unix)]
fn make_private_folder(folder: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(folder, fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn make_private_folder(_folder: &Path) -> io::Result<()> {
    Ok(())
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
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

/// Overwrites a regular file's bytes with zeros, in place, and syncs it.
fn overwrite(path: &Path) -> io::Result<()> {
    let mut file = open_no_follow(path, true)?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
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
    if private_file::is_private(&meta) == Some(false) {
        return Err(refused("a connection item is readable by other users"));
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
    file.write_all(bytes)?;
    file.sync_all()
}

impl SecretStore for FileStore {
    fn backend(&self) -> Backend {
        Backend::File
    }

    fn put(&self, key: &str, item: &SecretBytes) -> io::Result<()> {
        check_key(key)?;
        check_item(item)?;
        let _held = self.hold();
        self.ready_folder()?;
        let mut nonce = [0u8; 8];
        super::fill_random(&mut nonce)?;
        let nonce: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
        let temp = self.folder.join(format!(".{key}.{nonce}{LEFTOVER_SUFFIX}"));
        let written = (|| {
            if !write_unnamed(&self.folder, &temp, item.expose())? {
                write_named(&temp, item.expose())?;
            }
            fs::rename(&temp, self.path(key))?;
            sync_folder(&self.folder)
        })();
        if written.is_err() {
            let _ = overwrite(&temp);
            let _ = fs::remove_file(&temp);
        }
        written
    }

    fn get(&self, key: &str) -> io::Result<Option<SecretBytes>> {
        check_key(key)?;
        read_item(&self.path(key))
    }

    fn delete(&self, key: &str) -> io::Result<bool> {
        check_key(key)?;
        let _held = self.hold();
        self.sweep(Some(key))?;
        let path = self.path(key);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_file() => {
                let _ = overwrite(&path);
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err),
        }
        match fs::remove_file(&path) {
            Ok(()) => {
                sync_folder(&self.folder)?;
                Ok(true)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    }

    fn keys(&self) -> io::Result<Vec<String>> {
        let _held = self.hold();
        self.sweep(None)?;
        let entries = match fs::read_dir(&self.folder) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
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
        let store = FileStore::at(root.join("connections"));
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
        let store = FileStore::at(root.clone());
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
        let root = temp_folder("sweep");
        let folder = root.join("connections");
        let store = FileStore::at(folder.clone());
        store.put("cn_a", &SecretBytes::copy_of(b"kept")).unwrap();
        // What a crash between naming and renaming leaves, for two keys.
        for (key, nonce) in [("cn_a", "00aa"), ("rt_b", "11bb")] {
            write_named(&store.leftover_path(key, nonce), b"vcanary_value").unwrap();
        }
        // Another file starting with a dot is not the store's, and stays.
        write_named(&folder.join(".other"), b"x").unwrap();
        // Deleting a key takes its own leftovers.
        assert!(!store.delete("rt_b").unwrap());
        assert!(!store.leftover_path("rt_b", "11bb").exists());
        assert!(store.leftover_path("cn_a", "00aa").exists());
        // Listing takes the rest.
        assert_eq!(store.keys().unwrap(), ["cn_a"]);
        assert!(!store.leftover_path("cn_a", "00aa").exists());
        assert!(folder.join(".other").exists());
        // So does opening the store.
        write_named(&store.leftover_path("cn_a", "22cc"), b"vcanary_value").unwrap();
        let reopened = FileStore::at(folder.clone());
        assert!(!reopened.leftover_path("cn_a", "22cc").exists());
        assert_eq!(reopened.get("cn_a").unwrap().unwrap().expose(), b"kept");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_open_folder_is_made_private_and_a_delete_overwrites_first() {
        let root = temp_folder("open");
        fs::create_dir_all(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        let store = FileStore::at(root.clone());
        store
            .put("cn_a", &SecretBytes::copy_of(b"vcanary_value"))
            .unwrap();
        assert_eq!(mode(&root), 0o700);
        // A second name for the item shows what the delete left in its blocks.
        let other = root.join("hard-link");
        fs::hard_link(store.path("cn_a"), &other).unwrap();
        assert!(store.delete("cn_a").unwrap());
        assert_eq!(fs::read(&other).unwrap(), [0u8; 13]);
        fs::remove_dir_all(&root).unwrap();
    }
}
