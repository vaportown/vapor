// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The board's rows, the defaults, and the choices made before.

use super::{No, Reply};
use crate::state::DaemonState;
use vapor_proto::home::{Choice, Choices, Home, ModelRow};

pub(crate) fn read(_state: &DaemonState) -> Vec<ModelRow> {
    Vec::new()
}

pub(crate) fn choices(_state: &DaemonState) -> Choices {
    Home::empty().choices
}

pub(crate) async fn set_default(_state: &DaemonState, _choice: Choice) -> Reply {
    Err(No::not_built())
}
