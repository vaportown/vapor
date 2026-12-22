// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The package registry is gone: there are no routes. The request types stay for
//! `vapor-plugin-host`, which the old terminal still ships with.
use crate::DaemonState;
use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Selector {
    pub id: String,
    pub version: String,
    pub sha256: String,
    #[serde(default)]
    pub approve_permissions: bool,
    #[serde(default)]
    pub approval_token: Option<String>,
}
#[derive(Serialize, Deserialize)]
pub struct Request {
    pub action: String,
    pub selector: Option<Selector>,
    pub host: String,
    pub database: Option<PathBuf>,
}
pub type Reply = Result<Value, (u16, String)>;

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
}

pub fn valid_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
