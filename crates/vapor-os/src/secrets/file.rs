// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The file store: one file per item, `<key>.item`, in a folder only this user can
//! read (`0700`, files `0600`). Linux uses it; it is also how the store's behaviour is
//! tested, in temporary folders.
//!
//! A write goes to a new private file beside the item and is renamed over it, so a
//! reader sees the old item or the new one, never half of either. A file that others
//! can read, or a link, is refused rather than read.

// Only Linux opens it outside tests.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use super::{Backend, MAX_ITEM_BYTES, SecretBytes, SecretStore, check_item, check_key};
use crate::private_file::{self, Create};

const SUFFIX: &str = ".item";

pub(crate) struct FileStore {
    folder: PathBuf,
}

impl FileStore {
    pub(crate) fn at(folder: PathBuf) -> Self {
        Self { folder }
    }

    fn path(&self, key: &str) -> PathBuf {
        self.folder.join(format!("{key}{SUFFIX}"))
    }
}

fn refused(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, what.to_owned())
}

/// Reads a whole item into one zeroing buffer sized from the file's length, so the
/// read never grows (and leaves behind) a smaller buffer.
fn read_item(path: &Path) -> io::Result<Option<SecretBytes>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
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
    let mut file = fs::File::open(path)?;
    let mut out = Zeroizing::new(Vec::with_capacity(len + 1));
    (&mut file)
        .take((MAX_ITEM_BYTES + 1) as u64)
        .read_to_end(&mut out)?;
    if out.len() > MAX_ITEM_BYTES {
        return Err(refused("a connection item is larger than 64 KiB"));
    }
    Ok(Some(SecretBytes::from_zeroizing(out)))
}

impl SecretStore for FileStore {
    fn backend(&self) -> Backend {
        Backend::File
    }

    fn put(&self, key: &str, item: &SecretBytes) -> io::Result<()> {
        check_key(key)?;
        check_item(item)?;
        private_file::create_dir(&self.folder, true)?;
        let mut nonce = [0u8; 8];
        super::fill_random(&mut nonce)?;
        let nonce: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
        let temp = self.folder.join(format!(".{key}.{nonce}.new"));
        let written = (|| {
            let mut file = private_file::open(&temp, Create::New)?;
            file.write_all(item.expose())?;
            file.sync_all()?;
            fs::rename(&temp, self.path(key))
        })();
        if written.is_err() {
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
        match fs::remove_file(self.path(key)) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    }

    fn keys(&self) -> io::Result<Vec<String>> {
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
        let folder_mode = fs::metadata(root.join("connections"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(folder_mode & 0o777, 0o700);
        let file_mode = fs::metadata(store.path("cn_a"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(file_mode & 0o777, 0o600);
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
}
