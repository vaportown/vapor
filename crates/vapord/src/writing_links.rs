// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Vapor saves no links from what a person writes. These names remain until
//! their callers go.
use crate::state::DaemonState;

pub(crate) fn attributed(
    _state: &DaemonState,
    _host: Option<&vapor_proto::HostId>,
    _query: Option<&str>,
    _headers: &axum::http::HeaderMap,
) -> bool {
    false
}

#[allow(dead_code)]
pub(crate) struct Pending;

impl Pending {
    pub(crate) async fn confirm(self, _state: &DaemonState, _task: &vapor_proto::TaskRecord) {}
}

pub(crate) async fn prompt(_state: &DaemonState, _text: &str, _person: bool) -> Option<Pending> {
    None
}

#[derive(Default)]
pub(crate) struct Choices;
