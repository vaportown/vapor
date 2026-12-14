// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Bind the local manifest to its object directory and name key before interpreting
//! any unknown entry. An unrelated or lost database must not reorganize a library.

use crate::objects::Objects;
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use std::io::{self, Read, Write};
use vapor_os::{
    object_dir::{is_read_only, read_only},
    rusqlite::{Connection, OptionalExtension, TransactionBehavior},
};

pub(crate) struct Binding([u8; 64]);

const REQUIRED_SCHEMA_OBJECTS: &[(&str, &str)] = &[
    ("table", "file_admission"),
    ("index", "file_admission_by_actor"),
    ("index", "file_by_holder"),
    ("table", "file_holder"),
    ("table", "file_library_binding"),
    ("table", "file_manifest"),
    ("index", "file_manifest_digest"),
    ("index", "file_manifest_listing"),
    ("table", "file_pause_member"),
    ("table", "file_pin"),
    ("table", "file_purge_pause"),
    ("table", "file_retention_rule"),
    ("table", "file_trash"),
    ("index", "file_trash_recent"),
];

const SCHEMA_READY_SQL: &str = "SELECT COUNT(*) FROM sqlite_master WHERE
    (type = 'table' AND name IN (
        'file_admission',
        'file_holder',
        'file_library_binding',
        'file_manifest',
        'file_pause_member',
        'file_pin',
        'file_purge_pause',
        'file_retention_rule',
        'file_trash'
    ))
    OR (type = 'index' AND name IN (
        'file_admission_by_actor',
        'file_by_holder',
        'file_manifest_digest',
        'file_manifest_listing',
        'file_trash_recent'
    ))";

fn mismatch() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "the file directory, manifest, and name key do not match",
    )
}
fn sql(err: vapor_os::rusqlite::Error) -> io::Error {
    io::Error::other(err)
}
fn database_binding(db: &Connection) -> io::Result<Option<Vec<u8>>> {
    db.query_row(
        "SELECT binding FROM file_library_binding WHERE singleton=1",
        [],
        |r| r.get(0),
    )
    .optional()
    .map_err(sql)
}
fn read_existing_disk_binding(objects: &Objects) -> io::Result<Option<Vec<u8>>> {
    match objects.files.read("library-id".as_ref()) {
        Ok(file) => {
            if !is_read_only(&file)? {
                return Ok(None);
            }
            let mut buf = Vec::new();
            file.take(65).read_to_end(&mut buf)?;
            Ok(Some(buf))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}
fn read_disk_binding(objects: &Objects) -> io::Result<Option<Vec<u8>>> {
    match objects.files.read("library-id".as_ref()) {
        Ok(file) => {
            if read_only(&file)? {
                file.sync_all()?;
            }
            let mut buf = Vec::new();
            file.take(65).read_to_end(&mut buf)?;
            Ok(Some(buf))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}
fn sign_tag(key: &[u8; 32], id: &[u8]) -> hmac::Tag {
    let hk = hmac::Key::new(hmac::HMAC_SHA256, key);
    let mut h = hmac::Context::with_key(&hk);
    h.update(b"vapor-files-local-binding-v1");
    h.update(id);
    h.sign()
}
fn verify_binding_bytes(key: &[u8; 32], raw: &[u8]) -> io::Result<[u8; 64]> {
    let data: [u8; 64] = raw.try_into().map_err(|_| mismatch())?;
    if sign_tag(key, &data[..32]).as_ref() != &data[32..] {
        return Err(mismatch());
    }
    Ok(data)
}
impl Binding {
    pub(crate) fn bytes(&self) -> &[u8; 64] {
        &self.0
    }

    pub(crate) fn check(&self, db: &Connection) -> io::Result<()> {
        if database_binding(db)?.as_deref() == Some(&self.0[..]) {
            Ok(())
        } else {
            Err(mismatch())
        }
    }
    pub(crate) fn try_open_existing(
        objects: &Objects,
        db: &Connection,
        key: &[u8; 32],
    ) -> io::Result<Option<Self>> {
        let before = {
            let tx = db.unchecked_transaction().map_err(sql)?;
            let count: i64 = tx
                .query_row(SCHEMA_READY_SQL, [], |r| r.get(0))
                .map_err(sql)?;
            if count != REQUIRED_SCHEMA_OBJECTS.len() as i64 {
                return Ok(None);
            }
            let pause_seeded: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM file_purge_pause WHERE singleton=1)",
                    [],
                    |r| r.get(0),
                )
                .map_err(sql)?;
            if !pause_seeded {
                return Ok(None);
            }
            let Some(before) = database_binding(&tx)? else {
                return Ok(None);
            };
            before
        };
        let Some(disk) = read_existing_disk_binding(objects)? else {
            return Ok(None);
        };
        if before != disk {
            return Err(mismatch());
        }
        Ok(Some(Self(verify_binding_bytes(key, &disk)?)))
    }
    pub(crate) fn open(objects: &Objects, db: &mut Connection, key: &[u8; 32]) -> io::Result<Self> {
        if let Some(bound) = Self::try_open_existing(objects, db, key)? {
            return Ok(bound);
        }
        let _lock = objects.admission_lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql)?;
        crate::manifest::initialize(&tx)?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS file_library_binding(singleton INTEGER PRIMARY KEY CHECK(singleton=1),binding BLOB NOT NULL CHECK(length(binding)=64));").map_err(sql)?;
        let before = database_binding(&tx)?;
        let disk = read_disk_binding(objects)?;
        if before.is_none() || disk.is_none() {
            let named: bool = tx
                .query_row("SELECT EXISTS(SELECT 1 FROM file_manifest)", [], |r| {
                    r.get(0)
                })
                .map_err(sql)?;
            if named || !objects.empty_for_binding()? {
                return Err(mismatch());
            }
        } else if before != disk {
            return Err(mismatch());
        }
        let bytes = match disk.as_ref().or(before.as_ref()) {
            Some(v) => verify_binding_bytes(key, v)?,
            None => {
                let mut data = [0; 64];
                SystemRandom::new()
                    .fill(&mut data[..32])
                    .map_err(|_| io::Error::other("system random unavailable"))?;
                let mac = sign_tag(key, &data[..32]);
                data[32..].copy_from_slice(mac.as_ref());
                data
            }
        };
        if disk.is_none() {
            let tmp = super::objects::unique()?;
            let mut f = objects.incoming.create(tmp.as_ref())?;
            f.write_all(&bytes)?;
            read_only(&f)?;
            f.sync_all()?;
            objects
                .incoming
                .move_to(tmp.as_ref(), &objects.files, "library-id".as_ref())?;
            objects.files.sync()?;
            objects.incoming.sync()?;
        }
        if before.is_none() {
            tx.execute(
                "INSERT INTO file_library_binding(singleton,binding) VALUES(1,?1)",
                [bytes.as_slice()],
            )
            .map_err(sql)?;
        }
        tx.commit().map_err(sql)?;
        Ok(Self(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    use vapor_store::sqlite_ffi::open_raw_for_tests;

    #[test]
    fn fast_path_schema_list_matches_manifest_ddl_and_preserves_tamper_checks() {
        let dir = tempdir().unwrap();
        let mut db = open_raw_for_tests(":memory:").unwrap();
        let objects = Objects::open(dir.path()).unwrap();
        let key = [42; 32];
        let bound = Binding::open(&objects, &mut db, &key).unwrap();
        bound.check(&db).unwrap();

        let actual: Vec<(String, String)> = {
            let mut stmt = db
                .prepare(
                    "SELECT type, name FROM sqlite_master
                     WHERE name NOT LIKE 'sqlite_%'
                     ORDER BY name",
                )
                .unwrap();
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        let expected: Vec<(String, String)> = REQUIRED_SCHEMA_OBJECTS
            .iter()
            .map(|(t, n)| ((*t).into(), (*n).into()))
            .collect();
        assert_eq!(actual, expected);
        let count: i64 = db.query_row(SCHEMA_READY_SQL, [], |r| r.get(0)).unwrap();
        assert_eq!(count, REQUIRED_SCHEMA_OBJECTS.len() as i64);

        // Fast path succeeds while the object store's admission lock is held elsewhere.
        let held = objects.admission_lock().unwrap();
        assert!(Binding::open(&objects, &mut db, &key).is_ok());
        assert!(Binding::open(&objects, &mut db, &[7; 32]).is_err());
        drop(held);

        // Tampering with the database row fails closed on the fast path.
        let saved: Vec<u8> = db
            .query_row(
                "SELECT binding FROM file_library_binding WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let mut altered = saved.clone();
        altered[0] ^= 1;
        db.execute(
            "UPDATE file_library_binding SET binding=?1 WHERE singleton=1",
            [altered.as_slice()],
        )
        .unwrap();
        assert!(Binding::open(&objects, &mut db, &key).is_err());
        db.execute(
            "UPDATE file_library_binding SET binding=?1 WHERE singleton=1",
            [saved.as_slice()],
        )
        .unwrap();
        assert!(Binding::open(&objects, &mut db, &key).is_ok());
    }
}
