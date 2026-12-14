// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use ring::rand::{SecureRandom, SystemRandom};
use vapor_os::rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use vapor_store::sqlite_ffi::SqliteConn;

pub(super) struct Service {
    pub(super) db: Connection,
    pub(super) library: Library,
    pub(super) store: vapor_store::VaporStore,
    pub(super) delivery: vapor_os::object_dir::ObjectDir,
}

pub(super) const REQUIRED_JOURNAL_OBJECTS: &[(&str, &str)] = &[
    ("table", "file_standalone_key"),
    ("trigger", "local_file_acknowledged"),
    ("table", "local_file_audit"),
    ("index", "local_file_due_by_subject"),
    ("table", "local_file_grant"),
    ("table", "local_file_intent"),
    ("trigger", "local_file_paused"),
    ("index", "local_file_pending"),
    ("table", "local_file_quota_notice"),
    ("trigger", "local_file_removed"),
    ("trigger", "local_file_restored"),
    ("trigger", "local_file_resumed"),
    ("trigger", "local_file_trashed"),
    ("table", "local_file_version"),
    ("trigger", "local_version_file_holder_delete"),
    ("trigger", "local_version_file_holder_insert"),
    ("trigger", "local_version_file_holder_update"),
    ("trigger", "local_version_file_manifest_delete"),
    ("trigger", "local_version_file_manifest_insert"),
    ("trigger", "local_version_file_manifest_update"),
    ("trigger", "local_version_file_pin_delete"),
    ("trigger", "local_version_file_pin_insert"),
    ("trigger", "local_version_file_trash_update"),
];

const JOURNAL_READY_SQL: &str = "SELECT COUNT(*) FROM sqlite_master WHERE
    (type = 'table' AND name IN (
        'file_standalone_key',
        'local_file_audit',
        'local_file_grant',
        'local_file_intent',
        'local_file_quota_notice',
        'local_file_version'
    ))
    OR (type = 'index' AND name IN (
        'local_file_due_by_subject',
        'local_file_pending'
    ))
    OR (type = 'trigger' AND name IN (
        'local_file_acknowledged',
        'local_file_paused',
        'local_file_removed',
        'local_file_restored',
        'local_file_resumed',
        'local_file_trashed',
        'local_version_file_holder_delete',
        'local_version_file_holder_insert',
        'local_version_file_holder_update',
        'local_version_file_manifest_delete',
        'local_version_file_manifest_insert',
        'local_version_file_manifest_update',
        'local_version_file_pin_delete',
        'local_version_file_pin_insert',
        'local_version_file_trash_update'
    ))";

pub(super) fn sql(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

fn try_open_ready(db: &Connection) -> io::Result<Option<[u8; 32]>> {
    let tx = db.unchecked_transaction().map_err(sql)?;
    let count: i64 = tx
        .query_row(JOURNAL_READY_SQL, [], |r| r.get(0))
        .map_err(sql)?;
    if count != REQUIRED_JOURNAL_OBJECTS.len() as i64 {
        return Ok(None);
    }
    let version_seeded: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM local_file_version WHERE singleton=1)",
            [],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if !version_seeded {
        return Ok(None);
    }
    let Some(bytes): Option<Vec<u8>> = tx
        .query_row(
            "SELECT key FROM file_standalone_key WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?
    else {
        return Ok(None);
    };
    let key = bytes.try_into().map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidData, "invalid local file library key")
    })?;
    Ok(Some(key))
}

impl Service {
    pub(super) fn open(state: &DaemonState) -> io::Result<Self> {
        let path = state.database_path().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "file storage requires a local data directory",
            )
        })?;
        let dir = path
            .parent()
            .ok_or_else(|| io::Error::other("missing data directory"))?;
        let store = state.vapor_store()?;
        let mut db = SqliteConn::open_durable(&path)
            .map_err(sql)?
            .into_companion_connection();
        if let Some(files) = vapor_os::object_dir::ObjectDir::open_existing(dir, "files")?
            && let Some(delivery) = files.child_existing("delivery".as_ref())?
            && let Some(key) = try_open_ready(&db)?
            && let Some(library) = Library::try_open_existing(dir, &db, key)?
        {
            return Ok(Self {
                db,
                library,
                store,
                delivery,
            });
        }
        let files = vapor_os::object_dir::ObjectDir::open(dir, "files")?;
        let key = {
            let _lock = files.lock()?;
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sql)?;
            tx.execute_batch("CREATE TABLE IF NOT EXISTS file_standalone_key (
                singleton INTEGER PRIMARY KEY CHECK(singleton=1), key BLOB NOT NULL CHECK(length(key)=32))").map_err(sql)?;
            let current: Option<Vec<u8>> = tx
                .query_row(
                    "SELECT key FROM file_standalone_key WHERE singleton=1",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sql)?;
            let key = match current {
                Some(bytes) => bytes.try_into().map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "invalid local file library key")
                })?,
                None => {
                    let bound: bool = tx
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table'
                         AND name IN ('file_library_binding','file_manifest'))",
                            [],
                            |r| r.get(0),
                        )
                        .map_err(sql)?;
                    if bound || files.entries()?.iter().any(|name| name != ".write-lock") {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "the existing local file library requires its original key",
                        ));
                    }
                    let mut key = [0; 32];
                    SystemRandom::new()
                        .fill(&mut key)
                        .map_err(|_| io::Error::other("system random source unavailable"))?;
                    tx.execute("INSERT INTO file_standalone_key VALUES(1,?1)", [&key[..]])
                        .map_err(sql)?;
                    key
                }
            };
            tx.commit().map_err(sql)?;
            key
        };
        let library = Library::open(dir, &mut db, key)?;
        let delivery = files.child("delivery".as_ref())?;
        {
            let _lock = files.lock()?;
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sql)?;
            tx.execute_batch(include_str!("journal.sql")).map_err(sql)?;
            tx.commit().map_err(sql)?;
        }
        Ok(Self {
            db,
            library,
            store,
            delivery,
        })
    }
}
