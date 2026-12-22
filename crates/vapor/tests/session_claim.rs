// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

#![cfg(unix)]

use std::process::Command;

#[test]
fn a_closed_session_starts_no_client() {
    let home = tempfile::tempdir().unwrap();
    assert!(vapor_providers::mission_receipts::fence(
        home.path(),
        "task-closed"
    ));
    // No daemon listens here: the wrapper has to stop before it asks one.
    let output = Command::new(env!("CARGO_BIN_EXE_vapor"))
        .env_clear()
        .env("HOME", home.path())
        .env("VAPOR_DAEMON_URL", "http://127.0.0.1:1")
        .current_dir(home.path())
        .args(["codex", "--task", "task-closed"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("closed or is already running"), "{said}");
}
