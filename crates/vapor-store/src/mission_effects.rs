// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local mission execution journal. A request that might already have reached
//! its wrapper can be observed or explicitly resolved, never blindly repeated.

use super::VaporStore;
use super::sqlite_ffi::SqliteConn;

impl super::StoreInner {
    fn effects_host(&self) -> Option<&str> {
        self.mission_shadow_host
            .as_deref()
            .filter(|_| self.mission_effects_enabled)
    }
}

const SCHEMA: &str = include_str!("mission_effects.sql");

impl VaporStore {
    /// Whether this process requested the on level, independent of saved tables.
    pub fn mission_effects_enabled(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mission_effects_enabled
    }

    /// Prepare the execution schema only on the explicitly enabled installation.
    pub fn enable_mission_effects(&self) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if inner.mission_shadow_host.is_none() {
            return Err("mission execution requires local mission membership".into());
        }
        inner.conn.with_tx(|conn| {
            migrate_inbox(conn)?;
            for column in ["goals", "result"] {
                let found = conn.query_cached(
                    "SELECT 1 FROM pragma_table_info('mission_actors') WHERE name=?1",
                    &[column.into()],
                )?;
                if found.is_empty() {
                    conn.exec_batch(&format!(
                        "ALTER TABLE mission_actors ADD COLUMN {column} TEXT"
                    ))?;
                }
            }
            conn.exec_batch(include_str!("digest_calls.sql"))?;
            conn.exec_batch(SCHEMA)
        })?;
        inner.mission_effects_enabled = true;
        Ok(())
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
    conn.exec_batch(include_str!("mission_effect_inbox.sql"))
}

mod admission;
pub(crate) mod adopt;
pub mod automatic;
pub mod browser;
pub mod digest;
mod executor;
pub mod limits;
pub(crate) mod local;
mod retention;
pub(crate) mod step;
pub mod summary_policy;
mod timers;
pub use admission::{AdmissionAnswer, CommandWriter};
pub use executor::{LaunchPolicy, LaunchRefusal, MissionEffect};

#[cfg(test)]
mod browser_tests;
#[cfg(test)]
mod tests;

/// The head and its version are read together. Only a genuinely absent head
/// takes the built-in settings. A broken link or changed body refuses launch.
pub enum LaunchDefinition {
    Missing,
    Invalid,
    Present { hash: String, body: Vec<u8> },
}

impl VaporStore {
    pub fn mission_launch_definition(&self, max_bytes: usize) -> Result<LaunchDefinition, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        launch_definition(&inner.conn, max_bytes)
    }
}

fn launch_definition(conn: &SqliteConn, max_bytes: usize) -> Result<LaunchDefinition, String> {
    let rows = conn.query_cached(
            "SELECT h.hash,v.hash,length(d.body),
             CASE WHEN length(d.body)<=?2 THEN d.body END
             FROM definition_heads h LEFT JOIN definition_versions v ON v.owner=h.owner AND v.revision=h.revision
             LEFT JOIN definitions d ON d.hash=h.hash WHERE h.owner=?1",
            &[
                crate::definitions::GLOBAL_OWNER.into(),
                (max_bytes as u64).into(),
            ],
        )?;
    let Some(row) = rows.first() else {
        return Ok(LaunchDefinition::Missing);
    };
    let hash = row.get_string(0);
    if row.get_opt_string(1).as_deref() != Some(&hash)
        || row.get_u64(2) == 0
        || row.get_u64(2) > max_bytes as u64
    {
        return Ok(LaunchDefinition::Invalid);
    }
    let body = row.get_blob(3);
    if crate::definitions::definition_hash(&body) != hash {
        return Ok(LaunchDefinition::Invalid);
    }
    Ok(LaunchDefinition::Present { hash, body })
}
