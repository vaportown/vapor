// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The trigger engine is gone. The tables stay, so the migration that completes them
//! stays too. The other names stay until their callers are removed.

use serde_json::Value;
use vapor_events::Timestamp;

use super::VaporStore;
use crate::sqlite_ffi::SqliteConn;

pub const PERSON: &str = "user";
pub const CORE: &str = "core";

/// Adds the `phase` column that `triggers.sql` does not make, to a database any build
/// wrote. Additive and idempotent.
pub(crate) fn migrate(conn: &SqliteConn) -> Result<(), String> {
    let has_phase = !conn
        .query(
            "SELECT 1 FROM pragma_table_info('trigger_firings') WHERE name = 'phase'",
            &[],
        )?
        .is_empty();
    if !has_phase {
        add_phase(conn)?;
    }
    Ok(())
}

/// Another process opening the same file may add the column first.
fn add_phase(conn: &SqliteConn) -> Result<(), String> {
    match conn.exec_batch("ALTER TABLE trigger_firings ADD COLUMN phase TEXT") {
        Err(err) if err.contains("duplicate column") => Ok(()),
        other => other,
    }
}

pub struct TriggerRow {
    pub id: String,
    pub name: String,
    pub owner: String,
    pub enabled: bool,
}

pub struct FiringRow {
    pub id: String,
    pub first_event: Option<u64>,
}

pub enum TriggerChange {
    Create {
        name: String,
        spec: Value,
        enabled: bool,
    },
    Disable,
}

pub struct TriggerCommand {
    pub request_id: String,
    pub owner: String,
    pub target: Option<String>,
    pub expected_revision: Option<u64>,
    pub change: TriggerChange,
    pub body: String,
}

#[derive(Debug)]
pub enum TriggerError {}

pub struct Written {
    pub head: Option<u64>,
}

#[derive(Clone, Copy)]
pub struct TriggerRetention;

impl TriggerRetention {
    pub const DEFAULT: Self = Self;
}

impl VaporStore {
    pub fn trigger_command(
        &self,
        _host: &str,
        _cmd: &TriggerCommand,
        _now: Timestamp,
    ) -> Result<Written, TriggerError> {
        Ok(Written { head: None })
    }

    pub fn triggers(&self) -> Result<(u64, Vec<TriggerRow>), String> {
        Ok((0, Vec::new()))
    }

    pub fn trigger(&self, _target: &str) -> Result<Option<TriggerRow>, String> {
        Ok(None)
    }

    pub fn prune_triggers_until(
        &self,
        _policy: TriggerRetention,
        _now_ms: u64,
        _stop: &dyn Fn() -> bool,
    ) -> Result<u64, String> {
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Opening a new database runs the migration after the schema. Without the column,
    // a build that still writes it fails.
    #[test]
    fn a_new_database_has_the_phase_column_and_migrating_again_is_fine() {
        let store = VaporStore::open_in_memory("host").unwrap();
        let guard = store.inner.lock().unwrap();
        guard
            .conn
            .query("SELECT phase FROM trigger_firings", &[])
            .unwrap();
        migrate(&guard.conn).unwrap();
        add_phase(&guard.conn).unwrap();
    }
}
