// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Vapor stores no files. What a person saved stays on disk and in the database,
//! untouched, so nothing here reads or removes it. These names remain until their
//! callers go.
use crate::{
    DaemonState,
    events_v2::{Guard, HostRule},
};
use axum::Router;
use std::{io, sync::Arc};

pub(crate) const PREVIEW_FEATURE: &str = "files-preview-person-v1";

pub(crate) fn routes(_guard: Arc<Guard>, _rule: HostRule) -> Router<DaemonState> {
    Router::new()
}

/// Never removes trashed files. A person still has to export them.
pub(crate) fn maintenance(_state: &DaemonState) -> io::Result<()> {
    Ok(())
}

pub(crate) mod capture {
    use crate::DaemonState;
    use axum::{Json, http::StatusCode};
    use serde::{Deserialize, de::IgnoredAny};
    use serde_json::Value;

    pub(crate) const FEATURE: &str = "dispatch-capture-v1";

    /// A file that a paired device sends with a new session. It is still parsed,
    /// so that the session opens instead of the whole request being refused.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    pub(crate) struct Capture {
        kind: IgnoredAny,
        data: IgnoredAny,
    }

    impl Capture {
        pub(crate) fn leave_out(self) {
            eprintln!(
                "vapord: Vapor does not store files, so the session starts without the attached file."
            );
        }
    }

    pub(crate) async fn grant_to_session(
        _state: DaemonState,
        _id: vapor_files::FileId,
        _session_record: String,
    ) -> Result<(), (StatusCode, Json<Value>)> {
        Ok(())
    }
}
