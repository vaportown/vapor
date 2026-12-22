// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The panels and the library they showed are gone. Their stored tabs, notes, and
//! links stay in the database.
use crate::state::DaemonState;
use axum::Router;

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
}
