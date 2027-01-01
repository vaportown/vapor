// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Test builds migrate one empty database per process and copy it into every new store,
//! instead of running every script for every test. A database that already exists is still
//! migrated in place.

use super::{SqliteConn, VaporStore};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

type Once<T> = OnceLock<Result<T, String>>;

pub(super) fn in_memory(device_id: &str) -> Result<VaporStore, String> {
    static EMPTY: Once<Mutex<SqliteConn>> = OnceLock::new();
    let empty = EMPTY
        .get_or_init(|| {
            let conn = SqliteConn::open_in_memory()?;
            super::schema::migrate(&conn)?;
            Ok(Mutex::new(conn))
        })
        .as_ref()
        .map_err(Clone::clone)?;
    let conn = SqliteConn::open_in_memory()?;
    let conn = conn.copy_from(&empty.lock().unwrap_or_else(|e| e.into_inner()))?;
    assign_identities(&conn)?;
    Ok(VaporStore::with_conn(conn, device_id))
}

/// Fills `path`, where there is no database yet.
pub(super) fn file(path: &Path, device_id: &str) -> Result<VaporStore, String> {
    static EMPTY: Once<Vec<u8>> = OnceLock::new();
    let empty = EMPTY
        .get_or_init(empty_file)
        .as_ref()
        .map_err(Clone::clone)?;
    // Another opener can be faster. Then its database is the one that counts.
    if !SqliteConn::seed_bytes_to_file(path, empty)? {
        return VaporStore::from_file(path, device_id);
    }
    let conn = SqliteConn::open_existing_unsynced(path)?;
    assign_identities(&conn)?;
    conn.exec_batch("PRAGMA synchronous=FULL; PRAGMA journal_size_limit=8388608;")?;
    VaporStore::with_file_conn(conn, path, device_id)
}

/// A migrated database without rows.
fn empty_file() -> Result<Vec<u8>, String> {
    let dir = std::env::temp_dir().join(format!("vapor-store-seed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("vapor.db");
    let file = (|| {
        let conn = SqliteConn::open_file(&path)?;
        conn.exec_batch("PRAGMA synchronous=OFF;")?;
        super::schema::migrate(&conn)?;
        conn.exec_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        drop(conn);
        std::fs::read(&path).map_err(|e| e.to_string())
    })();
    let _ = std::fs::remove_dir_all(&dir);
    file
}

/// Only fresh test stores get new identities. Reopening preserves both.
fn assign_identities(conn: &SqliteConn) -> Result<(), String> {
    let changed = conn.execute(
        "UPDATE _vapor_meta SET value=lower(hex(randomblob(16))) WHERE key='events_log_id'",
        &[],
    )?;
    if changed != 1 {
        return Err("the empty database has no event log".into());
    }
    let changed = conn.execute(
        "UPDATE field_edit_ids SET event=randomblob(16) WHERE seq=0",
        &[],
    )?;
    if changed != 1 {
        return Err("the empty database has no Field history identity".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TestDir;

    /// The schema and the rows, without what each database has of its own.
    fn contents(store: &VaporStore) -> Vec<String> {
        let db = store.lock();
        let query = |sql: &str| db.conn.query(sql, &[]).unwrap();
        let mut out: Vec<_> = query("SELECT type, name, sql FROM sqlite_schema ORDER BY 2, 1")
            .iter()
            .map(|row| format!("{row:?}"))
            .collect();
        for pragma in ["journal_mode", "synchronous", "foreign_keys"] {
            out.push(format!("{pragma} {:?}", query(&format!("PRAGMA {pragma}"))));
        }
        for table in query("SELECT name FROM sqlite_schema WHERE type='table' ORDER BY name") {
            let own = match table.text(0) {
                "_vapor_meta" => " WHERE key NOT IN ('events_log_id','schema_build')",
                "field_edit_ids" => " WHERE seq<>0",
                _ => "",
            };
            let rows = query(&format!("SELECT * FROM \"{}\"{own}", table.text(0)));
            out.extend(rows.iter().map(|row| format!("{}: {row:?}", table.text(0))));
        }
        out
    }

    #[test]
    fn a_copied_database_is_what_the_scripts_make_and_has_its_own_event_log() {
        let dir = TestDir::new("vapor-store-template");
        let migrated = VaporStore::from_conn(SqliteConn::open_in_memory().unwrap(), "h").unwrap();
        let copied = VaporStore::open_in_memory("h").unwrap();
        assert!(contents(&migrated).len() > 50);
        assert_eq!(contents(&copied), contents(&migrated));

        let conn = SqliteConn::open_durable(&dir.join("migrated.db")).unwrap();
        let migrated_file = VaporStore::from_conn(conn, "h").unwrap();
        let copied_file = VaporStore::open(&dir.join("copied.db"), "h").unwrap();
        assert_eq!(contents(&copied_file), contents(&migrated_file));
        // [field.project] Two stores seeded from the same template represent
        // independent installations, unlike two copies of a person's backup.
        let second = VaporStore::open_in_memory("h").unwrap();
        let stores = [&migrated, &copied, &second, &migrated_file, &copied_file];
        let logs = stores.map(|store| store.event_log_id().unwrap());
        let origins = stores.map(|store| {
            let sql = "SELECT hex(event) FROM field_edit_ids WHERE seq=0 AND typeof(event)='blob'";
            let rows = store.lock().conn.query(sql, &[]).unwrap();
            rows[0].get_string(0)
        });
        for ids in [logs, origins] {
            assert!(ids.iter().all(|id| id.len() == 32), "{ids:?}");
            let distinct: std::collections::BTreeSet<_> = ids.iter().collect();
            assert_eq!(distinct.len(), ids.len(), "{ids:?}");
        }
    }

    #[test]
    fn a_copy_never_replaces_the_database_of_a_faster_opener() {
        let dir = TestDir::new("vapor-template-race");
        let path = dir.join("vapor.db");
        let first = VaporStore::open(&path, "host").unwrap();
        let id = first.event_log_id().unwrap();
        first
            .lock()
            .conn
            .exec_batch("CREATE TABLE winner(value); INSERT INTO winner VALUES(42);")
            .unwrap();
        // The second one saw no file at this path either.
        let second = file(&path, "host").unwrap();
        assert_eq!(second.event_log_id().unwrap(), id);
        let db = second.lock();
        let number = |sql: &str| db.conn.query(sql, &[]).unwrap()[0].get_i64(0);
        assert_eq!(number("SELECT value FROM winner"), 42);
        assert_eq!(number("PRAGMA synchronous"), 2);
    }
}
