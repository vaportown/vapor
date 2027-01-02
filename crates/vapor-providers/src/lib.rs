// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Provider adapters for subscription clients.

pub mod agy_login;
pub mod agy_profile;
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
pub mod connection_launch;
pub mod connections;
pub mod conversation;
pub mod defaults;
pub mod digest;
pub mod folder_trust;
pub mod grok;
pub mod host_identity;
pub mod import;
mod installation;
pub use installation::{
    Installation, SessionProgram, inherited_profile, installation, installed_program, program,
    service_path,
};
pub mod interrupted;
pub mod judge;
pub mod links;
mod login_url;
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
pub mod stage;
pub mod trail;
pub mod used;

pub use antigravity::AntigravityAdapter;
pub use claude::ClaudeAdapter;
pub use codex::CodexAdapter;
pub use grok::GrokAdapter;
pub use import::discover_local_accounts;
pub use questions::available as question_is_public;

use vapor_core::ProviderAdapter;
use vapor_proto::ProviderKind;

/// Time for one native check during sign-in or initial launch. Background
/// probes and in-session switches have their own deadlines.
pub const LOGIN_STATUS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// A message can be a string or a list of text and tool blocks. Each client
/// names its public blocks. Preserve indentation in the reader so that a
/// question inside an example stays part of the example. [queue.unsure]
fn message_text(
    content: &serde_json::Value,
    accepts: impl Fn(&str) -> bool,
    words: impl Fn(&str) -> Option<&str>,
) -> Option<String> {
    if let Some(text) = content.as_str() {
        return words(text).map(str::to_owned);
    }
    let parts: Vec<_> = content
        .as_array()?
        .iter()
        .filter(|block| block["type"].as_str().is_some_and(&accepts))
        .filter_map(|block| words(block["text"].as_str()?))
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// Construct the default adapter for a given provider kind.
pub fn adapter_for(kind: ProviderKind) -> Box<dyn ProviderAdapter> {
    match kind {
        ProviderKind::Claude => Box::new(ClaudeAdapter::new()),
        ProviderKind::Codex => Box::new(CodexAdapter::new()),
        ProviderKind::Antigravity => Box::new(AntigravityAdapter::new()),
        ProviderKind::Grok => Box::new(GrokAdapter),
    }
}
