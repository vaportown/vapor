// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Exercise the CLI against a disposable host with synthetic sessions.
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command;
use vapor_providers::mission_receipts::{OPENING, allow};

#[tokio::test]
async fn local_resume_skips_discovery_only_for_explicit_ids() {
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let resumed = serde_json::json!({"task": {
        "id": "closed", "prompt": "", "title": "Review", "provider": "codex",
        "cwd": "/", "project": "test", "rex_session": "test", "state": "launching",
        "headline": "", "created_at_secs": 2, "updated_at_secs": 3, "facets": {}
    }})
    .to_string();
    for (args, expected, status, detail) in [
        (
            &["lost"][..],
            "POST /v1/tasks/lost/resume",
            "409 Conflict",
            "This session has no saved conversation, so review its request in Closed on the Vapor screen.",
        ),
        (&[], "GET /v1/tasks", "200 OK", "[]"),
        (&[], "GET /v1/tasks", "403 Forbidden", ""),
        (
            &["closed"],
            "POST /v1/tasks/closed/resume",
            "200 OK",
            resumed.as_str(),
        ),
        (&["--all"], "GET /v1/tasks", "200 OK", "[]"),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_vapor"));
        command
            .env_clear()
            .env("HOME", home.path())
            .env("VAPOR_DAEMON_URL", &url)
            .current_dir(home.path())
            .args(["sessions", "resume"])
            .args(args)
            .kill_on_drop(true);
        let output = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let serve = async {
                let (socket, line, _) = request(&listener).await;
                assert_eq!(line, format!("{expected} HTTP/1.1"));
                respond(socket, status, detail).await;
            };
            tokio::join!(serve, command.output()).1.unwrap()
        })
        .await
        .unwrap();
        assert_eq!(output.status.success(), status == "200 OK");
        let error = String::from_utf8_lossy(&output.stderr);
        let text = String::from_utf8_lossy(&output.stdout);
        if status == "409 Conflict" {
            assert_eq!(
                error.trim(),
                format!("vapor: cannot resume `lost`: {detail}")
            );
            assert!(text.is_empty());
        } else if args.is_empty() {
            let hint = if output.status.success() {
                assert!(text.contains("No lost Claude sessions"));
                &text
            } else {
                &error
            };
            assert!(
                hint.contains("vapor sessions resume <session-id>"),
                "{hint}"
            );
            assert!(hint.contains("any client"), "{hint}");
            assert!(!hint.contains("codex resume"), "{hint}");
        } else if args == ["closed"] {
            assert!(text.contains("Resumed `closed`"), "{text}");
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
        .args(["history", "auto-summaries", "check"])
        .output()
        .await
        .unwrap();
    assert!(!output.status.success());
    let hint = String::from_utf8_lossy(&output.stderr);
    assert!(hint.contains("new Vapor session"), "{hint}");
    assert!(!hint.to_lowercase().contains("resume"));
}

// Earlier hosts started a session-ID resume through the ordinary wrapper.
// Reject the claim to exercise an interruption before any client can run.
#[tokio::test]
async fn a_legacy_resume_registers_its_original_conversation_before_leasing() {
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let id = "lost-resume-2";
    let native = "11223344-5566-7788-99aa-bbccddeeff00";
    let task = serde_json::json!({
        "id": id, "prompt": "", "title": "", "provider": "claude", "cwd": home.path(),
        "project": "test", "rex_session": "test", "state": "launching", "headline": "",
        "created_at_secs": 2, "updated_at_secs": 2,
        "facets": {
            "vapor.resume": {"from":"lost", "id":native, "account_id":"claude:original"},
            "vapor.native_session": {"provider":"claude", "id":native, "account_id":"claude:original"}
        }
    });
    let record: vapor_proto::TaskRecord = serde_json::from_value(task.clone()).unwrap();
    assert!(!record.resumes_native_conversation());
    // Such an option is no reason to lose the conversation. The client only reads then.
    let mut unreadable = task.clone();
    unreadable["facets"]["vapor.resume"]["options"] = serde_json::json!({"limits": "newer"});
    for (args, task, claim) in [
        (&["claude", "--task", id][..], &task, true),
        (&["claude", "--task", id], &unreadable, true),
        (&["native-resume-wrapper", id], &task, false),
        (&["codex", "--task", id], &task, false),
    ] {
        // The daemon does this before it asks Rex for a pane. One opening starts once.
        assert!(allow(home.path(), id, "again").unwrap());
        let mut command = Command::new(env!("CARGO_BIN_EXE_vapor"));
        command
            .env_clear()
            .env(OPENING, "again")
            .env("HOME", home.path())
            .env("PATH", home.path())
            .env(
                "VAPOR_DAEMON_URL",
                format!("http://{}", listener.local_addr().unwrap()),
            )
            .current_dir(home.path())
            .args(args)
            .kill_on_drop(true);
        let serve = async {
            let (socket, line, _) = request(&listener).await;
            assert_eq!(line, format!("GET /v1/tasks/{id} HTTP/1.1"));
            respond(socket, "200 OK", &task.to_string()).await;
            if claim {
                let (socket, line, body) = request(&listener).await;
                assert_eq!(line, format!("POST /v1/tasks/{id}/attach HTTP/1.1"));
                let attach: vapor_proto::AttachTaskRequest = serde_json::from_slice(&body).unwrap();
                assert_eq!(attach.native_session_id.as_deref(), Some(native));
                assert_eq!(attach.account_id.0, "claude:original");
                // A busy pane (409) can be retried. The host refuses this claim for good.
                respond(socket, "403 Forbidden", "").await;
            }
            let (socket, line, _) = request(&listener).await;
            assert_eq!(line, format!("POST /v1/tasks/{id}/launch-failed HTTP/1.1"));
            respond(socket, "204 No Content", "").await;
        };
        let ((), output) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(serve, command.output())
        })
        .await
        .unwrap();
        assert!(!output.unwrap().status.success());
    }
}

// Two clients would write into one conversation, so the wrapper asks the daemon before it
// starts one. A session whose process is gone keeps nobody from the conversation.
#[tokio::test]
async fn a_conversation_that_a_running_session_has_open_starts_no_second_client() {
    let home = tempfile::tempdir().unwrap();
    let native = "11223344-5566-7788-99aa-bbccddeeff00";
    for (pid, open) in [(std::process::id(), true), (u32::MAX, false)] {
        let sessions = serde_json::json!([{
            "id": "other", "prompt": "", "title": "Fix the tests", "provider": "claude",
            "cwd": home.path(), "project": "test", "rex_session": "test", "state": "idle",
            "headline": "", "created_at_secs": 2, "updated_at_secs": 2, "pid": pid,
            "facets": {"vapor.native_session":
                {"provider": "claude", "id": native, "account_id": "claude:original"}}
        }]);
        let mut command = Command::new(env!("CARGO_BIN_EXE_vapor"));
        command
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", home.path())
            .env("DO_NOT_TRACK", "1")
            .env("VAPOR_DAEMON_URL", daemon_with(sessions.to_string()).await)
            .current_dir(home.path())
            .args(["claude", "--here", "--resume", native])
            .kill_on_drop(true);
        let output = tokio::time::timeout(std::time::Duration::from_secs(10), command.output());
        let output = output.await.unwrap().unwrap();
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        let refused = error.contains("has this conversation open: Fix the tests.");
        assert_eq!(refused, open, "{error}");
    }
}

/// The address of a daemon that knows these sessions and nothing else.
async fn daemon_with(sessions: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let sessions = sessions.clone();
            // The wrapper can end while one of its questions is on its way.
            tokio::spawn(async move {
                let mut socket = BufReader::new(socket);
                let (mut asked, mut header) = (String::new(), String::new());
                let _ = socket.read_line(&mut asked).await;
                while matches!(socket.read_line(&mut header).await, Ok(3..)) {}
                let (status, body) = match asked.starts_with("GET /v1/tasks ") {
                    true => ("200 OK", &*sessions),
                    false => ("404 Not Found", ""),
                };
                let length = body.len();
                let reply = format!(
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n{body}"
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            });
        }
    });
    url
}

async fn request(listener: &TcpListener) -> (tokio::net::TcpStream, String, Vec<u8>) {
    let (socket, _) = tokio::time::timeout(std::time::Duration::from_secs(10), listener.accept())
        .await
        .expect("expected a request from the wrapper")
        .unwrap();
    let mut socket = BufReader::new(socket);
    let mut line = String::new();
    socket.read_line(&mut line).await.unwrap();
    let request = line.trim_end().to_owned();
    let mut len = 0;
    loop {
        line.clear();
        assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some(size) = line.to_lowercase().strip_prefix("content-length:") {
            len = size.trim().parse::<usize>().unwrap();
        }
    }
    assert!(len < 16 * 1024);
    let mut body = vec![0; len];
    socket.read_exact(&mut body).await.unwrap();
    (socket.into_inner(), request, body)
}

async fn respond(mut socket: tokio::net::TcpStream, status: &str, detail: &str) {
    let reply = format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{detail}",
        detail.len()
    );
    socket.write_all(reply.as_bytes()).await.unwrap();
}
