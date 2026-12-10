// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the background check last learned, kept in `~/.local/state/vapor/update.json` so
//! the command line can mention an update without asking the network.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateState {
    /// When the last check finished, in seconds since the Unix epoch.
    #[serde(default)]
    pub last_check_secs: u64,
    /// A newer release this install may take and has not installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available: Option<String>,
    /// A release the background check installed. Programs started from now on run it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed: Option<String>,
    /// The day (days since the Unix epoch, UTC) the command line last mentioned an update.
    #[serde(default)]
    pub last_notice_day: u64,
    /// 32 random bytes, hex, that place this install in a rollout bucket. Never sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollout_seed: Option<String>,
    /// The last check's outcome, for `vapor update --check`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_result: Option<String>,
    /// The release the daemon last logged as available but not installed, so it says so
    /// once per release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noted: Option<String>,
}

impl UpdateState {
    pub fn path(state_dir: &Path) -> PathBuf {
        state_dir.join("update.json")
    }

    pub fn load(state_dir: &Path) -> Self {
        std::fs::read(Self::path(state_dir))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, state_dir: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        crate::write_atomic(&Self::path(state_dir), &bytes)
    }
}
