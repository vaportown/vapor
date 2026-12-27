// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Receive a sign-in URL from a client's private browser helper.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const URL_POLL: Duration = Duration::from_millis(25);

/// Writes the helper from a child shell, so no descriptor of the file open for
/// writing is ever held in this process. Another thread that forks while one is open
/// would carry it into its child, and running the helper would then fail with "Text
/// file busy" on Linux.
pub(crate) fn write_helper(shell: &Path, dir: &Path) -> Result<PathBuf, String> {
    let helper = dir.join("browser");
    let url = dir.join("url").to_string_lossy().replace('\'', r"'\''");
    // Antigravity's PTY can be writing url.part at the same time. Give each
    // browser invocation its own staging file in the same private directory.
    let script = format!(
        "#!/bin/sh\numask 077\npart='{url}'.browser.$$\nprintf '%s' \"$1\" > \"$part\" && mv \"$part\" '{url}'\n"
    );
    let failed =
        |e: &dyn std::fmt::Display| format!("Vapor could not write the sign-in helper: {e}");
    let mut child = Command::new(shell)
        .args([
            "-c",
            "umask 077 && set -C && cat > \"$1\" && chmod 700 \"$1\"",
            "sh",
        ])
        .arg(&helper)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| failed(&e))?;
    let written = child
        .stdin
        .take()
        .map(|mut input| input.write_all(script.as_bytes()));
    let status = child.wait().map_err(|e| failed(&e))?;
    match written {
        Some(Ok(())) if status.success() => Ok(helper),
        _ => Err(failed(&"the shell did not finish")),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WaitError {
    Exited,
    TimedOut,
}

/// Consume the file before the caller validates the provider's URL.
pub(crate) fn wait(
    file: &Path,
    timeout: Duration,
    mut exited: impl FnMut() -> bool,
) -> Result<String, WaitError> {
    let deadline = Instant::now() + timeout;
    loop {
        // A helper can rename the URL into place as the client exits.
        // Observe both stop conditions before the final read so that URL wins.
        let finished = exited();
        let remaining = deadline.saturating_duration_since(Instant::now());
        if let Ok(url) = fs::read_to_string(file) {
            let _ = fs::remove_file(file);
            return Ok(url);
        }
        if finished {
            return Err(WaitError::Exited);
        }
        if remaining.is_zero() {
            return Err(WaitError::TimedOut);
        }
        std::thread::sleep(URL_POLL.min(remaining));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_browser_helper_leaves_an_in_progress_pty_capture_alone() {
        let Ok(shell) = vapor_os::process::posix_shell() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let helper = write_helper(shell, dir.path()).unwrap();
        let pty_part = dir.path().join("url.part");
        fs::write(&pty_part, "partial").unwrap();
        let url = "https://accounts.google.com/o/oauth2/auth";
        assert!(Command::new(helper).arg(url).status().unwrap().success());
        assert_eq!(fs::read_to_string(dir.path().join("url")).unwrap(), url);
        assert_eq!(fs::read_to_string(pty_part).unwrap(), "partial");
    }

    #[test]
    fn a_url_published_during_the_last_poll_is_consumed_once() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("url.part");
        let file = dir.path().join("url");
        let url = "https://claude.com/cai/oauth/authorize?state=fixture";
        for exited in [true, false] {
            fs::write(&part, url).unwrap();
            // Publish as the reader checks the client on its final poll.
            let result = wait(&file, Duration::ZERO, || {
                fs::rename(&part, &file).unwrap();
                exited
            });
            assert_eq!(result.as_deref(), Ok(url));
            assert!(!file.exists());
            assert_eq!(wait(&file, Duration::ZERO, || true), Err(WaitError::Exited));
        }
    }

    #[test]
    fn an_unpublished_url_cannot_satisfy_an_exit_or_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("url");
        fs::write(dir.path().join("url.part"), "partial").unwrap();
        assert_eq!(wait(&file, Duration::ZERO, || true), Err(WaitError::Exited));
        assert_eq!(
            wait(&file, Duration::ZERO, || false),
            Err(WaitError::TimedOut)
        );
    }
}
