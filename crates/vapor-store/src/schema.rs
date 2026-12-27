// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Makes the tables, and brings an older database to them.

use crate::sqlite_ffi::SqliteConn;
use crate::{landings, shepherd};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

/// In the order they run. Each one can run again on a database that has its tables.
const SCRIPTS: &[&str] = &[
    include_str!("schema.sql"),
    include_str!("session_input.sql"),
    include_str!("missions.sql"),
    include_str!("events.sql"),
    include_str!("landings.sql"),
    include_str!("notifications.sql"),
    include_str!("disk_watch.sql"),
    include_str!("definitions.sql"),
    include_str!("harness_health.sql"),
    include_str!("harness_quota_history.sql"),
    include_str!("session_limit_history.sql"),
    include_str!("usage_readings.sql"),
    include_str!("shepherd.sql"),
    include_str!("retired.sql"),
    include_str!("used.sql"),
    include_str!("mission_limits.sql"),
    include_str!("mission_auto_stop.sql"),
    include_str!("field.sql"),
    include_str!("verification.sql"),
    include_str!("views.sql"),
    include_str!("work.sql"),
    include_str!("work/delivery.sql"),
    include_str!("monitors.sql"),
];

/// The `_vapor_meta` value an open records once it has migrated a store: this version, its
/// scripts, and SQLite's schema cookie, which every schema change advances. A later open
/// that reads the same value knows the scripts would change nothing.
fn mark(conn: &SqliteConn) -> Result<String, String> {
    static BUILD: OnceLock<String> = OnceLock::new();
    let build = BUILD.get_or_init(|| {
        // The summary queue is installed only on opt-in, but an existing
        // queue still needs to migrate when its definition changes.
        let mut source = SCRIPTS.concat();
        source.push_str(include_str!("automatic_summaries.sql"));
        let scripts = Sha256::digest(source);
        format!("{}-{scripts:x}", env!("CARGO_PKG_VERSION"))
    });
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
        // One transaction: a script that fails leaves the database as it was.
        conn.with_tx(|tx| {
            for script in SCRIPTS {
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
