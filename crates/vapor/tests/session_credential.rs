// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Verify that wrapped sessions authenticate with `VAPOR_SESSION_CREDENTIAL`
//! when a client strips `*TOKEN*` environment variables, and never fall back
//! to the person's local credential.

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command;

#[tokio::test]
async fn files_ls_authenticates_with_session_credential_when_token_env_is_stripped() {
    let home = tempfile::tempdir().unwrap();
    let local_token_path = home.path().join(".local/share/vapor/local-token");
    std::fs::create_dir_all(local_token_path.parent().unwrap()).unwrap();
    std::fs::write(&local_token_path, "person-local-secret\n").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());

    let mut command = Command::new(env!("CARGO_BIN_EXE_vapor"));
    command
        .env_clear()
        .env("HOME", home.path())
        .env("VAPOR_DAEMON_URL", &url)
        .env("VAPOR_SESSION_ID", "session-codex-fixture")
        .env("VAPOR_SESSION_CREDENTIAL", "vapor-session-codex.cred")
        .current_dir(home.path())
        .args(["files", "ls"])
        .kill_on_drop(true);

    let serve = async {
        let (socket, _) =
            tokio::time::timeout(std::time::Duration::from_secs(10), listener.accept())
                .await
                .unwrap()
                .unwrap();
        let mut socket = BufReader::new(socket);
        let mut request_line = String::new();
        socket.read_line(&mut request_line).await.unwrap();
        assert!(
            request_line.starts_with("GET /v2/files"),
            "unexpected request: {request_line}"
        );
        let mut auth = None;
        loop {
            let mut line = String::new();
            let read = socket.read_line(&mut line).await.unwrap();
            assert_ne!(read, 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("authorization")
            {
                auth = Some(value.trim().to_owned());
            }
        }
        assert_eq!(auth.as_deref(), Some("Bearer vapor-session-codex.cred"));
        let body = r#"{"files":[]}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(reply.as_bytes()).await.unwrap();
    };

    let output = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(serve, command.output()).1.unwrap()
    })
    .await
    .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn empty_session_credential_env_blocks_local_token_fallback_and_person_commands() {
    let home = tempfile::tempdir().unwrap();
    let local_token_path = home.path().join(".local/share/vapor/local-token");
    std::fs::create_dir_all(local_token_path.parent().unwrap()).unwrap();
    std::fs::write(&local_token_path, "person-local-secret\n").unwrap();

    // Even without VAPOR_SESSION_ID or VAPOR_SESSION_TOKEN, an empty
    // VAPOR_SESSION_CREDENTIAL keeps the process in session context and refuses
    // to read the local token.
    let files = Command::new(env!("CARGO_BIN_EXE_vapor"))
        .env_clear()
        .env("HOME", home.path())
        .env("VAPOR_DAEMON_URL", "http://127.0.0.1:1")
        .env("VAPOR_SESSION_CREDENTIAL", "")
        .current_dir(home.path())
        .args(["files", "ls"])
        .output()
        .await
        .unwrap();
    assert!(!files.status.success());
    let stderr = String::from_utf8_lossy(&files.stderr);
    assert!(
        stderr.contains("session credential"),
        "expected session credential error, got: {stderr}"
    );

    // Person-only connections commands also refuse when only VAPOR_SESSION_CREDENTIAL is set.
    let conn = Command::new(env!("CARGO_BIN_EXE_vapor"))
        .env_clear()
        .env("HOME", home.path())
        .env("VAPOR_DAEMON_URL", "http://127.0.0.1:1")
        .env("VAPOR_SESSION_CREDENTIAL", "vapor-session-codex.cred")
        .current_dir(home.path())
        .args(["connections", "show", "forge"])
        .output()
        .await
        .unwrap();
    assert!(!conn.status.success());
    let conn_err = String::from_utf8_lossy(&conn.stderr);
    assert!(
        conn_err.contains("VAPOR_SESSION_CREDENTIAL is set"),
        "expected session marker rejection, got: {conn_err}"
    );
}
