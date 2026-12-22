// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Verify that wrapped sessions authenticate with `VAPOR_SESSION_CREDENTIAL`
//! when a client strips `*TOKEN*` environment variables, and never fall back
//! to the person's local credential.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command;

fn vapor_cmd(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_vapor"));
    command.env_clear().env("HOME", home).current_dir(home);
    if let Some(root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", root);
    }
    command.kill_on_drop(true);
    command
}

#[tokio::test]
async fn blank_session_credential_never_falls_back_to_local_token_on_notification_writes() {
    let home = tempfile::tempdir().unwrap();
    let local_token_path = home.path().join(".local/share/vapor/local-token");
    std::fs::create_dir_all(local_token_path.parent().unwrap()).unwrap();
    std::fs::write(&local_token_path, "person-local-secret\n").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let saw_write = Arc::new(AtomicBool::new(false));
    let saw_write_srv = Arc::clone(&saw_write);

    let server = tokio::spawn(async move {
        while let Ok(Ok((socket, _))) =
            tokio::time::timeout(Duration::from_secs(10), listener.accept()).await
        {
            let mut socket = BufReader::new(socket);
            let mut request_line = String::new();
            if socket.read_line(&mut request_line).await.unwrap_or(0) == 0 {
                continue;
            }
            loop {
                let mut line = String::new();
                if socket.read_line(&mut line).await.unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
            }
            if request_line.starts_with("GET /v2/meta") {
                let body = r#"{"features":[{"name":"triggers"},{"name":"notifications"}]}"#;
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            } else {
                saw_write_srv.store(true, Ordering::SeqCst);
                let _ = socket
                    .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n")
                    .await;
            }
        }
    });

    for (env_name, env_value) in [
        ("VAPOR_SESSION_CREDENTIAL", ""),
        ("VAPOR_SESSION_CREDENTIAL", "   "),
        ("VAPOR_SESSION_LINK_CREDENTIAL", "unavailable"),
        ("VAPOR_SESSION_TOKEN", ""),
    ] {
        for args in [&["ask", "Need confirmation"][..]] {
            let output = tokio::time::timeout(
                Duration::from_secs(10),
                vapor_cmd(home.path())
                    .env("VAPOR_DAEMON_URL", &url)
                    .env(env_name, env_value)
                    .args(args)
                    .output(),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(
                !output.status.success(),
                "{args:?} unexpectedly succeeded with {env_name}={env_value:?}"
            );
            let err = String::from_utf8_lossy(&output.stderr);
            assert!(
                err.contains("empty") && err.contains("local token"),
                "expected empty session credential refusal for {args:?}, got: {err}"
            );
        }
    }

    server.abort();
    assert!(
        !saw_write.load(Ordering::SeqCst),
        "blank session credential must never send a write request with the local token"
    );
}

#[tokio::test]
async fn a_setup_agent_can_inspect_readiness_but_cannot_read_the_account_or_start_a_session() {
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let mut cmd = vapor_cmd(home.path());
        cmd.env("VAPOR_SESSION_ID", "session-codex-fixture")
            .env("VAPOR_SESSION_CREDENTIAL", "vapor-session-codex.cred")
            .arg("opencode")
            .args(args);
        cmd
    };
    let status = run(&["status", "--json"]).output().await.unwrap();
    assert!(status.status.success(), "{:?}", status.stderr);
    let json: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(json["openrouter"], "disconnected");
    assert_eq!(json["installed"], false);
    let models = json["defaults"].as_array().unwrap();
    assert_eq!(models.len(), 3);
    assert!(models.iter().all(|m| m["tier"] == "light"));
    for args in [
        &["budget", "off"][..],
        &["usage"],
        &["login"],
        &["credits"],
        &["logout"],
        &["resolve"],
        &["--auto"],
        &["--min-terminal-score", "57"],
        &["--model", "test/model"],
        &["--local"],
    ] {
        let output = run(args).output().await.unwrap();
        assert!(!output.status.success(), "{args:?}");
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("person's local client"));
    }
    // A dispatched session can request a handoff. A disposable HOME has
    // no personal desktop, so the CLI must return the manual command.
    for (args, fallback) in [
        (&["setup", "auto"][..], "vapor opencode --auto"),
        (
            &["setup", "auto", "--min-terminal-score", "57"][..],
            "vapor opencode --min-terminal-score 57",
        ),
    ] {
        let blocked = run(args)
            .env("VAPOR_TASK_ID", "dispatched")
            .output()
            .await
            .unwrap();
        assert!(!blocked.status.success());
        assert!(String::from_utf8_lossy(&blocked.stderr).contains(fallback));
        assert!(blocked.stdout.is_empty());
    }
    assert!(!home.path().join(".local/share/vapor-opencode").exists());
}

#[tokio::test]
async fn benchmark_results_are_identical_for_people_and_wrapped_agents() {
    let home = tempfile::tempdir().unwrap();
    let mut outputs = Vec::new();
    for context in [None, Some("VAPOR_SESSION_ID"), Some("VAPOR_OPENCODE_CHILD")] {
        let mut command = vapor_cmd(home.path());
        if let Some(key) = context {
            command.env(key, "test");
        }
        let result = command
            .args(["opencode", "benchmarks", "--json"])
            .output()
            .await
            .unwrap();
        assert!(result.status.success());
        assert!(result.stderr.is_empty());
        outputs.push(result.stdout);
    }
    assert!(outputs.windows(2).all(|p| p[0] == p[1]));
    let data: serde_json::Value = serde_json::from_slice(&outputs[0]).unwrap();
    assert_eq!(data["version"], 1);
    assert_eq!(data["benchmark"]["version"], "4.1.0");
    assert_eq!(data["defaults"][0]["run"]["accuracy"], 59.7);
    assert_eq!(data["defaults"][1]["run"]["accuracy"], 56.97);
    assert!(data["defaults"][2]["run"].is_null());
    assert_eq!(data["hosted_references"].as_array().unwrap().len(), 3);
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn opencode_tools_without_a_vapor_session_can_read_help_but_never_act_as_the_person() {
    let home = tempfile::tempdir().unwrap();
    for (args, allowed) in [
        (&["telemetry", "status"][..], false),
        (&["opencode", "usage"], false),
        (&["opencode", "status", "--json"], false),
        (&["opencode", "setup"], false),
        (&["opencode", "setup", "--json"], false),
        (
            &["opencode", "setup", "auto", "--min-terminal-score", "57"],
            false,
        ),
        (&["opencode", "install"], false),
        (&["guide"], true),
        (&["opencode", "--help"], true),
    ] {
        let output = vapor_cmd(home.path())
            .env("VAPOR_OPENCODE_CHILD", "1")
            .args(args)
            .output()
            .await
            .unwrap();
        assert_eq!(output.status.success(), allowed, "{args:?}");
        if !allowed {
            assert!(output.stdout.is_empty());
            assert!(String::from_utf8_lossy(&output.stderr).contains("personal terminal"));
        }
    }
}

#[tokio::test]
async fn the_one_screen_never_takes_the_person_token_inside_a_session() {
    let home = tempfile::tempdir().unwrap();
    let local_token_path = home.path().join(".local/share/vapor/local-token");
    std::fs::create_dir_all(local_token_path.parent().unwrap()).unwrap();
    std::fs::write(&local_token_path, "person-local-secret\n").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());

    for marker in [
        "VAPOR_SESSION_ID",
        "VAPOR_SESSION_TOKEN",
        "VAPOR_SESSION_CREDENTIAL",
        "VAPOR_SESSION_LINK_CREDENTIAL",
        "VAPOR_TASK_ID",
    ] {
        let output = tokio::time::timeout(
            Duration::from_secs(10),
            vapor_cmd(home.path())
                .env("VAPOR_DAEMON_URL", &url)
                .env(marker, "session-fixture")
                .arg("home")
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!output.status.success(), "{marker}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("outside an agent session"),
            "{marker}: {error}"
        );
    }
    let asked = tokio::time::timeout(Duration::from_millis(1), listener.accept()).await;
    assert!(
        asked.is_err(),
        "the screen reached the daemon from a session"
    );
}
