// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

#![cfg(unix)]

use std::{path::Path, process::Command};

/// What the wrapper in a pane says when it won't start the session `id`. No daemon listens
/// here, so it has to stop before it asks one.
fn refusal(home: &Path, id: &str) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_vapor"))
        .env_clear()
        .env("HOME", home)
        .env("VAPOR_DAEMON_URL", "http://127.0.0.1:1")
        .current_dir(home)
        .args(["codex", "--task", id])
        .output()
        .unwrap();
    assert!(!output.status.success());
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn a_closed_session_starts_no_client() {
    let home = tempfile::tempdir().unwrap();
    assert!(vapor_providers::mission_receipts::fence(
        home.path(),
        "task-closed"
    ));
    let said = refusal(home.path(), "task-closed");
    assert!(said.contains("closed or is already running"), "{said}");
}

/// Rex runs a pane's command again after a restart, also in a pane that is left from before
/// 0.8. Such a pass has no claim that would stop it.
#[test]
fn a_pass_of_a_mission_from_before_starts_no_client() {
    let home = tempfile::tempdir().unwrap();
    let said = refusal(home.path(), "mission-0123456789abcdef0123456789abcdef");
    assert!(said.contains("You can close it"), "{said}");
}
