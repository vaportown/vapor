// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The program that keeps missions going. What the screen and `vapor mission` ask for is in
//! `crate::home::missions`.

use crate::DaemonState;

mod desk;
mod git;
mod hands;
mod keep;
mod seen;
pub(crate) use keep::Memory;

impl DaemonState {
    /// Starts nothing until the loop in `keep` is complete.
    pub fn spawn_mission_supervisor(&self) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async {})
    }

    /// Whether this daemon records a registered type of event.
    pub(crate) fn records_event_type(&self, name: &str) -> bool {
        vapor_events::lookup(name).is_some_and(|(_, spec)| spec.emitted)
    }
}

// ---- What other files still call for the Missions before 0.8. They have no passes any more. ----

pub(crate) fn authorize(_: &DaemonState, _run: &str, _capability: &str) -> Result<(), ()> {
    Err(())
}

pub(crate) fn routes(_local: bool) -> axum::Router<DaemonState> {
    axum::Router::new()
}
