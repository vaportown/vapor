// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Verify that wrapped sessions authenticate with `VAPOR_SESSION_CREDENTIAL`
//! when a client strips `*TOKEN*` environment variables, and never fall back
//! to the person's local credential.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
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

    let empty = "The session credential is empty";
    let unknown = "Vapor could not verify this session";
    for (env_name, env_value, refusal) in [
        ("VAPOR_SESSION_CREDENTIAL", "", empty),
        ("VAPOR_SESSION_CREDENTIAL", "   ", empty),
        ("VAPOR_SESSION_LINK_CREDENTIAL", "unavailable", unknown),
        ("VAPOR_SESSION_TOKEN", "", empty),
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
            assert!(err.contains(refusal), "{args:?} with {env_name}: {err}");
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
    assert_eq!(
        json["suggested"].as_array().unwrap().len(),
        vapor_providers::opencode::routing::REVIEWED.len()
    );
    for args in [
        &["budget", "off"][..],
        &["usage"],
        &["login"],
        &["credits"],
        &["logout"],
        &["resolve"],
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
    let blocked = run(&["setup", "auto"])
        .env("VAPOR_TASK_ID", "dispatched")
        .output()
        .await
        .unwrap();
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("run vapor opencode in"));
    assert!(blocked.stdout.is_empty());
    assert!(!home.path().join(".local/share/vapor-opencode").exists());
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
        (&["opencode", "setup", "auto"], false),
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

/// The daemon tells from the token who changes a login.
#[tokio::test]
async fn a_change_to_a_login_carries_the_token_of_whoever_makes_it() {
    const SESSION: &str = "vapor-session-fixture";
    let home = tempfile::tempdir().unwrap();
    let local_token_path = home.path().join(".local/share/vapor/local-token");
    std::fs::create_dir_all(local_token_path.parent().unwrap()).unwrap();
    std::fs::write(&local_token_path, "person\n").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let changes = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&changes);
    let server = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let mut socket = BufReader::new(socket);
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                if socket.read_line(&mut head).await.unwrap_or(0) == 0 {
                    break;
                }
            }
            let Some((call, headers)) = head.split_once(" HTTP/1.1\r\n") else {
                continue;
            };
            let mut status = "404 Not Found";
            if call.contains("/v1/accounts/") {
                let token = headers
                    .lines()
                    .find_map(|l| l.strip_prefix("Authorization: "));
                let token = token.unwrap_or_default().to_owned();
                seen.lock().unwrap().push((call.to_owned(), token));
                status = "200 OK";
            }
            let login = r#"{"id":"claude:a","label":"a","provider":"claude","readiness":"ready","usage":null,"active_sessions":0,"active_frontier_sessions":0,"supports_images":true}"#;
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{login}",
                login.len()
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    let run = |session: bool, args: &[&str]| {
        let mut command = vapor_cmd(home.path());
        command
            .env("VAPOR_DAEMON_URL", &url)
            .arg("harness")
            .args(args);
        if session {
            command
                .env("VAPOR_SESSION_ID", "session")
                .env("VAPOR_SESSION_CREDENTIAL", SESSION);
        }
        command
    };
    let output = run(
        true,
        &[
            "add",
            "--provider",
            "claude",
            "--email",
            "a@example.org",
            "--config-dir",
            home.path().to_str().unwrap(),
        ],
    )
    .output()
    .await
    .unwrap();
    assert!(output.status.success(), "{output:?}");
    let sent = changes.lock().unwrap().drain(..).collect::<Vec<_>>();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].0.starts_with("POST /v1/accounts/add/claude?"));
    assert_eq!(sent[0].1, format!("Bearer {SESSION}"));

    let output = run(false, &["unhold", "claude:a"]).output().await.unwrap();
    assert!(output.status.success(), "{output:?}");
    let sent = changes.lock().unwrap().drain(..).collect::<Vec<_>>();
    assert_eq!(
        sent,
        [(
            "POST /v1/accounts/claude:a/unhold".to_owned(),
            "Bearer person".to_owned()
        )]
    );
    for change in ["unhold", "rm", "switch", "claim-reset"] {
        let output = run(true, &[change, "claude:a"]).output().await.unwrap();
        assert!(!output.status.success(), "{output:?}");
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(
            said.contains(&format!("vapor harness {change} claude:a")),
            "{said}"
        );
        assert!(changes.lock().unwrap().is_empty());
    }
    server.abort();
}

/// The terminal that a script or an agent's shell began in can close while `vapor ask` waits. Then
/// the daemon can't tell who reads, and the command shows the request that it asked with.
#[tokio::test]
async fn a_question_whose_terminal_closed_is_read_with_the_request_that_asked_it() {
    let home = tempfile::tempdir().unwrap();
    let local_token_path = home.path().join(".local/share/vapor/local-token");
    std::fs::create_dir_all(local_token_path.parent().unwrap()).unwrap();
    std::fs::write(&local_token_path, "person\n").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let mut asked = String::new();
        while let Ok((socket, _)) = listener.accept().await {
            let mut socket = BufReader::new(socket);
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                if socket.read_line(&mut head).await.unwrap_or(0) == 0 {
                    break;
                }
            }
            let header = |name: &str| head.lines().find_map(|line| line.strip_prefix(name));
            let shown = header("Authorization: Bearer ").unwrap_or_default();
            let at = "2026-12-23T12:00:00.000Z";
            let mut status = "200 OK";
            let body = if head.starts_with("GET /v2/meta ") {
                serde_json::json!({"features": [{"name": "notifications"}]})
            } else if head.starts_with("POST /v2/notifications ") {
                let length = header("Content-Length: ").unwrap().parse().unwrap();
                let mut body = vec![0; length];
                socket.read_exact(&mut body).await.unwrap();
                let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
                asked = body["request_id"].as_str().unwrap().to_owned();
                serde_json::json!({"notification": {"id": "ntf_1", "updated": at}})
            } else if head.starts_with("GET /v2/notifications/ntf_1/answer?") && shown == asked {
                serde_json::json!({"id": "ntf_1", "updated": at, "state": "resolved",
                    "resolution": {"reason": "answered", "text": "Stable", "at": at}})
            } else {
                status = "403 Forbidden";
                serde_json::json!({"error": "read a question in the session that asked it"})
            };
            let body = body.to_string();
            let length = body.len();
            let reply = format!("HTTP/1.1 {status}\r\nContent-Length: {length}\r\n\r\n{body}");
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    for session in [false, true] {
        let mut command = vapor_cmd(home.path());
        command
            .env("VAPOR_DAEMON_URL", &url)
            .args(["ask", "Which release?"]);
        if session {
            command
                .env("VAPOR_SESSION_ID", "session-1")
                .env("VAPOR_SESSION_CREDENTIAL", "vapor-session-fixture");
        }
        let output = command.output().await.unwrap();
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{session}: {output:?}");
        assert!(said.contains("Stable"), "{session}: {said}");
    }
    server.abort();
}

/// The daemon shows a question to the person, whose token changes at each start, and to the
/// session that asked, which it knows by its programs.
#[tokio::test]
async fn a_question_is_read_with_the_newest_token_of_the_person_and_without_it_in_a_session() {
    let home = tempfile::tempdir().unwrap();
    let local_token_path = home.path().join(".local/share/vapor/local-token");
    std::fs::create_dir_all(local_token_path.parent().unwrap()).unwrap();
    std::fs::write(&local_token_path, "before\n").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let reads = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&reads);
    let server = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let mut socket = BufReader::new(socket);
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                if socket.read_line(&mut head).await.unwrap_or(0) == 0 {
                    break;
                }
            }
            let Some((call, headers)) = head.split_once(" HTTP/1.1\r\n") else {
                continue;
            };
            let mut reply = ("200 OK", r#"{"features":[{"name":"notifications"}]}"#);
            if call != "GET /v2/meta" {
                let token = headers
                    .lines()
                    .find_map(|l| l.strip_prefix("Authorization: Bearer "))
                    .unwrap_or_default();
                seen.lock()
                    .unwrap()
                    .push((call.to_owned(), token.to_owned()));
                reply = ("200 OK", "{}");
                if token == "before" {
                    // An update started this daemon while the command ran.
                    std::fs::write(&local_token_path, "after\n").unwrap();
                    reply = ("403 Forbidden", "{}");
                }
            }
            let (status, body) = reply;
            let length = body.len();
            let reply = format!("HTTP/1.1 {status}\r\nContent-Length: {length}\r\n\r\n{body}");
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    let mut wrong = vec![];
    for (session, words, sent) in [
        (
            false,
            "ls --all",
            vec![("?all=true", "before"), ("?all=true", "after")],
        ),
        (false, "show ntf_1", vec![("/ntf_1", "after")]),
        (true, "show ntf_1", vec![("/ntf_1", "")]),
        (true, "status", vec![("?count_only=1", "")]),
        (true, "ls", vec![("?session=session-1", "")]),
        (true, "ls --all", vec![("?all=true&session=session-1", "")]),
        (
            true,
            "ls --session session-2",
            vec![("?session=session-2", "")],
        ),
    ] {
        let mut command = vapor_cmd(home.path());
        command.env("VAPOR_DAEMON_URL", &url).arg("notification");
        if session {
            command
                .env("VAPOR_SESSION_ID", "session-1")
                .env("VAPOR_SESSION_CREDENTIAL", "vapor-session-fixture");
        }
        let output = command.args(words.split(' ')).output().await.unwrap();
        let read = std::mem::take(&mut *reads.lock().unwrap());
        let sent = sent.into_iter().map(|(path, token)| {
            let call = format!("GET /v2/notifications{path}");
            (call, token.to_owned())
        });
        if !output.status.success() || read != sent.collect::<Vec<_>>() {
            wrong.push((session, words, read));
        }
    }
    server.abort();
    assert!(wrong.is_empty(), "{wrong:#?}");
}
