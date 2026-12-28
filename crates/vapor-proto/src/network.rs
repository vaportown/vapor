// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local network presence. A route alone cannot establish provider reachability.

use serde::{Deserialize, Serialize};

pub const ROUTE: &str = "/v2/presence/network";
pub const CODEX_ROUTE: &str = "/v2/presence/network/codex";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Online,
    Offline,
    #[default]
    Unknown,
}

impl State {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Offline => "offline",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reading {
    pub state: State,
    pub since_secs: u64,
    pub sampled_at_secs: u64,
    /// Last observed return from offline, in Unix seconds.
    pub last_online_secs: Option<u64>,
}
