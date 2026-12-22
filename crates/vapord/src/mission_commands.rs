// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The removed mission actor had routes here.

use crate::state::DaemonState;
use axum::Router;

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
}
