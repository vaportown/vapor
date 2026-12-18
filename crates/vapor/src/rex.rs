// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Rex terminal integration helpers: environment detection, binary discovery,
//! URL opening via `rex open`, and `vapor rex status` formatting.

use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;

pub(crate) mod recovery;

/// The desktop sends only the exact local registrations in reading order.
pub(crate) async fn arrange() -> Result<i32, String> {
    use crate::client::{DEFAULT_DAEMON_URL, VaporClient};
    use std::io::Read;
    use vapor_proto::rex_grid::{Grid, MAX_BYTES, PATH};
    let home = crate::client::local_history_home("Rex pane order")?;
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Could not read the session order.")?;
    if bytes.len() > MAX_BYTES
        || !serde_json::from_slice::<Grid>(&bytes).is_ok_and(|grid| grid.valid())
    {
        return Err("The session order is invalid.".into());
    }
    VaporClient::new(DEFAULT_DAEMON_URL, None)?
        .actor_response(
            "POST",
            PATH,
            Some(&bytes),
            None,
            None,
            Box::new(|| crate::trigger_cli::write_token(true, None, None, Some(&home))),
        )
        .await
        .map_err(|_| "Could not apply the order. Refresh Sessions on this Mac and try again.")?;
    Ok(0)
}

/// Default macOS Rex.app helper binary path.
pub const MACOS_REX_APP_BINARY: &str =
    "/Applications/Rex.app/Contents/Helpers/Rex Server.rex/Contents/MacOS/rex";

/// Snapshot of Rex environment variables detected in the current terminal session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RexEnv {
    pub session: Option<String>,
    pub server: Option<String>,
    pub block: Option<String>,
}

impl RexEnv {
    /// Reads `REX_SESSION`, `REX_SERVER`, and `REX_BLOCK` from the current process environment.
    pub fn detect() -> Self {
        Self::from_lookup(|key| env::var(key).ok())
    }

    /// Reads Rex environment variables using a custom lookup function (testable without mutating env).
    pub fn from_lookup<F>(mut lookup: F) -> Self
    where
        F: FnMut(&str) -> Option<String>,
    {
        let clean =
            |val: Option<String>| val.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        Self {
            session: clean(lookup("REX_SESSION")),
            server: clean(lookup("REX_SERVER")),
            block: clean(lookup("REX_BLOCK")),
        }
    }

    /// Returns `true` if any of `REX_SESSION`, `REX_SERVER`, or `REX_BLOCK` is set.
    pub fn is_inside_rex(&self) -> bool {
        self.session.is_some() || self.server.is_some() || self.block.is_some()
    }
}

/// Returns `true` if the current process is running inside a Rex terminal session.
pub fn is_inside_rex() -> bool {
    RexEnv::detect().is_inside_rex()
}

/// Searches `PATH` and the standard macOS Rex.app bundle location for the `rex` binary.
pub fn find_rex_binary() -> Option<PathBuf> {
    let path_var = env::var_os("PATH");
    find_rex_binary_in(path_var.as_deref(), Path::new(MACOS_REX_APP_BINARY))
}

/// Searches `path_env` and `fallback_app_binary` for an executable `rex` binary.
pub fn find_rex_binary_in(
    path_env: Option<&std::ffi::OsStr>,
    fallback_app_binary: &Path,
) -> Option<PathBuf> {
    if let Some(paths) = path_env {
        for dir in env::split_paths(paths) {
            let candidate = dir.join("rex");
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }

    if is_executable_file(fallback_app_binary) {
        return Some(fallback_app_binary.to_path_buf());
    }

    None
}

fn open_command(url: &str) -> Result<Command, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("cannot open empty URL".to_string());
    }
    if !is_inside_rex() {
        return Err("not running inside a Rex session".to_string());
    }
    let binary =
        find_rex_binary().ok_or_else(|| "rex binary not found in PATH or Rex.app".to_string())?;

    let mut command = Command::new(binary);
    command.args(["open", trimmed]);
    Ok(command)
}

fn check_open(command: &Command, status: std::io::Result<ExitStatus>) -> Result<(), String> {
    let binary = Path::new(command.get_program());
    let status = status.map_err(|e| format!("failed to invoke `{}`: {e}", binary.display()))?;

    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "`{} open` exited with status {status}",
            binary.display()
        ))
    }
}

/// Opens `url` using `rex open <url>` when running inside Rex.
pub fn open_url_via_rex(url: &str) -> Result<(), String> {
    let mut command = open_command(url)?;
    let status = command.status();
    check_open(&command, status)
}

/// Only the terminal UI may read keys or paint the screen. Dropping the
/// request on exit or loss of access also stops its helper.
pub(crate) async fn open_terminal_link(url: &str) -> Result<(), String> {
    let mut command = tokio::process::Command::from(open_command(url)?);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let status = tokio::time::timeout(Duration::from_secs(5), command.status())
        .await
        .map_err(|_| "Rex timed out. Check Rex before trying again.")?;
    check_open(command.as_std(), status)
}

/// Formats a human-readable Rex integration summary for `vapor rex status`.
pub fn rex_status_summary() -> String {
    let rex_env = RexEnv::detect();
    let binary = find_rex_binary();
    format_rex_status_summary(&rex_env, binary.as_deref())
}

/// Pure formatting helper for `rex_status_summary`.
pub fn format_rex_status_summary(rex_env: &RexEnv, binary: Option<&Path>) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "Inside Rex: {}",
        if rex_env.is_inside_rex() { "yes" } else { "no" }
    ));
    lines.push(format!(
        "REX_SESSION: {}",
        rex_env.session.as_deref().unwrap_or("(unset)")
    ));
    lines.push(format!(
        "REX_SERVER:  {}",
        rex_env.server.as_deref().unwrap_or("(unset)")
    ));
    lines.push(format!(
        "REX_BLOCK:   {}",
        rex_env.block.as_deref().unwrap_or("(unset)")
    ));
    lines.push(format!(
        "Rex binary:  {}",
        binary
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(not found)".to_string())
    ));
    lines.push("OSC 7501:    enabled (working/idle/blocked/done/error)".to_string());
    lines.join("\n")
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    #[tokio::test]
    async fn empty_terminal_link_is_rejected_before_rex_lookup() {
        assert!(
            open_terminal_link("  ")
                .await
                .unwrap_err()
                .contains("empty URL")
        );
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "vapor-rex-test-{label}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn detects_rex_env_vars() {
        let empty = RexEnv::from_lookup(|_| None);
        assert!(!empty.is_inside_rex());

        let inside = RexEnv::from_lookup(|k| match k {
            "REX_SESSION" => Some("sess-42".to_string()),
            "REX_SERVER" => Some("home".to_string()),
            _ => None,
        });
        assert!(inside.is_inside_rex());
        assert_eq!(inside.session.as_deref(), Some("sess-42"));
        assert_eq!(inside.server.as_deref(), Some("home"));
        assert_eq!(inside.block, None);
    }

    #[test]
    fn finds_rex_binary_in_path_or_fallback() {
        let dir = unique_temp_dir("bin");
        let bin_path = dir.join("rex");
        #[cfg(unix)]
        vapor_test_support::write_executable(&bin_path, "#!/bin/sh\nexit 0\n", 0o755);
        #[cfg(not(unix))]
        fs::write(&bin_path, "#!/bin/sh\nexit 0\n").unwrap();

        let found_in_path =
            find_rex_binary_in(Some(dir.as_os_str()), Path::new("/nonexistent/rex"));
        assert_eq!(found_in_path.as_deref(), Some(bin_path.as_path()));

        let found_in_fallback = find_rex_binary_in(None, &bin_path);
        assert_eq!(found_in_fallback.as_deref(), Some(bin_path.as_path()));

        let missing = find_rex_binary_in(None, Path::new("/nonexistent/rex"));
        assert!(missing.is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formats_status_summary() {
        let rex_env = RexEnv {
            session: Some("s1".to_string()),
            server: Some("mac-home".to_string()),
            block: Some("b9".to_string()),
        };
        let summary = format_rex_status_summary(&rex_env, Some(Path::new("/usr/local/bin/rex")));
        assert!(summary.contains("Inside Rex: yes"));
        assert!(summary.contains("REX_SESSION: s1"));
        assert!(summary.contains("/usr/local/bin/rex"));
        assert!(summary.contains("OSC 7501"));
    }
}
