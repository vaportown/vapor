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

pub(super) fn sql(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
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
        let mut db = SqliteConn::open_file(&path)
            .map_err(sql)?
            .into_companion_connection();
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
        db.execute_batch(include_str!("journal.sql")).map_err(sql)?;
        let delivery = files.child("delivery".as_ref())?;
        Ok(Self {
            db,
            library,
            store,
            delivery,
        })
    }
}
