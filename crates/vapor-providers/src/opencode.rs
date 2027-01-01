// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! OpenCode 2.6.4: which provider serves a request, what it may cost, and what it used.

pub mod allowance;
#[cfg(test)]
mod catalog;
pub mod local;
pub mod request;
pub mod routing;
pub mod search;
pub mod usage;
pub mod wallet;

/// Managed sessions use OpenCode's native prefix and 26 ASCII characters.
pub fn session_id(id: &str) -> bool {
    id.strip_prefix("ses_")
        .is_some_and(|s| s.len() == 26 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}
