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
pub(crate) use git::repository;
pub(crate) use keep::{Memory, act, any_active, hold, turns, wish};

impl DaemonState {
    pub fn spawn_mission_supervisor(&self) -> tokio::task::JoinHandle<()> {
        crate::spawn_background(crate::home::used::keep(self.clone()));
        crate::spawn_background(keep::keep(self.clone()))
    }
}
