// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Triggers run no commands and start no sessions. These names stay until the
//! shared-file owner removes the calls to them.

use std::sync::Arc;

use tokio::sync::Notify;

use crate::state::DaemonState;

/// What a session says when an older build's trigger started it and it never attached.
pub(crate) const LAUNCH_EXPIRED: &str =
    "The session did not start: nothing attached to its record within two minutes.";
/// The start of the id of a session record that an older build's trigger wrote.
pub(crate) const SESSION_PREFIX: &str = "trigger-";

#[derive(Debug, Default)]
pub(crate) struct RunNotes {
    pub(crate) freed: Arc<Notify>,
}

impl RunNotes {
    pub(crate) fn running(&self) -> usize {
        0
    }
}

impl DaemonState {
    pub async fn stop_trigger_runs(&self) {}
}

/// A Rex client for other modules' tests. It opens nothing.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct FakeRex {}

#[cfg(test)]
impl FakeRex {
    pub(crate) fn launched(&self) -> Vec<String> {
        Vec::new()
    }
}

#[cfg(test)]
impl crate::rex_client::RexClient for FakeRex {
    fn list_sessions(&self) -> Result<Vec<vapor_core::RexSessionInfo>, String> {
        Ok(Vec::new())
    }

    fn create_session(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: vapor_proto::ProviderKind,
    ) -> Result<crate::rex_client::RexSpawnResult, String> {
        Err("not in a test".into())
    }

    fn create_window(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: vapor_proto::ProviderKind,
    ) -> Result<crate::rex_client::RexSpawnResult, String> {
        Err("not in a test".into())
    }

    fn split_block(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: vapor_core::SplitDirection,
        _: &str,
        _: &str,
        _: &str,
        _: vapor_proto::ProviderKind,
    ) -> Result<crate::rex_client::RexSpawnResult, String> {
        Err("not in a test".into())
    }

    fn focus_block(
        &self,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
    ) -> Result<vapor_proto::FocusTaskResponse, String> {
        Err("not in a test".into())
    }
}
