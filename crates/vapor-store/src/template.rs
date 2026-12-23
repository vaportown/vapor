// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Test builds migrate one empty database per process and copy it into every new store,
//! instead of running every script for every test. A database that already exists is still
//! migrated in place.

use super::{SqliteConn, VaporStore, session_views};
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
    own_event_log(&conn)?;
    Ok(VaporStore::with_conn(conn, device_id))
}

/// Fills `path`, where there is no database yet.
pub(super) fn file(path: &Path, device_id: &str) -> Result<VaporStore, String> {
    static EMPTY: Once<[Vec<u8>; 2]> = OnceLock::new();
    let [main, witness] = EMPTY
        .get_or_init(empty_files)
        .as_ref()
        .map_err(Clone::clone)?;
    // Another opener can be faster. Then its database is the one that counts.
    if !SqliteConn::seed_bytes_to_file(path, main)? {
        return VaporStore::from_conn(SqliteConn::open_durable(path)?, device_id);
    }
    let conn = SqliteConn::open_existing_unsynced(path)?;
    own_event_log(&conn)?;
    conn.exec_batch("PRAGMA main.synchronous=FULL;")?;
    if let Some(beside) = session_views::witness_path(&conn)?
        && std::fs::symlink_metadata(&beside).is_err()
    {
        SqliteConn::seed_bytes_to_file(&beside, witness)?;
    }
    Ok(VaporStore::with_conn(conn, device_id))
}

/// A migrated database without rows, and its witness.
fn empty_files() -> Result<[Vec<u8>; 2], String> {
    let dir = std::env::temp_dir().join(format!("vapor-store-seed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("vapor.db");
    let files = (|| {
        let conn = SqliteConn::open_file(&path)?;
        conn.exec_batch("PRAGMA synchronous=OFF;")?;
        let store = VaporStore::from_conn(conn, "")?;
        let beside = {
            let db = store.lock();
            db.conn
                .exec_batch("PRAGMA main.wal_checkpoint(TRUNCATE);")?;
            session_views::witness_path(&db.conn)?.ok_or("the database has no path")?
        };
        drop(store);
        let read = |path: &Path| std::fs::read(path).map_err(|e| e.to_string());
        Ok([read(&path)?, read(&beside)?])
    })();
    let _ = std::fs::remove_dir_all(&dir);
    files
}

/// Each database needs an event log of its own.
fn own_event_log(conn: &SqliteConn) -> Result<(), String> {
    let changed = conn.execute(
        "UPDATE _vapor_meta SET value=lower(hex(randomblob(16))) WHERE key='events_log_id'",
        &[],
    )?;
    if changed != 1 {
        return Err("the empty database has no event log".into());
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
        let mut out: Vec<_> = query(
            "SELECT 'main', type, name, sql FROM main.sqlite_schema UNION ALL
             SELECT 'witness', type, name, sql FROM view_witness.sqlite_schema ORDER BY 1, 3, 2",
        )
        .iter()
        .map(|row| format!("{row:?}"))
        .collect();
        for pragma in ["journal_mode", "synchronous", "foreign_keys"] {
            out.push(format!("{pragma} {:?}", query(&format!("PRAGMA {pragma}"))));
        }
        for table in query("SELECT name FROM sqlite_schema WHERE type='table' ORDER BY name") {
            let own = if table.text(0) == "_vapor_meta" {
                " WHERE key NOT IN ('events_log_id','schema_build')"
            } else {
                ""
            };
            let rows = query(&format!("SELECT * FROM \"{}\"{own}", table.text(0)));
            out.extend(rows.iter().map(|row| format!("{}: {row:?}", table.text(0))));
        }
        out
    }

    #[test]
    fn a_copied_database_is_what_the_scripts_make_and_has_its_own_event_log() {
        let dir = TestDir::new("vapor-store-template");
        let migrated =
            VaporStore::from_conn(SqliteConn::open_in_memory().unwrap(), "h").unwrap();
        let copied = VaporStore::open_in_memory("h").unwrap();
        assert!(contents(&migrated).len() > 50);
        assert_eq!(contents(&copied), contents(&migrated));

        let conn = SqliteConn::open_durable(&dir.join("migrated.db")).unwrap();
        let migrated_file = VaporStore::from_conn(conn, "h").unwrap();
        let copied_file = VaporStore::open(&dir.join("copied.db"), "h").unwrap();
        assert_eq!(contents(&copied_file), contents(&migrated_file));
        let ids = [&migrated, &copied, &migrated_file, &copied_file]
            .map(|store| store.event_log_id().unwrap());
        assert!(ids.iter().all(|id| id.len() == 32), "{ids:?}");
        let distinct: std::collections::BTreeSet<_> = ids.iter().collect();
        assert_eq!(distinct.len(), ids.len(), "{ids:?}");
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
        assert_eq!(number("PRAGMA main.synchronous"), 2);
    }
}
