// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Shared session views are gone.
use crate::{events_v2::HostRule, state::DaemonState};
use axum::Router;

pub(crate) const WHILE_SHARED_FEATURE: &str = "sessions-paired-while-shared-v1";

pub(crate) fn management(_state: DaemonState) -> Router<DaemonState> {
    Router::new()
}

pub(crate) fn readers(_rule: HostRule) -> Router<DaemonState> {
    Router::new()
}
