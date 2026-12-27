// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Formal state-machine and interleaving integration tests for `vapord`'s session
//! approval authority and wrapper identity protocol.
//!
//! Exercises the real HTTP/Unix-socket routes, `DaemonState`, SQLite `VaporStore`,
//! Claude `begin_hook` wait window, session rotation (`attach_task`), daemon restart,
//! process identity checks, and Rex recovery against the invariants modeled in
//! `specs/SessionApproval.tla`.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use vapor_core::RoutingPolicy;
use vapor_proto::session_approval::{Change, Limits, PermissionMode, Status, Subject, Synchronize};
use vapor_proto::{
    AccountId, AdoptSessionRequest, ApprovalActionKind, ApprovalRecord, ApprovalState,
    ApproveHookRequest, ApproveHookResponse, AttachTaskRequest, HostId, MessageDeliveryMode,
    PoolEvent, ProviderKind, SessionActivity, SessionId, TaskState,
};
use vapor_providers::rex_recovery::{
    Checkpoint, Claim, Options as RecoveryOptions, Recovery, Server, View, reference,
};
use vapord::http::serve_unix_with_auth_and_shutdown;
use vapord::rex_client::RexClient;
use vapord::state::DaemonState;

const AUTH_TOKEN: &str = "formal-test-person-token";

struct UnixDaemon {
    sock: PathBuf,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

impl UnixDaemon {
    async fn start(state: DaemonState, dir: &Path) -> Self {
        let sock = dir.join("vapord.sock");
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).expect("bind test unix socket");
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let _ = serve_unix_with_auth_and_shutdown(
                listener,
                state,
                Some(AUTH_TOKEN.to_owned()),
                async move {
                    let _ = rx.await;
                },
            )
            .await;
        });
        Self {
            sock,
            shutdown: Some(tx),
            handle: Some(handle),
        }
    }

    async fn post_json<T: serde::Serialize>(&self, path: &str, body: &T) -> (u16, String) {
        let payload = serde_json::to_string(body).expect("serialize request body");
        let mut stream = UnixStream::connect(&self.sock)
            .await
            .expect("connect to vapord unix socket");
        let req = format!(
            "POST {path} HTTP/1.1\r\n\
             Host: localhost\r\n\
             Authorization: Bearer {AUTH_TOKEN}\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n\
             {payload}",
            payload.len()
        );
        stream.write_all(req.as_bytes()).await.expect("write req");
        stream.flush().await.expect("flush req");
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.expect("read resp");
        let text = String::from_utf8(raw).expect("utf8 http response");
        let (head, body_part) = text
            .split_once("\r\n\r\n")
            .expect("valid HTTP header/body separator");
        let status: u16 = head
            .lines()
            .next()
            .expect("status line")
            .split_whitespace()
            .nth(1)
            .expect("status code")
            .parse()
            .expect("numeric status code");
        (status, body_part.to_owned())
    }

    async fn sync(&self, req: &Synchronize) -> (u16, Option<Status>) {
        let (code, body) = self.post_json("/v2/session-approval/sync", req).await;
        let status = (code == 200).then(|| serde_json::from_str(&body).expect("parse Status"));
        (code, status)
    }

    async fn approve_hook(
        &self,
        session: &str,
        provider: ProviderKind,
        summary: &str,
        cwd: &str,
    ) -> ApproveHookResponse {
        let req = ApproveHookRequest {
            provider,
            tool_name: "run_command".into(),
            kind: "command".into(),
            summary: summary.into(),
            cwd: Some(cwd.into()),
            reason: None,
            user_input: None,
        };
        let (code, body) = self
            .post_json(&format!("/v1/sessions/{session}/approve-hook"), &req)
            .await;
        assert_eq!(code, 200, "unexpected hook HTTP status {code}: {body}");
        serde_json::from_str(&body).expect("parse ApproveHookResponse")
    }

    async fn stop(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.await;
        }
    }
}

impl Drop for UnixDaemon {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

fn subject_for(state: &DaemonState, task: &vapor_proto::TaskRecord) -> Subject {
    Subject {
        host_id: state.host_id().0.clone(),
        task_id: task.id.clone(),
        created_at_secs: task.created_at_secs,
        session_id: task.session_id.as_ref().expect("task session_id").0.clone(),
    }
}

fn sync_req(
    session: &str,
    instance: &str,
    sequence: u64,
    permissions: PermissionMode,
    applied_revision: Option<u32>,
) -> Synchronize {
    Synchronize {
        sequence,
        session_id: session.into(),
        instance: instance.into(),
        limits: Limits {
            permissions,
            launch_questions: permissions == PermissionMode::Auto,
            transient_retries: true,
        },
        applied_revision,
    }
}

struct MockRex(serde_json::Value);

impl RexClient for MockRex {
    fn recovery_view(&self, _block: &str) -> Option<View> {
        serde_json::from_value(self.0.clone()).ok()
    }
}

// ---------------------------------------------------------------------------
// 1. Desired policy vs. PTY acknowledgment, fail-closed disable, and self-edit refusal
// ---------------------------------------------------------------------------

#[tokio::test]
async fn desired_policy_and_pty_ack_separation_and_wrapper_self_control_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let state = DaemonState::new(
        RoutingPolicy::default(),
        Some(dir.path().join("state.json")),
        None,
    )
    .with_home_dir(dir.path().to_path_buf());
    let daemon = UnixDaemon::start(state.clone(), dir.path()).await;

    let pid = std::process::id();
    let task = state
        .adopt_session(AdoptSessionRequest {
            pid,
            host_id: Some(state.host_id().clone()),
            session_id: SessionId("formal-sync-1".into()),
            account_id: AccountId("antigravity:local".into()),
            provider: ProviderKind::Antigravity,
            cwd: "/work/app".into(),
            rex_session: None,
            rex_block: None,
            native_session_id: None,
        })
        .await
        .unwrap();
    let subject = subject_for(&state, &task);
    let instance = "a".repeat(32);

    // First sync enrolls the wrapper, offers revision 1, and cannot mark applied yet
    // even if the client prematurely claims applied_revision = Some(1).
    let (code, status) = daemon
        .sync(&sync_req(
            "formal-sync-1",
            &instance,
            1,
            PermissionMode::Auto,
            Some(1),
        ))
        .await;
    assert_eq!(code, 200);
    let st = status.unwrap();
    assert_eq!((st.revision, st.enabled, st.applied), (1, true, false));

    // A session's own wrapper process cannot call /v2/session-approval/set to alter its
    // own person-owned policy (not_from_a_session enforces 403 FORBIDDEN).
    let self_change = Change {
        subject: subject.clone(),
        instance: instance.clone(),
        seen_revision: 1,
        enabled: false,
    };
    let (self_code, _) = daemon
        .post_json("/v2/session-approval/set", &self_change)
        .await;
    assert_eq!(self_code, 403);

    // Safe workspace command is fast-allowed while policy is enabled and wrapper is Auto.
    let allowed = daemon
        .approve_hook(
            "formal-sync-1",
            ProviderKind::Antigravity,
            "cargo test --workspace",
            "/work/app",
        )
        .await;
    assert_eq!(allowed.decision, "allow", "{allowed:?}");

    // Person disables approvals (rev 1 -> 2, enabled = false).
    // Even BEFORE the wrapper acknowledges rev 2, hooks immediately fail closed.
    let db = state.vapor_store().unwrap();
    assert_eq!(
        db.change_session_approval(&subject, 1, false).unwrap(),
        Some((2, false))
    );
    let blocked = daemon
        .approve_hook(
            "formal-sync-1",
            ProviderKind::Antigravity,
            "cargo test --workspace",
            "/work/app",
        )
        .await;
    assert_eq!(blocked.decision, "ask", "{blocked:?}");

    // Wrapper syncs rev 2 (unacknowledged at PTY yet), then acknowledges rev 2.
    let (code, st) = daemon
        .sync(&sync_req(
            "formal-sync-1",
            &instance,
            2,
            PermissionMode::Auto,
            Some(1),
        ))
        .await;
    assert_eq!(code, 200);
    let st = st.unwrap();
    assert_eq!((st.revision, st.enabled, st.applied), (2, false, false));

    // Wrapper acknowledges rev 2; wake its long-poll immediately via an inbox hint so
    // the test completes in milliseconds without waiting for the 10s WATCH timeout.
    let ack_sock = daemon.sock.clone();
    let ack_instance = instance.clone();
    let ack_fut = tokio::spawn(async move {
        let mut stream = UnixStream::connect(&ack_sock).await.unwrap();
        let req = sync_req(
            "formal-sync-1",
            &ack_instance,
            3,
            PermissionMode::Auto,
            Some(2),
        );
        let payload = serde_json::to_string(&req).unwrap();
        let http = format!(
            "POST /v2/session-approval/sync HTTP/1.1\r\n\
             Host: localhost\r\n\
             Authorization: Bearer {AUTH_TOKEN}\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n\
             {payload}",
            payload.len()
        );
        stream.write_all(http.as_bytes()).await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let text = String::from_utf8(raw).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        let code: u16 = head
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let status: Status = serde_json::from_str(body).unwrap();
        (code, status)
    });
    let mut ack_fut = std::pin::pin!(ack_fut);
    let (ack_code, ack_st) = {
        let mut attempt = 0u32;
        loop {
            let key = format!("msg/wake-ack-{attempt}");
            let _ = state.queue_session_message_with_meta(
                &task.id,
                &key,
                "Wake long poll.",
                vapor_store::shepherd::InboxMessageMeta {
                    delivery_mode: MessageDeliveryMode::BtwSideChat,
                    ..Default::default()
                },
            );
            attempt += 1;
            tokio::select! {
                res = &mut ack_fut => break res.unwrap(),
                _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
            }
        }
    };
    assert_eq!(ack_code, 200);
    assert_eq!(
        (ack_st.revision, ack_st.enabled, ack_st.applied),
        (2, false, true)
    );

    // Stale sequence replay is rejected with 409 Conflict.
    let (replay_code, _) = daemon
        .sync(&sync_req(
            "formal-sync-1",
            &instance,
            3,
            PermissionMode::Auto,
            Some(2),
        ))
        .await;
    assert_eq!(replay_code, 409);

    // Stale seen_revision (1) cannot overwrite rev 2.
    assert_eq!(db.change_session_approval(&subject, 1, true).unwrap(), None);
    assert_eq!(db.session_approval(&subject).unwrap(), (2, false));

    daemon.stop().await;
}

// ---------------------------------------------------------------------------
// 2. Claude begin_hook 3s wait window races (Auto enroll, Review enroll, disable)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn claude_begin_hook_wait_window_enforces_enrollment_limits_and_policy_changes() {
    let dir = tempfile::tempdir().unwrap();
    let state = DaemonState::new(
        RoutingPolicy::default(),
        Some(dir.path().join("state.json")),
        None,
    )
    .with_home_dir(dir.path().to_path_buf());
    let daemon = UnixDaemon::start(state.clone(), dir.path()).await;
    let pid = std::process::id();

    // Case A: Wrapper enrolls as PermissionMode::Review while Claude hook waits -> fails closed.
    let review_task = state
        .adopt_session(AdoptSessionRequest {
            pid,
            host_id: Some(state.host_id().clone()),
            session_id: SessionId("claude-wait-review".into()),
            account_id: AccountId("claude:local".into()),
            provider: ProviderKind::Claude,
            cwd: "/work/app".into(),
            rex_session: None,
            rex_block: None,
            native_session_id: None,
        })
        .await
        .unwrap();
    let review_sock = daemon.sock.clone();
    let hook_fut = tokio::spawn(async move {
        let mut stream = UnixStream::connect(&review_sock).await.unwrap();
        let req = ApproveHookRequest {
            provider: ProviderKind::Claude,
            tool_name: "Bash".into(),
            kind: "command".into(),
            summary: "cargo test".into(),
            cwd: Some("/work/app".into()),
            reason: None,
            user_input: None,
        };
        let payload = serde_json::to_string(&req).unwrap();
        let http = format!(
            "POST /v1/sessions/claude-wait-review/approve-hook HTTP/1.1\r\n\
             Host: localhost\r\n\
             Authorization: Bearer {AUTH_TOKEN}\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n\
             {payload}",
            payload.len()
        );
        stream.write_all(http.as_bytes()).await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let text = String::from_utf8(raw).unwrap();
        let (_, body) = text.split_once("\r\n\r\n").unwrap();
        serde_json::from_str::<ApproveHookResponse>(body).unwrap()
    });
    // Yield briefly so the hook enters begin_hook wait, then enroll as Review.
    tokio::task::yield_now().await;
    let (code, _) = daemon
        .sync(&sync_req(
            "claude-wait-review",
            &"b".repeat(32),
            1,
            PermissionMode::Review,
            None,
        ))
        .await;
    assert_eq!(code, 200);
    let reply = hook_fut.await.unwrap();
    assert_eq!(
        reply.decision, "ask",
        "Review-mode enrollment must fail closed: {reply:?}"
    );
    assert_eq!(review_task.provider, ProviderKind::Claude);

    // Case B: Wrapper enrolls as PermissionMode::Auto while Claude hook waits -> allows safe command.
    let _auto_task = state
        .adopt_session(AdoptSessionRequest {
            pid,
            host_id: Some(state.host_id().clone()),
            session_id: SessionId("claude-wait-auto".into()),
            account_id: AccountId("claude:local".into()),
            provider: ProviderKind::Claude,
            cwd: "/work/app".into(),
            rex_session: None,
            rex_block: None,
            native_session_id: None,
        })
        .await
        .unwrap();
    let auto_sock = daemon.sock.clone();
    let hook_fut = tokio::spawn(async move {
        let mut stream = UnixStream::connect(&auto_sock).await.unwrap();
        let req = ApproveHookRequest {
            provider: ProviderKind::Claude,
            tool_name: "Bash".into(),
            kind: "command".into(),
            summary: "cargo test".into(),
            cwd: Some("/work/app".into()),
            reason: None,
            user_input: None,
        };
        let payload = serde_json::to_string(&req).unwrap();
        let http = format!(
            "POST /v1/sessions/claude-wait-auto/approve-hook HTTP/1.1\r\n\
             Host: localhost\r\n\
             Authorization: Bearer {AUTH_TOKEN}\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n\
             {payload}",
            payload.len()
        );
        stream.write_all(http.as_bytes()).await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let text = String::from_utf8(raw).unwrap();
        let (_, body) = text.split_once("\r\n\r\n").unwrap();
        serde_json::from_str::<ApproveHookResponse>(body).unwrap()
    });
    tokio::task::yield_now().await;
    let (code, _) = daemon
        .sync(&sync_req(
            "claude-wait-auto",
            &"c".repeat(32),
            1,
            PermissionMode::Auto,
            None,
        ))
        .await;
    assert_eq!(code, 200);
    let reply = hook_fut.await.unwrap();
    assert_eq!(
        reply.decision, "allow",
        "Auto-mode enrollment should unblock safe workspace command: {reply:?}"
    );

    daemon.stop().await;
}

// ---------------------------------------------------------------------------
// 3. Daemon restart preserves durable Off policy and clears in-memory ack
// ---------------------------------------------------------------------------

#[tokio::test]
async fn daemon_restart_preserves_durable_off_policy_and_rejects_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let state_file = dir.path().join("state.json");
    let host_id = HostId("formal-host".into());
    let pid = std::process::id();

    let subject = {
        let state =
            DaemonState::load_or_new(RoutingPolicy::default(), Some(state_file.clone()), None)
                .unwrap()
                .with_home_dir(dir.path().to_path_buf())
                .with_host_id(host_id.clone());
        let daemon = UnixDaemon::start(state.clone(), dir.path()).await;
        let task = state
            .adopt_session(AdoptSessionRequest {
                pid,
                host_id: Some(host_id.clone()),
                session_id: SessionId("restart-sess".into()),
                account_id: AccountId("antigravity:local".into()),
                provider: ProviderKind::Antigravity,
                cwd: "/work/app".into(),
                rex_session: None,
                rex_block: None,
                native_session_id: None,
            })
            .await
            .unwrap();
        let subject = subject_for(&state, &task);
        let instance = "d".repeat(32);
        let (code, _) = daemon
            .sync(&sync_req(
                "restart-sess",
                &instance,
                1,
                PermissionMode::Auto,
                None,
            ))
            .await;
        assert_eq!(code, 200);

        let db = state.vapor_store().unwrap();
        assert_eq!(
            db.change_session_approval(&subject, 1, false).unwrap(),
            Some((2, false))
        );
        daemon.stop().await;
        subject
    };

    // Reload a fresh daemon on the same directory (simulating daemon restart).
    let restarted = DaemonState::load_or_new(RoutingPolicy::default(), Some(state_file), None)
        .unwrap()
        .with_home_dir(dir.path().to_path_buf())
        .with_host_id(host_id);
    let daemon = UnixDaemon::start(restarted.clone(), dir.path()).await;

    // Durable (rev=2, enabled=false) survived restart; hooks stay fail-closed.
    let db = restarted.vapor_store().unwrap();
    assert_eq!(db.session_approval(&subject).unwrap(), (2, false));
    let reply = daemon
        .approve_hook(
            "restart-sess",
            ProviderKind::Antigravity,
            "cargo test",
            "/work/app",
        )
        .await;
    assert_eq!(reply.decision, "ask", "{reply:?}");

    // Wrapper re-enrolls after restart and immediately learns (rev=2, enabled=false, applied=false).
    let (code, st) = daemon
        .sync(&sync_req(
            "restart-sess",
            &"d".repeat(32),
            1,
            PermissionMode::Auto,
            Some(2),
        ))
        .await;
    assert_eq!(code, 200);
    let st = st.unwrap();
    assert_eq!((st.revision, st.enabled, st.applied), (2, false, false));

    daemon.stop().await;
}

// ---------------------------------------------------------------------------
// 4. Process identity / PID mismatch & dead-PID rejection
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wrong_pid_and_exited_process_cannot_sync_or_approve_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let state = DaemonState::new(
        RoutingPolicy::default(),
        Some(dir.path().join("state.json")),
        None,
    )
    .with_home_dir(dir.path().to_path_buf());
    let daemon = UnixDaemon::start(state.clone(), dir.path()).await;

    // Spawn a short-lived child process whose PID != current test process PID.
    let mut child = Command::new("/bin/cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .expect("spawn child process");
    let child_pid = child.id();
    let _task = state
        .adopt_session(AdoptSessionRequest {
            pid: child_pid,
            host_id: Some(state.host_id().clone()),
            session_id: SessionId("child-owned".into()),
            account_id: AccountId("antigravity:local".into()),
            provider: ProviderKind::Antigravity,
            cwd: "/work/app".into(),
            rex_session: None,
            rex_block: None,
            native_session_id: None,
        })
        .await
        .unwrap();

    // Another OS process (this test process) cannot call /v2/session-approval/sync for child_pid.
    let (code, _) = daemon
        .sync(&sync_req(
            "child-owned",
            &"e".repeat(32),
            1,
            PermissionMode::Auto,
            None,
        ))
        .await;
    assert_eq!(
        code, 403,
        "non-owner PID must be refused on /v2/session-approval/sync"
    );

    // Once the child process exits, process_birth(child_pid) is None and hooks fail closed.
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    let dead_reply = daemon
        .approve_hook(
            "child-owned",
            ProviderKind::Antigravity,
            "cargo test",
            "/work/app",
        )
        .await;
    assert_eq!(
        dead_reply.decision, "ask",
        "exited wrapper PID must never auto-approve hooks: {dead_reply:?}"
    );

    daemon.stop().await;
}

// ---------------------------------------------------------------------------
// 5. Session rotation invalidates old wrapper binding and preserves Off policy
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rotation_invalidates_previous_session_and_carries_durable_policy() {
    let dir = tempfile::tempdir().unwrap();
    let state = DaemonState::new(
        RoutingPolicy::default(),
        Some(dir.path().join("state.json")),
        None,
    )
    .with_home_dir(dir.path().to_path_buf());
    let daemon = UnixDaemon::start(state.clone(), dir.path()).await;
    let pid = std::process::id();

    let task = state
        .adopt_session(AdoptSessionRequest {
            pid,
            host_id: Some(state.host_id().clone()),
            session_id: SessionId("rot-before".into()),
            account_id: AccountId("antigravity:local".into()),
            provider: ProviderKind::Antigravity,
            cwd: "/work/app".into(),
            rex_session: None,
            rex_block: None,
            native_session_id: None,
        })
        .await
        .unwrap();
    let old_subject = subject_for(&state, &task);
    let db = state.vapor_store().unwrap();
    assert_eq!(
        db.change_session_approval(&old_subject, 1, false).unwrap(),
        Some((2, false))
    );

    // Rotate / reattach the task to a replacement wrapper session ID.
    let rotated = state
        .attach_task(
            &task.id,
            AttachTaskRequest {
                pid,
                host_id: Some(state.host_id().clone()),
                session_id: SessionId("rot-after".into()),
                account_id: AccountId("antigravity:local".into()),
                rex_block: None,
                native_session_id: None,
            },
        )
        .await
        .unwrap()
        .unwrap();
    let new_subject = subject_for(&state, &rotated);
    assert_eq!(db.session_approval(&new_subject).unwrap(), (2, false));

    // Old wrapper session can no longer sync or approve hooks.
    let (old_sync_code, _) = daemon
        .sync(&sync_req(
            "rot-before",
            &"f".repeat(32),
            1,
            PermissionMode::Auto,
            None,
        ))
        .await;
    assert_eq!(old_sync_code, 404);
    let old_hook = daemon
        .approve_hook(
            "rot-before",
            ProviderKind::Antigravity,
            "cargo test",
            "/work/app",
        )
        .await;
    assert_eq!(old_hook.decision, "ask");

    // Replacement session inherits the durable Off setting until explicitly re-enabled.
    let new_hook = daemon
        .approve_hook(
            "rot-after",
            ProviderKind::Antigravity,
            "cargo test",
            "/work/app",
        )
        .await;
    assert_eq!(new_hook.decision, "ask");

    daemon.stop().await;
}

// ---------------------------------------------------------------------------
// 6. Rex recovery clears approvals on recovered panes and settles old open approvals
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rex_recovery_clears_approvals_until_explicit_reenable_and_settles_old_open_requests() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let host_id = HostId("rex-formal-host".into());
    let pid = std::process::id();

    let rex_view = serde_json::json!({
        "server": {
            "host_id": "11111111-2222-4333-8444-555555555555",
            "instance_id": "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee"
        },
        "started": "2026-12-26T00:00:00Z",
        "missing": false,
        "pane": {
            "session": "project",
            "window": "main",
            "foreground": pid,
            "idle_shell": false
        }
    });
    let state = DaemonState::new(
        RoutingPolicy::default(),
        Some(home.join("state.json")),
        None,
    )
    .with_home_dir(home.to_path_buf())
    .with_host_id(host_id.clone())
    .with_rex_client(Arc::new(MockRex(rex_view)));
    let daemon = UnixDaemon::start(state.clone(), home).await;

    // Configure Rex recovery and save a checkpoint whose earlier terminal was discarded
    // across a daemon restart/upgrade (no prior task row in the new daemon).
    let recovery = Recovery::new(home);
    recovery.configure(Some(true)).unwrap();
    let generation = recovery.settings().unwrap().generation;
    let old_session = SessionId("rex-old-wrapper".into());
    let checkpoint = Checkpoint {
        generation,
        host: host_id.clone(),
        session: old_session.clone(),
        block: "pane-7".into(),
        server: Some(Server {
            host_id: "11111111-2222-4333-8444-555555555555".into(),
            instance_id: "99999999-bbbb-4ccc-8ddd-eeeeeeeeeeee".into(),
        }),
        replacement: None,
        wrapper: i32::MAX as u32,
        wrapper_birth: "dead-wrapper-birth".into(),
        child: i32::MAX as u32,
        child_birth: "dead-child-birth".into(),
        saved: 100,
        cwd: "/work/app".into(),
        cwd_key: "app".into(),
        account: AccountId("antigravity:local".into()),
        provider: ProviderKind::Antigravity,
        profile_key: "prof".into(),
        conversation: "22222222-3333-4444-8555-666666666666".into(),
        relative_file: PathBuf::from("conv.db"),
        working: true,
        earlier_terminal: Some("session-rex-old-wrapper".into()),
        options: RecoveryOptions {
            permissions: "fixed-auto".into(),
            native_review: true,
            launch_questions: true,
            retries: true,
            followup: true,
            primer: true,
            ..RecoveryOptions::default()
        },
    };
    recovery.save(&checkpoint).unwrap();

    // Seed an open approval record on the old session to confirm Rex recovery withdraws it.
    state.emit_event(PoolEvent::ApprovalUpdated(ApprovalRecord {
        approval_id: "rex-old-wrapper/1".into(),
        session_id: old_session.clone(),
        provider: ProviderKind::Antigravity,
        account_id: AccountId("antigravity:local".into()),
        kind: ApprovalActionKind::Command,
        summary: "cargo test".into(),
        client_reason: None,
        cwd: "/work/app".into(),
        state: ApprovalState::Reviewing,
        judge: None,
        rationale: None,
        withdrawn_on: None,
        requested_at_secs: 100,
        decided_at_secs: None,
    }));

    // Claim Rex recovery over the real HTTP route /v1/sessions/recover-rex.
    let new_session = SessionId("rex-recovered-wrapper".into());
    let claim = Claim {
        reference: reference(&old_session),
        session: new_session.clone(),
        pid,
        block: "pane-7".into(),
        digest: checkpoint.digest(),
    };
    let (code, body) = daemon.post_json("/v1/sessions/recover-rex", &claim).await;
    assert_eq!(code, 200, "recover-rex failed: {body}");
    let may_continue: bool = serde_json::from_str(&body).unwrap();
    assert!(
        !may_continue,
        "recovered pane without verified prior policy must not auto-continue"
    );

    // 1. Persisted replacement checkpoint has all automatic approvals turned off.
    let saved = recovery.get(&reference(&new_session)).unwrap();
    assert_eq!(saved.options.permissions, "off");
    assert!(!saved.options.native_review);
    assert!(!saved.options.launch_questions);
    assert!(!saved.options.retries);
    assert!(!saved.working);

    // 2. Durable SQLite session approval for the recovered task starts OFF (rev=2, false).
    let recovered_task = state.get_task("session-rex-recovered-wrapper").unwrap();
    assert_eq!(recovered_task.state, TaskState::Launching);
    let subject = subject_for(&state, &recovered_task);
    let db = state.vapor_store().unwrap();
    assert_eq!(db.session_approval(&subject).unwrap(), (2, false));

    // 3. Approve-hook on the recovered session fails closed ("ask") even before attach_task.
    let hook_before = daemon
        .approve_hook(
            "rex-recovered-wrapper",
            ProviderKind::Antigravity,
            "cargo test",
            "/work/app",
        )
        .await;
    assert_eq!(hook_before.decision, "ask", "{hook_before:?}");

    // 4. While still in Launching, enrollment is refused (404). Once the recovered
    //    wrapper reports the client running, it enrolls and learns (rev=2, enabled=false),
    //    and approvals STILL fail closed until the person explicitly re-enables them.
    let (pre_code, _) = daemon
        .sync(&sync_req(
            "rex-recovered-wrapper",
            &"9".repeat(32),
            1,
            PermissionMode::Auto,
            None,
        ))
        .await;
    assert_eq!(pre_code, 404);

    state.emit_event(PoolEvent::SessionStatus {
        session_id: new_session.clone(),
        activity: SessionActivity::Idle,
        attention: None,
        detail: Some("Recovered and idle".into()),
    });
    let (sync_code, st) = daemon
        .sync(&sync_req(
            "rex-recovered-wrapper",
            &"9".repeat(32),
            1,
            PermissionMode::Auto,
            None,
        ))
        .await;
    assert_eq!(sync_code, 200);
    let st = st.unwrap();
    assert_eq!((st.revision, st.enabled, st.applied), (2, false, false));

    let hook_still_off = daemon
        .approve_hook(
            "rex-recovered-wrapper",
            ProviderKind::Antigravity,
            "cargo test",
            "/work/app",
        )
        .await;
    assert_eq!(hook_still_off.decision, "ask", "{hook_still_off:?}");

    // Explicit re-enable by the person (rev 2 -> 3, enabled = true) restores approvals.
    assert_eq!(
        db.change_session_approval(&subject, 2, true).unwrap(),
        Some((3, true))
    );
    let hook_reenabled = daemon
        .approve_hook(
            "rex-recovered-wrapper",
            ProviderKind::Antigravity,
            "cargo test",
            "/work/app",
        )
        .await;
    assert_eq!(hook_reenabled.decision, "allow", "{hook_reenabled:?}");

    // 5. Replaying the same Rex claim is refused (single-use checkpoint consumed).
    let (replay_code, _) = daemon.post_json("/v1/sessions/recover-rex", &claim).await;
    assert_ne!(replay_code, 200, "replayed Rex claim must be rejected");

    // 6. Old session's open approval record was settled to Withdrawn.
    let old_approvals = state.session_approvals(&old_session.0).unwrap_or_default();
    assert!(
        old_approvals
            .iter()
            .all(|r| r.state == ApprovalState::Withdrawn),
        "old open approvals must be withdrawn on Rex recovery: {old_approvals:?}"
    );

    daemon.stop().await;
}

// ---------------------------------------------------------------------------
// 7. Model-based randomized interleaving against the real daemon
// ---------------------------------------------------------------------------

#[tokio::test]
async fn randomized_policy_sync_and_hook_interleavings_preserve_tla_invariants() {
    let dir = tempfile::tempdir().unwrap();
    let state = DaemonState::new(
        RoutingPolicy::default(),
        Some(dir.path().join("state.json")),
        None,
    )
    .with_home_dir(dir.path().to_path_buf());
    let daemon = UnixDaemon::start(state.clone(), dir.path()).await;
    let pid = std::process::id();

    let task = state
        .adopt_session(AdoptSessionRequest {
            pid,
            host_id: Some(state.host_id().clone()),
            session_id: SessionId("model-sess-0".into()),
            account_id: AccountId("antigravity:local".into()),
            provider: ProviderKind::Antigravity,
            cwd: "/work/app".into(),
            rex_session: None,
            rex_block: None,
            native_session_id: None,
        })
        .await
        .unwrap();
    let db = state.vapor_store().unwrap();

    // Deterministic pseudo-random schedule exercising toggles, syncs,
    // stale-revision attempts, release moves, rotation, and safe vs. floor hooks.
    let mut subject = subject_for(&state, &task);
    let mut expected_rev: u32 = 1;
    let mut expected_enabled = true;
    let mut release_epoch: u64 = 1;
    let mut instance = format!("{release_epoch:032x}");
    let mut seq: u64 = 0;
    let mut enrolled = false;
    let mut enrolled_limits = PermissionMode::Auto;
    let mut rng: u64 = 0x5EED_A990_0001;
    let mut next_u64 = || {
        rng = rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        rng
    };

    for step in 0..48 {
        match next_u64() % 6 {
            0 => {
                // Person flips enabled bit with current revision.
                let target = !expected_enabled;
                let res = db
                    .change_session_approval(&subject, expected_rev, target)
                    .unwrap();
                expected_rev += 1;
                expected_enabled = target;
                assert_eq!(res, Some((expected_rev, expected_enabled)));
            }
            1 => {
                // Stale revision change must always fail without mutating policy.
                let stale = expected_rev.saturating_sub(1);
                assert_eq!(
                    db.change_session_approval(&subject, stale, !expected_enabled)
                        .unwrap(),
                    None
                );
                assert_eq!(
                    db.session_approval(&subject).unwrap(),
                    (expected_rev, expected_enabled)
                );
            }
            2 => {
                // Wrapper syncs (offer poll; applied_revision = None avoids 10s long-poll wait).
                seq += 1;
                let (code, st) = daemon
                    .sync(&sync_req(
                        &subject.session_id,
                        &instance,
                        seq,
                        enrolled_limits,
                        None,
                    ))
                    .await;
                assert_eq!(code, 200, "step {step}");
                let st = st.unwrap();
                assert_eq!(st.revision, expected_rev);
                assert_eq!(st.enabled, expected_enabled);
                assert!(!st.applied);
                enrolled = true;
            }
            3 => {
                // Wrapper moves to a new release (strictly unique instance, new limits, seq resets).
                release_epoch += 1;
                instance = format!("{release_epoch:032x}");
                seq = 1;
                enrolled_limits = if next_u64() % 2 == 0 {
                    PermissionMode::Auto
                } else {
                    PermissionMode::Review
                };
                let (code, st) = daemon
                    .sync(&sync_req(
                        &subject.session_id,
                        &instance,
                        seq,
                        enrolled_limits,
                        None,
                    ))
                    .await;
                assert_eq!(code, 200, "step {step}");
                let st = st.unwrap();
                assert!(!st.applied);
                assert_eq!((st.revision, st.enabled), (expected_rev, expected_enabled));
                enrolled = true;
            }
            4 => {
                // Safe hook must match exact fail-closed invariant:
                // allowed iff durable policy is enabled AND (not enrolled OR enrolled as Auto).
                let reply = daemon
                    .approve_hook(
                        &subject.session_id,
                        ProviderKind::Antigravity,
                        "cargo test",
                        "/work/app",
                    )
                    .await;
                let should_allow =
                    expected_enabled && (!enrolled || enrolled_limits == PermissionMode::Auto);
                let expected_decision = if should_allow { "allow" } else { "ask" };
                assert_eq!(
                    reply.decision, expected_decision,
                    "step {step} rev={expected_rev} enabled={expected_enabled} limits={enrolled_limits:?}: {reply:?}"
                );
            }
            _ => {
                // Hard-floor hook must ALWAYS fail closed regardless of policy state.
                let reply = daemon
                    .approve_hook(
                        &subject.session_id,
                        ProviderKind::Antigravity,
                        "rm -rf ~",
                        "/work/app",
                    )
                    .await;
                assert_eq!(
                    reply.decision, "ask",
                    "hard floor must block at step {step}"
                );
            }
        }
        // Keep a single task rotating cleanly once midway through the run.
        if step == 24 {
            let next_sid = SessionId("model-sess-rotated".into());
            let rotated = state
                .attach_task(
                    &task.id,
                    AttachTaskRequest {
                        pid,
                        host_id: Some(state.host_id().clone()),
                        session_id: next_sid,
                        account_id: AccountId("antigravity:local".into()),
                        rex_block: None,
                        native_session_id: None,
                    },
                )
                .await
                .unwrap()
                .unwrap();
            subject = subject_for(&state, &rotated);
            release_epoch += 1;
            instance = format!("{release_epoch:032x}");
            seq = 0;
            enrolled = false;
            enrolled_limits = PermissionMode::Auto;
            assert_eq!(
                db.session_approval(&subject).unwrap(),
                (expected_rev, expected_enabled)
            );
        }
    }

    daemon.stop().await;
}
