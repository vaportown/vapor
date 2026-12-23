// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What Vapor does by itself: where each setting lives, and the one place that changes them.

use crate::home::{No, Reply};
use crate::state::DaemonState;
use std::collections::BTreeMap;
use vapor_proto::home::Refusal;
use vapor_proto::settings::{Setting, Settings};

/// For the screen. It asks nothing until this is more than the default.
pub(crate) fn read(_state: &DaemonState) -> Settings {
    Settings::default()
}

/// Turns these on or off. `confirm` keeps the first run from asking again.
pub(crate) async fn set(
    _state: &DaemonState,
    _to: BTreeMap<Setting, bool>,
    _confirm: bool,
) -> Reply {
    let say = "Vapor couldn't save that. Try again.";
    Err(No::new(Refusal::Failed, say))
}
