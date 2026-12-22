// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One open connection to Rex. It always holds the current layout, and it brings a pane
//! forward without starting a program.

use crate::home::No;
use crate::state::DaemonState;
use std::sync::Arc;
use vapor_proto::home::{Group, Refusal, Rex};

/// A pane that Rex reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pane {
    pub(crate) block: String,
    /// The Rex session it belongs to, which is a [`Group::id`].
    pub(crate) group: String,
    /// Absent when it runs outside every tab.
    pub(crate) tab: Option<String>,
    /// Sorts the panes of a group: by tab, then top to bottom and left to right.
    pub(crate) order: u32,
    /// The label that a person gave the pane or its tab. Absent when Vapor or Rex wrote it.
    pub(crate) named: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Layout {
    /// In the order of Rex's sidebar.
    pub(crate) groups: Vec<Group>,
    pub(crate) panes: Vec<Pane>,
}

/// What to run in a new pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NewPane {
    pub(crate) group: OurGroup,
    pub(crate) title: String,
    pub(crate) folder: String,
    pub(crate) command: Vec<String>,
}

/// Vapor makes at most two groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OurGroup {
    Sessions,
    Missions,
}

pub(crate) fn status(_state: &DaemonState) -> Rex {
    Rex::NotRunning
}

/// The layout that Rex reported last, or none before the first report.
pub(crate) fn layout(_state: &DaemonState) -> Option<Arc<Layout>> {
    None
}

/// Brings a pane forward. `from` is the block that shows Vapor's screen.
pub(crate) async fn focus(
    _state: &DaemonState,
    _block: &str,
    _from: Option<&str>,
) -> Result<(), No> {
    Err(No::new(Refusal::Rex, "Vapor isn't connected to Rex."))
}

/// Opens a pane in the background and returns its block.
pub(crate) async fn open(_state: &DaemonState, _pane: NewPane) -> Result<String, No> {
    Err(No::new(Refusal::Rex, "Vapor isn't connected to Rex."))
}
