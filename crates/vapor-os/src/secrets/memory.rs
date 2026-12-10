// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The in-memory store test builds use. Items are copied in and out, and every copy is
//! zeroed when it is dropped or replaced.

use std::collections::BTreeMap;
use std::io;
use std::sync::Mutex;

use super::{Backend, SecretBytes, SecretStore, check_item, check_key};

#[derive(Default)]
pub(crate) struct MemoryStore {
    items: Mutex<BTreeMap<String, SecretBytes>>,
}

impl MemoryStore {
    fn items(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, SecretBytes>> {
        self.items.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl SecretStore for MemoryStore {
    fn backend(&self) -> Backend {
        Backend::Memory
    }

    fn put(&self, key: &str, item: &SecretBytes) -> io::Result<()> {
        check_key(key)?;
        check_item(item)?;
        self.items()
            .insert(key.to_owned(), SecretBytes::copy_of(item.expose()));
        Ok(())
    }

    fn get(&self, key: &str) -> io::Result<Option<SecretBytes>> {
        check_key(key)?;
        Ok(self
            .items()
            .get(key)
            .map(|item| SecretBytes::copy_of(item.expose())))
    }

    fn delete(&self, key: &str) -> io::Result<bool> {
        check_key(key)?;
        Ok(self.items().remove(key).is_some())
    }

    fn keys(&self) -> io::Result<Vec<String>> {
        Ok(self.items().keys().cloned().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_get_delete_and_list() {
        let store = MemoryStore::default();
        assert!(store.get("cn_a").unwrap().is_none());
        store.put("cn_a", &SecretBytes::copy_of(b"one")).unwrap();
        store.put("cn_b", &SecretBytes::copy_of(b"two")).unwrap();
        store.put("cn_a", &SecretBytes::copy_of(b"three")).unwrap();
        assert_eq!(store.get("cn_a").unwrap().unwrap().expose(), b"three");
        assert_eq!(store.keys().unwrap(), ["cn_a", "cn_b"]);
        assert!(store.delete("cn_a").unwrap());
        assert!(!store.delete("cn_a").unwrap());
        assert_eq!(store.keys().unwrap(), ["cn_b"]);
        assert_eq!(
            store
                .put("../x", &SecretBytes::copy_of(b"x"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        let big = SecretBytes::copy_of(&vec![0u8; super::super::MAX_ITEM_BYTES + 1]);
        assert!(store.put("cn_c", &big).is_err());
    }
}
