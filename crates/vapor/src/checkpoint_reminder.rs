// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Nothing here does anything. `swap.rs`, `command.rs`, and `client/session_approval.rs` still
//! name it for passes of Missions from before 0.8, and it goes with those calls.
#![allow(dead_code)]

use crate::{autopilot::Observed, session_approval::Policy};
use std::time::Instant;
use tokio::sync::oneshot;

pub(crate) const MESSAGE: &str = "Record the required Mission checkpoint for this pass.";

pub(crate) enum Verdict {
    Ready(String),
    Admitted,
    NotReady,
    Stop,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    None,
    Paste,
    Enter,
}

pub(crate) struct Frame {
    pub seen: Observed,
    pub policy: Policy,
    pub input: u64,
    pub blocked: bool,
    pub epoch: u64,
    pub exact_draft: bool,
}

pub(crate) struct Reminder;

impl Reminder {
    pub(crate) fn new(
        _: impl Fn(u64, Option<String>) -> oneshot::Receiver<Verdict> + Send + 'static,
    ) -> Self {
        Self
    }

    pub(crate) fn retire(&mut self) {}

    pub(crate) fn holds_composer(&self) -> bool {
        false
    }

    pub(crate) fn request_current(&self, _: Instant, _: u64) -> bool {
        false
    }

    pub(crate) fn tick(&mut self, _: Frame) -> Action {
        Action::None
    }
}
