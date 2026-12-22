// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Missions, for the screen.

use super::{No, Reply};
use crate::state::DaemonState;
use vapor_proto::home::{Mission, MissionAct};

pub(crate) fn read(_state: &DaemonState) -> Vec<Mission> {
    Vec::new()
}

/// Starts a mission with `prompt` as its brief. The same `key` never starts two.
pub(crate) async fn start(
    _state: &DaemonState,
    _key: String,
    _prompt: String,
    _folder: Option<String>,
) -> Reply {
    Err(No::not_built())
}

pub(crate) async fn act(_state: &DaemonState, _id: String, _act: MissionAct) -> Reply {
    Err(No::not_built())
}
