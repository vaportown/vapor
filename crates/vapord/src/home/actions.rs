// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Starts sessions and brings their panes forward.

use super::{No, Reply};
use crate::state::DaemonState;
use vapor_proto::home::{Choice, Family};

/// Starts a session in the background. The same `key` never starts two.
pub(crate) async fn start(
    _state: &DaemonState,
    _key: String,
    _prompt: String,
    _family: Family,
    _choice: Choice,
) -> Reply {
    Err(No::not_built())
}

/// Brings a session's pane forward, or reopens a closed session. `from` is the Rex block that
/// shows Vapor's screen.
pub(crate) async fn open(_state: &DaemonState, _session: String, _from: Option<String>) -> Reply {
    Err(No::not_built())
}
