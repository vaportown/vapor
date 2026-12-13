// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Pool coordinator library for `vapord`.

mod command;
pub use command::run_from_env;

mod agy_login;
mod approvals;
mod auto_claim;
mod blocking;
mod claude_login;
mod connections;
pub mod events_v2;
mod field_memory;
mod files;
mod forge_client;
mod forum_claims;
mod forum_quotes;
pub mod http;
pub mod inbox;
pub mod landing;
mod mission_commands;
mod mission_shadow;
mod missions;
mod prompt_history;
mod routing_preview;
mod selection_effects;
mod session_approval;
mod session_views;
mod shared_pass;
pub mod shepherd;

#[cfg(test)]
mod forum_search_fixture;
mod local_auth;
#[cfg(test)]
mod long_run;
mod model_dispatch;
mod notifications_v2;
pub mod plugin_host;
pub mod plugins;
pub mod probe;
mod qualification;
pub mod registry;
pub mod relay;
mod reports_v2;
pub mod rex_client;
pub mod scoped_settings;
mod slot_switch;
pub mod state;
pub mod sync;
pub mod tasks;
mod telemetry;
mod tokens;
mod trail;
mod trigger_runs;
mod triggers_v2;
mod untracked;
pub mod update;
mod workspace_http;
#[cfg(target_os = "macos")]
pub use workspace_http::index_local_embeddings;

pub use rex_client::{CliRexClient, RexClient, RexSpawnResult};
pub use state::DaemonState;
pub use tasks::TaskStore;

/// Runs a daemon background job, sharing Tokio's allocation and scheduler code
/// across jobs with the same result type. The returned handle retains normal
/// cancellation, panic propagation, and shutdown behavior.
pub fn spawn_background<T: Send + 'static>(
    future: impl Future<Output = T> + Send + 'static,
) -> tokio::task::JoinHandle<T> {
    let task: std::pin::Pin<Box<dyn Future<Output = T> + Send>> = Box::pin(future);
    tokio::spawn(task)
}
