// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Disclosing a selection to a session is gone.
use crate::state::DaemonState;
use axum::Router;

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
}
