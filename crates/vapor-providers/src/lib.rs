// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Provider adapters for Claude Code, Codex, and Antigravity (`agy`).

pub mod agy_login;
pub mod agy_running;
pub mod antigravity;
pub mod approval_hook;
pub mod at_limit;
pub mod browser;
pub mod claude;
pub mod claude_auth;
pub mod claude_login;
pub mod claude_payer;
pub mod claude_reset;
pub mod claude_running;
pub mod claude_settings;
pub mod claude_usage;
pub mod client_update;
pub mod codex;
pub mod codex_options;
pub mod codex_rpc;
pub mod codex_running;
pub mod completed_turn;
pub mod conversation;
pub mod digest;
pub mod folder_trust;
pub mod host_identity;
pub mod import;
pub mod interrupted;
pub mod judge;
pub mod links;
pub mod manager_turn;
pub mod mission_receipts;
pub mod mission_routing;
pub mod mode;
pub mod model_cache;
pub mod native_codex_display;
mod native_output;
pub mod onboarding;
pub mod opencode;
pub mod primer;
mod questions;
pub mod recent;
pub mod reset_eligibility;
pub mod rex_recovery;
pub mod session_options;
pub mod sharing;
/// The code of 0.8.1, for one test.
#[cfg(test)]
#[allow(dead_code, unused_imports, clippy::all)]
mod sharing_081;
pub mod stage;
pub mod trail;
pub mod used;

pub use antigravity::AntigravityAdapter;
pub use claude::ClaudeAdapter;
pub use codex::CodexAdapter;
pub use import::discover_local_accounts;

use vapor_core::ProviderAdapter;
use vapor_proto::ProviderKind;

/// Construct the default adapter for a given provider kind.
pub fn adapter_for(kind: ProviderKind) -> Box<dyn ProviderAdapter> {
    match kind {
        ProviderKind::Claude => Box::new(ClaudeAdapter::new()),
        ProviderKind::Codex => Box::new(CodexAdapter::new()),
        ProviderKind::Antigravity => Box::new(AntigravityAdapter::new()),
    }
}
