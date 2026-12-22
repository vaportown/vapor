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
#[cfg(feature = "paired-file-preview")]
pub use files::paired_preview;
mod attention;
mod forge_client;
mod forum_claims;
mod forum_quotes;
mod home;
pub mod http;
pub mod inbox;
pub mod landing;
mod mission_commands;
mod mission_shadow;
mod missions;
mod panel;
mod presence;
mod prompt_history;
mod routing_preview;
mod selection_effects;
mod session_approval;
mod session_views;
mod shared_pass;
pub mod shepherd;
mod signins;

#[cfg(test)]
#[must_use]
pub(crate) struct TempDir(std::path::PathBuf);

#[cfg(test)]
impl TempDir {
    pub(crate) fn new(prefix: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

#[cfg(test)]
impl std::ops::Deref for TempDir {
    type Target = std::path::Path;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[cfg(test)]
impl AsRef<std::path::Path> for TempDir {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

#[cfg(test)]
impl AsRef<std::ffi::OsStr> for TempDir {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.0.as_os_str()
    }
}

#[cfg(test)]
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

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
pub mod registry;
pub mod relay;
mod reports_v2;
pub mod rex_client;
mod rex_link;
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
mod writing_links;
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
