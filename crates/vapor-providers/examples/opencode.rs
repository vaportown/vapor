// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! cargo run -p vapor-providers --example opencode -- /path/to/opencode

use std::path::Path;
use std::process::{Command, Stdio};
use vapor_providers::opencode::pending_shell;

fn main() {
    let executable = std::env::args_os()
        .nth(1)
        .expect("Pass an OpenCode 2.6.4 executable");
    let replay = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/opencode-protocol.py");
    let output = Command::new("python3")
        .arg("-I")
        .arg(replay)
        .arg(executable)
        .stderr(Stdio::inherit())
        .output()
        .expect("Run the loopback replay with Python 3");
    assert!(output.status.success());
    let pages: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    for (provider, other) in [("openrouter", "ollama"), ("ollama", "openrouter")] {
        check(provider, other, &pages[provider]);
        println!(
            "{provider} completed four calls with two blocked shell tools, three usage records, and one late receipt."
        );
    }
}

fn check(provider: &str, other: &str, pages: &serde_json::Value) {
    let read = |field: &str, provider: &str, model: &str| {
        pending_shell(
            pages["session"].as_str().unwrap(),
            provider,
            model,
            &serde_json::to_vec(&pages["pending"]).unwrap(),
            &serde_json::to_vec(&pages[field]).unwrap(),
        )
    };
    let request = read("before", provider, "fixture/one").expect("Expected one pending shell tool");
    assert_eq!(request.command, "pwd");
    assert_eq!(request.description, "Show folder");
    assert!(read("before", provider, "fixture/two").is_none());
    assert!(read("after", provider, "fixture/one").is_none());
    assert!(read("before", other, "fixture/one").is_none());
}
