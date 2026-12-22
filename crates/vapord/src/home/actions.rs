// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Starts sessions and brings their panes forward.

use super::{No, Reply};
use crate::state::DaemonState;
use serde::{Deserialize, Serialize};
use vapor_proto::TaskRecord;
use vapor_proto::home::{Choice, Effort, Family, Role};

/// A session to start in the background.
#[derive(Debug, Clone)]
pub(crate) struct NewSession {
    /// The same key never starts two sessions.
    pub(crate) key: String,
    pub(crate) prompt: String,
    /// Absent: the prompt gives the title.
    pub(crate) title: Option<String>,
    pub(crate) family: Family,
    pub(crate) effort: Option<Effort>,
    /// An absolute path.
    pub(crate) folder: String,
    /// The mission it works for. It opens in the Missions group.
    pub(crate) mission: Option<(String, Role)>,
}

/// The model a session was started with. A session that a person started in a terminal has none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Started {
    pub(crate) family: Family,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) effort: Option<Effort>,
}

impl Started {
    const FACET: &str = "vapor.choice";

    pub(crate) fn of(task: &TaskRecord) -> Option<Self> {
        serde_json::from_value(task.facets.get(Self::FACET)?.clone()).ok()
    }
}

/// Whether the client of a start ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Settled {
    Started(String),
    /// It never ran, and it never will.
    Never,
}

/// Why a session's pane went away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Ended {
    Closed,
    /// The person closed the whole Rex session it was in.
    GroupClosed,
    /// The client ended by itself. The record's state says whether it failed.
    Exited,
    /// The Rex server went away.
    Lost,
}

/// Absent while the session's pane is open.
pub(crate) fn ended(task: &TaskRecord) -> Option<Ended> {
    serde_json::from_value(task.facets.get("vapor.ended")?.clone()).ok()
}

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

/// Returns the session's ID once its record is written and Rex has the request. An error means
/// that nothing started and nothing will.
pub(crate) async fn begin(_state: &DaemonState, _new: NewSession) -> Result<String, No> {
    Err(No::not_built())
}

/// Finds out whether the start with this key ran, and stops one that hasn't.
pub(crate) async fn settle(_state: &DaemonState, _key: &str) -> Settled {
    Settled::Never
}

/// Opens a new pane that continues a session's conversation, and sends `prompt` first. It
/// changes nothing when the session's pane is open.
pub(crate) async fn reopen(
    _state: &DaemonState,
    _session: &str,
    _key: &str,
    _prompt: Option<String>,
) -> Result<String, No> {
    Err(No::not_built())
}

/// Closes a session's pane, also while it works.
pub(crate) async fn close(_state: &DaemonState, _session: &str) -> Result<(), No> {
    Err(No::not_built())
}
