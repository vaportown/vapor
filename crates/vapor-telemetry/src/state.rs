// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What telemetry remembers between runs on this machine, in
//! `<state>/telemetry/state.json`: the last day each app counted as active, and
//! vapor.town's last `/t/config` answer.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fsutil;

/// The interval between successful policy checks.
pub const REMOTE_CONFIG_TTL_SECS: u64 = 24 * 60 * 60;

/// vapor.town's `/t/config` answer (C3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RemoteConfig {
    pub checked_at: u64,
    pub enabled: bool,
    pub sample_rate: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LocalState {
    /// The install id `daily` belongs to; a new id starts it over.
    #[serde(default)]
    pub install_id: Option<String>,
    /// App name to the last UTC day it recorded `app_daily_active`.
    #[serde(default)]
    pub daily: BTreeMap<String, String>,
    #[serde(default)]
    pub remote: Option<RemoteConfig>,
}

fn path(dir: &Path) -> PathBuf {
    dir.join("state.json")
}

impl LocalState {
    /// The state for `install_id`; another install id's day marks are dropped, the
    /// remote answer kept.
    pub fn load(dir: &Path, install_id: &str) -> Self {
        let mut state: Self = std::fs::read(path(dir))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if state.install_id.as_deref() != Some(install_id) {
            state.daily.clear();
            state.install_id = Some(install_id.to_owned());
        }
        state
    }

    /// The remote answer alone, whatever install it was stored under.
    pub fn load_remote(dir: &Path) -> Option<RemoteConfig> {
        match std::fs::read(path(dir)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Ok(bytes) => {
                if let Ok(state) = serde_json::from_slice::<Self>(&bytes) {
                    return state.remote;
                }
            }
            Err(_) => (),
        }
        // A corrupt or inaccessible cache may contain a stop. Pause until
        // an identifier-free refresh succeeds, including after a restart.
        Some(RemoteConfig {
            checked_at: 0,
            enabled: false,
            sample_rate: 0.0,
        })
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        fsutil::write_private_atomic(&path(dir), &bytes)
    }
}

/// Expiry schedules a new poll. A failed poll cannot turn telemetry back on.
pub fn remote_enabled(remote: Option<&RemoteConfig>, _now: u64) -> bool {
    remote.is_none_or(|r| r.enabled)
}

/// Parses a `/t/config` body: `{ "enabled": bool, "sampleRate": number }`.
pub fn parse_remote(body: &[u8], now: u64) -> Option<RemoteConfig> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let enabled = value.get("enabled")?.as_bool()?;
    let sample_rate = match value.get("sampleRate") {
        Some(v) if enabled => v.as_f64().filter(|r| (0.0..=1.0).contains(r))?,
        _ => 1.0,
    };
    Some(RemoteConfig {
        checked_at: now,
        enabled,
        sample_rate,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_day_without_a_reply_cannot_revoke_a_remote_stop() {
        let off = parse_remote(
            br#"{"enabled":false,"sampleRate":1.0,"minVersion":{}}"#,
            100,
        )
        .unwrap();
        assert!(!remote_enabled(Some(&off), 100 + 60));
        assert!(!remote_enabled(Some(&off), 100 + REMOTE_CONFIG_TTL_SECS));
        assert!(remote_enabled(None, 0));
        assert!(parse_remote(b"<html>", 0).is_none());
        let sampled = parse_remote(br#"{"enabled":true,"sampleRate":0.25}"#, 0).unwrap();
        assert_eq!(sampled.sample_rate, 0.25);
    }

    #[test]
    fn a_new_install_id_starts_the_day_marks_over() {
        let dir = std::env::temp_dir().join(format!(
            "vapor-telemetry-state-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        // Version 0.7.84 also kept who was signed in to vapor.town.
        let old = br#"{"install_id":"a","daily":{"vapord":"2026-12-09"},"identified":"u1",
            "remote":null,"rejected":{"user":"u0","token_sha256":"00"}}"#;
        fsutil::write_private_atomic(&path(&dir), old).unwrap();
        assert_eq!(LocalState::load(&dir, "a").daily.len(), 1);
        assert!(LocalState::load(&dir, "b").daily.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
