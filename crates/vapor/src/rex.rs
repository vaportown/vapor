// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Rex terminal integration helpers: environment detection, binary discovery, and
//! `vapor rex status` formatting.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use vapor_os::paths::Platform;
use vapor_proto::home::Rex;

pub(crate) mod recovery;
pub(crate) mod settings;
pub(crate) mod typed;

/// Default macOS Rex.app helper binary path.
pub const MACOS_REX_APP_BINARY: &str =
    "/Applications/Rex.app/Contents/Helpers/Rex Server.rex/Contents/MacOS/rex";

/// The Rex pane that this program runs in. Outside Rex, nothing is set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RexEnv {
    pub session: Option<String>,
    pub server: Option<String>,
    pub block: Option<String>,
}

impl RexEnv {
    /// Reads the variables that Rex sets in each of its panes.
    pub fn detect() -> Self {
        Self::from_lookup(|key| env::var(key).ok())
    }

    /// A program that was started from a pane, such as an editor or tmux, hands Rex's variables
    /// to terminals of its own. Those aren't panes, and name themselves in `TERM_PROGRAM`.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let read = |name| {
            let value = lookup(name)?.trim().to_owned();
            (!value.is_empty()).then_some(value)
        };
        let block = read("REX_BLOCK").filter(|_| read("TERM_PROGRAM").as_deref() == Some("rex"));
        if block.is_none() {
            return Self::default();
        }
        Self {
            session: read("REX_SESSION"),
            server: read("REX_SERVER"),
            block,
        }
    }

    pub fn is_inside_rex(&self) -> bool {
        self.block.is_some()
    }
}

/// Whether this program runs in a Rex pane.
pub fn is_inside_rex() -> bool {
    RexEnv::detect().is_inside_rex()
}

/// Starts Rex when it isn't running. An error says why Rex can't open anything on this computer.
pub(crate) async fn start() -> Result<(), String> {
    let program = find_rex_binary();
    let rex = crate::doctor::ask_rex(program.clone()).await;
    let fix = match rex {
        Some(Rex::NotInstalled) => "Get Rex from superlogical.com/rex.",
        Some(Rex::TooOld) => "Update Rex, and open it again.",
        Some(Rex::NotRunning) => {
            match program {
                _ if Platform::current() == Platform::MacOs => come_forward().await,
                // Without an app, a server is enough. It stays when this command ends.
                Some(rex) => ask(&rex, &["server", "start"]).await,
                None => false,
            };
            return Ok(());
        }
        // The daemon finds it in a moment, or says what is wrong.
        Some(Rex::Connected | Rex::Connecting) | None => return Ok(()),
    };
    let trouble = rex.and_then(vapor_home::first_run::rex_trouble);
    let says = trouble.map_or("Rex can't open it.", |(says, _)| says);
    Err(format!("{says} {fix}"))
}

/// Brings Rex's window in front of this terminal, and opens its app for that. False where the
/// person has to do it: only a Mac does that for a program.
pub(crate) async fn come_forward() -> bool {
    Platform::current() == Platform::MacOs && ask(Path::new("/usr/bin/open"), &["-a", "Rex"]).await
}

/// Runs a program that has nothing to say and may take a moment. Returns whether it worked.
async fn ask(program: &Path, args: &[&str]) -> bool {
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let ended = tokio::time::timeout(Duration::from_secs(3), command.status()).await;
    matches!(ended, Ok(Ok(status)) if status.success())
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

/// Formats a human-readable Rex integration summary for `vapor rex status`.
pub fn rex_status_summary() -> String {
    let rex_env = RexEnv::detect();
    let binary = find_rex_binary();
    format_rex_status_summary(&rex_env, binary.as_deref())
}

/// Pure formatting helper for `rex_status_summary`.
pub fn format_rex_status_summary(rex_env: &RexEnv, binary: Option<&Path>) -> String {
    let inside = if rex_env.is_inside_rex() { "yes" } else { "no" };
    let mut lines = vec![format!("Inside Rex: {inside}")];
    for (name, value) in [
        ("REX_SESSION:", &rex_env.session),
        ("REX_SERVER: ", &rex_env.server),
        ("REX_BLOCK:  ", &rex_env.block),
    ] {
        lines.extend(value.iter().map(|value| format!("{name} {value}")));
    }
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

    fn unique_temp_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "vapor-rex-test-{label}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    // [sessions.by-hand]
    #[test]
    fn only_a_pane_of_rex_is_inside_rex() {
        let read = |vars: &[(&str, &str)]| {
            RexEnv::from_lookup(|name| {
                let var = vars.iter().find(|(known, _)| *known == name);
                var.map(|(_, value)| (*value).to_owned())
            })
        };
        let (rex, block, group) = (
            ("TERM_PROGRAM", "rex"),
            ("REX_BLOCK", "b"),
            ("REX_SESSION", "g"),
        );
        let pane = read(&[rex, block, group]);
        assert!(pane.is_inside_rex());
        assert_eq!(pane.block.as_deref(), Some("b"));
        assert_eq!(pane.session.as_deref(), Some("g"));
        for elsewhere in [
            &[][..],
            &[rex, group],
            &[rex, group, ("REX_BLOCK", " ")],
            // An editor and tmux that were started from a pane.
            &[block, group, ("TERM_PROGRAM", "vscode")],
            &[block, group, ("TERM_PROGRAM", "tmux")],
            &[block, group],
        ] {
            assert_eq!(read(elsewhere), RexEnv::default(), "{elsewhere:?}");
            assert!(!read(elsewhere).is_inside_rex(), "{elsewhere:?}");
        }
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
        assert!(summary.contains("REX_BLOCK:   b9"));
        assert!(summary.contains("/usr/local/bin/rex"));
        assert!(summary.contains("OSC 7501"));

        let elsewhere = format_rex_status_summary(&RexEnv::default(), None);
        assert!(elsewhere.contains("Inside Rex: no"));
        assert!(!elsewhere.contains("REX_"), "{elsewhere}");
    }
}
