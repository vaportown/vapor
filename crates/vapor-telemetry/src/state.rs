// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What telemetry remembers between runs on this machine, in
//! `<state>/telemetry/state.json`: the last day each app counted as active, the user
//! id already linked with `$identify`, and vapor.town's last `/t/config` answer.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fsutil;

/// How long a `/t/config` answer is trusted.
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
    /// The install id `daily` and `identified` belong to; a new id starts them over.
    #[serde(default)]
    pub install_id: Option<String>,
    /// App name to the last UTC day it recorded `app_daily_active`.
    #[serde(default)]
    pub daily: BTreeMap<String, String>,
    /// The vapor.town user id `$identify` was sent for.
    #[serde(default)]
    pub identified: Option<String>,
    #[serde(default)]
    pub remote: Option<RemoteConfig>,
    /// The device credential vapor.town rejected (revoked, or the account deleted).
    /// While `cloud.json` still holds it, events stay anonymous. Kept across install
    /// ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected: Option<Rejected>,
}

/// A rejected device credential: the user id it named and a digest of its token (the
/// token itself is never stored).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rejected {
    pub user: String,
    pub token_sha256: String,
}

fn path(dir: &Path) -> PathBuf {
    dir.join("state.json")
}

impl LocalState {
    /// The state for `install_id`; another install id's day marks and identity are
    /// dropped, the remote answer kept.
    pub fn load(dir: &Path, install_id: &str) -> Self {
        let mut state: Self = std::fs::read(path(dir))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if state.install_id.as_deref() != Some(install_id) {
            state.daily.clear();
            state.identified = None;
            state.install_id = Some(install_id.to_owned());
        }
        state
    }

    /// The remote answer alone, whatever install it was stored under.
    pub fn load_remote(dir: &Path) -> Option<RemoteConfig> {
        std::fs::read(path(dir))
            .ok()
            .and_then(|b| serde_json::from_slice::<Self>(&b).ok())
            .and_then(|s| s.remote)
    }

    /// The rejected credential alone, whatever install it was stored under.
    pub fn load_rejected(dir: &Path) -> Option<Rejected> {
        std::fs::read(path(dir))
            .ok()
            .and_then(|b| serde_json::from_slice::<Self>(&b).ok())
            .and_then(|s| s.rejected)
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        fsutil::write_private_atomic(&path(dir), &bytes)
    }
}

/// Whether the remote answer says telemetry may run. No answer, or one older than a
/// day, changes nothing.
pub fn remote_enabled(remote: Option<&RemoteConfig>, now: u64) -> bool {
    match remote {
        Some(r) if now.saturating_sub(r.checked_at) < REMOTE_CONFIG_TTL_SECS => r.enabled,
        _ => true,
    }
}

/// Parses a `/t/config` body: `{ "enabled": bool, "sampleRate": number }`.
pub fn parse_remote(body: &[u8], now: u64) -> Option<RemoteConfig> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let enabled = value.get("enabled")?.as_bool()?;
    let sample_rate = value
        .get("sampleRate")
        .and_then(serde_json::Value::as_f64)
        .filter(|r| (0.0..=1.0).contains(r))
        .unwrap_or(1.0);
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
    fn remote_answers_expire_after_a_day_and_failures_change_nothing() {
        let off = parse_remote(
            br#"{"enabled":false,"sampleRate":1.0,"minVersion":{}}"#,
            100,
        )
        .unwrap();
        assert!(!remote_enabled(Some(&off), 100 + 60));
        assert!(remote_enabled(Some(&off), 100 + REMOTE_CONFIG_TTL_SECS));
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
        let mut s = LocalState::load(&dir, "a");
        s.daily.insert("vapord".into(), "2026-12-09".into());
        s.identified = Some("u1".into());
        s.save(&dir).unwrap();
        assert_eq!(LocalState::load(&dir, "a").daily.len(), 1);
        let other = LocalState::load(&dir, "b");
        assert!(other.daily.is_empty() && other.identified.is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
