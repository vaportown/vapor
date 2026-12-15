// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Exercise the CLI against a disposable host with no session data.
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command;

#[tokio::test]
async fn local_resume_skips_discovery_only_for_explicit_ids() {
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    for (base, args, expected, status, detail) in [
        (
            "",
            &["lost"][..],
            "POST /v1/tasks/lost/resume",
            "409 Conflict",
            "unsupported session",
        ),
        ("", &[], "GET /v1/tasks", "200 OK", "[]"),
        ("", &["--all"], "GET /v1/tasks", "200 OK", "[]"),
        (
            "/host",
            &["lost"],
            "GET /host/v1/tasks",
            "403 Forbidden",
            "request denied",
        ),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_vapor"));
        command
            .env_clear()
            .env("HOME", home.path())
            .env("VAPOR_DAEMON_URL", format!("{url}{base}"))
            .current_dir(home.path())
            .args(["sessions", "resume"])
            .args(args)
            .kill_on_drop(true);
        let output = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let serve = async {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut line = String::new();
                socket.read_line(&mut line).await.unwrap();
                assert_eq!(line.trim_end(), format!("{expected} HTTP/1.1"));
                loop {
                    line.clear();
                    assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                let reply = format!(
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{detail}",
                    detail.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            };
            tokio::join!(serve, command.output()).1.unwrap()
        })
        .await
        .unwrap();
        assert_eq!(output.status.success(), status == "200 OK");
        let error = String::from_utf8_lossy(&output.stderr);
        let text = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() {
            assert!(error.contains("resumes Claude conversations"));
            assert!(error.contains("codex resume <conversation-id>"));
            assert!(error.contains("original Codex profile"));
            assert!(!error.contains("vapor codex resume"));
        }
        if status == "409 Conflict" {
            assert!(error.contains(detail));
        } else if status == "403 Forbidden" {
            assert!(error.contains("HTTP 403"));
        } else if args.is_empty() {
            assert!(text.contains("No lost Claude sessions"));
            assert!(text.contains("codex resume <conversation-id>"));
        }
    }
}

#[tokio::test]
async fn a_running_session_without_access_is_not_told_to_resume_itself() {
    let home = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_vapor"))
        .env_clear()
        .env("HOME", home.path())
        .env("VAPOR_SESSION_ID", "fixture")
        .env("VAPOR_DAEMON_URL", "http://127.0.0.1:1")
        .current_dir(home.path())
        .args(["files", "ls"])
        .output()
        .await
        .unwrap();
    assert!(!output.status.success());
    let hint = String::from_utf8_lossy(&output.stderr);
    assert!(hint.contains("new Vapor session"), "{hint}");
    assert!(!hint.to_lowercase().contains("resume"));
}
