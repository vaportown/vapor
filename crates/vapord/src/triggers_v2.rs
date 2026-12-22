// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The trigger engine is gone. These names stay until the shared-file owner removes
//! the calls to them.

use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use vapor_events::Timestamp;

use crate::state::DaemonState;

#[derive(Debug, Default)]
pub(crate) struct TriggerNotes {
    pub(crate) runs: crate::trigger_runs::RunNotes,
}

/// The time on session reports and approvals.
pub(crate) fn now() -> Timestamp {
    Timestamp::from_millis(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64,
    )
}

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
}

#[cfg(test)]
pub(crate) fn command(
    _state: &DaemonState,
    _db: &vapor_store::VaporStore,
    _writer: &crate::tokens::Writer,
    _body: &axum::body::Bytes,
) -> Result<(), ()> {
    Ok(())
}

impl DaemonState {
    pub async fn run_triggers(&self) -> Result<usize, String> {
        Ok(0)
    }

    pub fn spawn_trigger_evaluator(&self) -> tokio::task::JoinHandle<()> {
        crate::spawn_background(async {})
    }
}
