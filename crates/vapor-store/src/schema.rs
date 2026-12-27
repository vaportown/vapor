// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Makes the tables, and brings an older database to them.

use crate::sqlite_ffi::SqliteConn;
use crate::{landings, shepherd};

fn scripts() -> Result<String, String> {
    const SIZE: usize = include!(concat!(env!("OUT_DIR"), "/schema.len"));
    let packed = include_bytes!(concat!(env!("OUT_DIR"), "/schema.z"));
    miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(packed, SIZE)
        .ok()
        .filter(|bytes| bytes.len() == SIZE)
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or_else(|| "Vapor could not read its embedded schema.".into())
}

/// The `_vapor_meta` value an open records once it has migrated a store: this version, its
/// scripts, and SQLite's schema cookie, which every schema change advances. A later open
/// that reads the same value knows the scripts would change nothing.
fn mark(conn: &SqliteConn) -> Result<String, String> {
    let build = concat!(env!("CARGO_PKG_VERSION"), "-", env!("VAPOR_SCHEMA_DIGEST"));
    let rows = conn.query("PRAGMA main.schema_version", &[])?;
    let cookie = rows.first().ok_or("SQLite reported no schema version")?;
    Ok(format!("{build}:{}", cookie.get_i64(0)))
}

/// Whether this build migrated the store and nothing has changed its schema since:
/// not an older or newer build, a restored file, or a person's own SQL.
fn is_current(conn: &SqliteConn) -> bool {
    // A new database has no `_vapor_meta` yet, so the read fails and it is migrated.
    let Ok(rows) = conn.query(
        "SELECT value FROM _vapor_meta WHERE key='schema_build'",
        &[],
    ) else {
        return false;
    };
    rows.first()
        .is_some_and(|row| mark(conn).is_ok_and(|mark| row.get_string(0) == mark))
}

/// Records, inside the migration's own transaction, that this build's scripts made this
/// schema. Recorded any later, it could name another build's change as this one's.
fn record(conn: &SqliteConn) -> Result<(), String> {
    // The cookie read inside the write transaction counts its own uncommitted DDL.
    conn.execute(
        "INSERT OR REPLACE INTO _vapor_meta(key,value) VALUES('schema_build',?1)",
        &[mark(conn)?.into()],
    )
    .map(drop)
}

#[cfg(test)]
thread_local! {
    /// How many times this thread ran the scripts, for the tests that skip them.
    static RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// SQL another build runs on the same file right after this thread's migration commits.
    static AFTER: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// Brings a database to this version's tables. A store that this build already migrated
/// skips the scripts.
pub(crate) fn migrate(conn: &SqliteConn) -> Result<(), String> {
    if !is_current(conn) {
        #[cfg(test)]
        RUNS.with(|runs| runs.set(runs.get() + 1));
        let sql = scripts()?;
        // One transaction: a script that fails leaves the database as it was.
        conn.with_tx(|tx| {
            for script in sql.split('\0') {
                tx.exec_batch(script)?;
            }
            landings::migrate(tx)?;
            crate::summaries::automatic::migrate_queue(tx)?;
            record(tx)
        })?;
        #[cfg(test)]
        if let Some(sql) = AFTER.with(std::cell::Cell::take) {
            conn.exec_batch(sql)?;
        }
    }
    shepherd::migrate(conn)
}

#[cfg(test)]
#[path = "schema_mark_tests.rs"]
mod tests;
