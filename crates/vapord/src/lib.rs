// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Pool coordinator library for `vapord`.

mod command;
pub use command::run_from_env;

// A test never asks the person's password store or browser. See the dev-dependencies.
#[cfg(test)]
const _: () = assert!(vapor_os::secrets::TEST_BUILD);

mod agy_login;
mod approvals;
mod at_limit;
mod auto_claim;
mod awake;
mod blocking;
mod child;
mod claude_login;
mod client_update;
mod connections;
mod embedded_scripts;
pub mod events_v2;
mod field;
mod forge_client;
mod guidance;
mod handoffs;
mod home;
pub mod http;
mod https;
pub mod inbox;
pub mod landing;
mod missions;
pub mod monitors;
mod presence;
mod prompt_history;
mod session_approval;
mod settings;
mod shared_pass;
pub mod shepherd;
mod shepherd_sweep;
mod signins;
mod summary_writer;
mod work;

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

mod local_auth;
mod logins;
#[cfg(test)]
mod long_run;
mod model_dispatch;
mod notifications_v2;
pub mod probe;
mod reports_v2;
mod resets;
pub mod rex_client;
mod rex_link;
mod slot_switch;
mod standstill;
pub mod state;
pub mod tasks;
mod telemetry;
mod tokens;
mod trail;
mod untracked;
pub mod update;

pub use rex_client::{CliRexClient, RexClient};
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
