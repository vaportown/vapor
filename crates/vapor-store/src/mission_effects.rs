// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Chapter summaries and their receipts. The files live here because the removed
//! mission actor's journal held them first, and the tables keep their names.

use super::VaporStore;
use super::sqlite_ffi::SqliteConn;

impl super::StoreInner {
    fn effects_host(&self) -> Option<&str> {
        self.mission_shadow_host
            .as_deref()
            .filter(|_| self.mission_effects_enabled)
    }
}

impl VaporStore {
    /// Whether this process requested the on level, independent of saved tables.
    pub fn mission_effects_enabled(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mission_effects_enabled
    }

    /// Prepares the journal tables. Only tests of the summary chain call this.
    pub fn enable_mission_effects(&self) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if inner.mission_shadow_host.is_none() {
            return Err("mission execution requires local mission membership".into());
        }
        inner.conn.with_tx(|conn| {
            migrate_inbox(conn)?;
            conn.exec_batch(&crate::schema::optional()?.calls)?;
            conn.exec_batch(&crate::schema::optional()?.effects)
        })?;
        inner.mission_effects_enabled = true;
        Ok(())
    }

    pub fn mission_limit_edits_enabled(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mission_limit_edits_enabled
    }

    pub fn prune_mission_journal_until(
        &self,
        _at: u64,
        _stop: &dyn Fn() -> bool,
    ) -> Result<u64, String> {
        Ok(0)
    }

    pub fn mission_launch_definition(&self, _max_bytes: usize) -> Result<LaunchDefinition, String> {
        Ok(LaunchDefinition::Missing)
    }
}

fn migrate_inbox(conn: &SqliteConn) -> Result<(), String> {
    let columns = conn.query("PRAGMA table_info(session_inbox)", &[])?;
    let names = columns
        .iter()
        .map(|row| row.get_string(1))
        .collect::<Vec<_>>();
    if names.iter().any(|name| name == "requeue") {
        return Ok(());
    }
    let expected = [
        "id",
        "session",
        "wrapper_session",
        "text",
        "source",
        "state",
        "created",
        "claimed_at",
        "settled_at",
        "outcome",
        "carrier",
    ];
    if names != expected
        || !conn
            .query(
                "SELECT 1 FROM sqlite_master WHERE tbl_name='session_inbox' AND type IN ('trigger','index')
                 AND sql IS NOT NULL AND name!='session_inbox_waiting'",
                &[],
            )?
            .is_empty()
    {
        return Err("the session inbox has an unrecognized schema".into());
    }
    conn.exec_batch(&crate::schema::optional()?.inbox)
}

mod admission;
pub mod automatic;
pub mod digest;
mod executor;
pub mod summary_policy;
pub use executor::MissionEffect;

pub mod limits {
    pub const FEATURE: &str = "local-mission-limit-preview-v1";
}

/// The removed definition store's answer. Only `Missing` is ever returned.
pub enum LaunchDefinition {
    Missing,
    Invalid,
    Present { hash: String, body: Vec<u8> },
}
