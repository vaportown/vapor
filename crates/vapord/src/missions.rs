// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The program that keeps missions going. What the screen and `vapor mission` ask for is in
//! `crate::home::missions`.

use crate::DaemonState;

#[cfg(test)]
pub(crate) mod bench;
mod desk;
mod git;
mod hands;
mod keep;
mod seen;
pub(crate) use keep::{Memory, hold, turns};
#[allow(unused_imports)] // The lanes `missions` and `usage` call these next.
pub(crate) use keep::{act, any_active};

impl DaemonState {
    pub fn spawn_mission_supervisor(&self) -> tokio::task::JoinHandle<()> {
        crate::spawn_background(keep::keep(self.clone()))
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
