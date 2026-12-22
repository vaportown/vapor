// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What needs the person, and their answers.

use super::{No, Reply};
use crate::state::DaemonState;
use vapor_proto::home::{Given, Need};

/// In the order to answer them.
pub(crate) fn read(_state: &DaemonState) -> Vec<Need> {
    Vec::new()
}

/// Refuses when `seen` no longer names what is waiting.
pub(crate) async fn answer(
    _state: &DaemonState,
    _need: String,
    _seen: String,
    _given: Given,
) -> Reply {
    Err(No::not_built())
}

pub(crate) async fn later(_state: &DaemonState, _need: String) -> Reply {
    Err(No::not_built())
}
