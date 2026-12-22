// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Account sync is gone. `--sync` still starts, and does nothing.
use crate::{DaemonState, relay::RelayConfig};
use axum::Router;

/// What a `--relay` launch records about itself.
#[derive(Default)]
pub(crate) struct Activity {
    pub relay_enabled: bool,
    pub relay_content: bool,
}

pub(crate) fn management(_state: DaemonState) -> Router<DaemonState> {
    Router::new()
}

pub async fn run(
    _config: RelayConfig,
    _state: DaemonState,
    _shutdown: tokio::sync::watch::Receiver<bool>,
) {
}
