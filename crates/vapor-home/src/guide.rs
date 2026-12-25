// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Non-blocking macOS floating setup guides and safe system deep links.
//!
//! Each guide runs as a short-lived child process whose lifetime is tied to its stdin pipe:
//! dropping [`Handle`] closes stdin, which dismisses the panel immediately so nothing lingers
//! after the user completes or skips a step, or if Vapor exits.

mod program;

pub use program::remove;

use serde_json::json;
use std::fmt;
use std::io::Write;
use std::process::{Child, ChildStdin, Command, Stdio};

/// Official macOS System Settings deep link to Privacy & Security > Microphone.
pub const MICROPHONE_SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone";

/// Which setup walkthrough the floating panel shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Topic {
    /// Guides turning on Remote Control in Rex (`Settings > General`).
    RexRemoteControl,
    /// Guides allowing Rex Server in macOS System Settings (`Privacy & Security > Microphone`).
    MacosMicrophone,
}

impl Topic {
    pub const fn id(self) -> &'static str {
        match self {
            Self::RexRemoteControl => "rex-remote-control",
            Self::MacosMicrophone => "macos-microphone",
        }
    }
}

/// Whether this machine can show a non-blocking macOS floating guide panel.
pub fn available() -> bool {
    program::available()
}

/// Whether this machine can open the macOS Microphone System Settings deep link.
pub fn can_open_microphone_settings() -> bool {
    let set = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    let remote = set("SSH_CONNECTION") || set("SSH_TTY");
    program::is_local_mac(std::env::consts::OS, remote)
}

/// A live floating guide process. Dropping it closes stdin and dismisses the window immediately.
pub struct Handle {
    child: Child,
    stdin: Option<ChildStdin>,
    finished: bool,
}

impl fmt::Debug for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Handle")
            .field("pid", &self.child.id())
            .field("finished", &self.finished)
            .finish()
    }
}

impl Handle {
    /// Whether the floating guide process is still running.
    pub fn is_open(&mut self) -> bool {
        !self.finished && matches!(self.child.try_wait(), Ok(None))
    }

    /// Shows a brief green confirmation state on the floating card, then lets it fade out and exit.
    pub fn finish(&mut self, summary: &str) {
        if self.finished {
            return;
        }
        self.finished = true;
        if let Some(stdin) = &mut self.stdin {
            let line = json!({ "is": "done", "summary": summary });
            let _ = writeln!(stdin, "{line}");
            let _ = stdin.flush();
        }
    }

    /// Dismisses the floating panel immediately.
    pub fn close(&mut self) {
        if let Some(mut stdin) = self.stdin.take() {
            let _ = writeln!(stdin, "close");
            let _ = stdin.flush();
        }
        self.finished = true;
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // If `finish` was called, let the panel complete its short confirmation fade
        // without tearing it down abruptly; otherwise close stdin immediately.
        if !self.finished {
            self.stdin.take();
        }
    }
}

/// Spawns the floating macOS guide panel for `topic`.
pub fn show(topic: Topic) -> Result<Handle, String> {
    let mut command = program::command(topic.id())?;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Vapor couldn't start the setup guide: {e}."))?;
    let stdin = child.stdin.take();
    Ok(Handle {
        child,
        stdin,
        finished: false,
    })
}

/// Opens macOS System Settings directly to Privacy & Security > Microphone, and launches the
/// floating guide panel beside it when available.
pub fn open_microphone_settings() -> Result<Option<Handle>, String> {
    if !can_open_microphone_settings() {
        return Err(
            "Open System Settings > Privacy & Security > Microphone on this Mac and allow Rex Server."
                .into(),
        );
    }
    let status = Command::new("/usr/bin/open")
        .arg(MICROPHONE_SETTINGS_URL)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("Vapor couldn't open System Settings: {e}."))?;
    if !status.success() {
        return Err(
            "Open System Settings > Privacy & Security > Microphone and allow Rex Server.".into(),
        );
    }
    // The deep link already succeeded; a missing helper in dev builds should not report an error.
    Ok(available()
        .then(|| show(Topic::MacosMicrophone).ok())
        .flatten())
}
