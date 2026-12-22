// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What is left of the mission actor's shadow: stubs for callers, and the switch and
//! the identifier that tests of the summary chain use.

use super::VaporStore;
use super::sqlite_ffi::SqliteConn;
use ring::rand::{SecureRandom, SystemRandom};
use serde::Serialize;
use vapor_proto::TaskRecord;

#[derive(Default, Debug, PartialEq, Eq, Serialize)]
pub struct ImplicitMissionPlan {
    pub sessions: u64,
    pub with_stay: u64,
    pub v1_passes: u64,
    pub to_create: u64,
    pub anomalies: Vec<String>,
}

impl VaporStore {
    /// Enables just the host-local shadow on this store handle. New stores start off.
    pub fn enable_mission_shadow(&self, host: &str) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .conn
            .with_tx(|conn| conn.exec_batch(&crate::schema::optional()?.shadow))?;
        inner.mission_shadow_host = Some(host.to_owned());
        Ok(())
    }
}

/// A ULID carries the launch time in its first 48 bits and 80 fresh random bits.
pub(super) fn mint_id(now_secs: u64) -> Result<String, String> {
    let mut bytes = [0; 16];
    bytes[..6].copy_from_slice(
        &now_secs
            .saturating_mul(1000)
            .min((1 << 48) - 1)
            .to_be_bytes()[2..],
    );
    SystemRandom::new()
        .fill(&mut bytes[6..])
        .map_err(|_| "the system random source failed")?;
    let value = u128::from_be_bytes(bytes);
    let digits = b"0123456789abcdefghjkmnpqrstvwxyz";
    let mut id = String::from("m_");
    for place in (0..26).rev() {
        id.push(char::from(digits[((value >> (place * 5)) & 31) as usize]));
    }
    Ok(id)
}

pub(super) fn first_flush(_: &SqliteConn, _: &str, _: &TaskRecord) -> Result<(), String> {
    Ok(())
}

pub(super) fn remove_record(_: &SqliteConn, _: &str) -> Result<(), String> {
    Ok(())
}

pub fn migration_plan(_: &std::path::Path, _: &str) -> Result<ImplicitMissionPlan, String> {
    Ok(ImplicitMissionPlan::default())
}

pub fn configured(_: &std::path::Path) -> bool {
    false
}

impl VaporStore {
    pub fn mission_shadow_enabled(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mission_shadow_host
            .is_some()
    }
}

#[cfg(test)]
#[path = "mission_shadow_tests.rs"]
pub(crate) mod tests;
