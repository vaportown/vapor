// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Integration tests for `vapord` HTTP/1.1, WebSocket, persistence, reaper, and reset hook.

#[cfg(unix)]
mod support;

mod event_log;
mod landings;
mod long_run;
mod notifications;
mod reports;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use vapor_core::RoutingPolicy;
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, AcquireLeaseRequest, AdoptSessionRequest,
    ApprovalState, AttachTaskRequest, AttentionKind, BasisPoints, ClaimResetResponse,
    ClaimResetStatus, EmitEventRequest, FocusTaskResponse, HandoffReceipt, HostId,
    ImportAccountsResponse, Lease, LeaseToken, ModelTier, PoolEvent, PoolSnapshot, ProjectInfo,
    ProviderKind, QuotaWindow, RemoveAccountConflict, RemoveAccountResponse, SessionActivity,
    SessionId, SwapEpoch, TaskAttention, TaskOrigin, TaskRecord, TaskState, UsageSnapshot,
};
use vapord::http::{
    HealthResponse, ReleaseLeaseRequest, ReleaseLeaseResponse, RenewLeaseRequest,
    RenewLeaseResponse, serve_tcp,
};
use vapord::rex_client::RexClient;
use vapord::state::{DaemonState, FocusError, TaskControlError};

// macOS can delay a burst of freshly spawned shell fixtures beyond the production
// routing deadline. Limit independent process fixtures, keeping each case's own
// concurrent requests, deadlines, process groups, and receipts intact.
#[cfg(target_os = "macos")]
static NATIVE_FIXTURES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);

fn unique_temp_dir(label: &str) -> support::TempDir {
    support::TempDir::new(&format!("vapord-test-{label}"))
}

fn make_account(id: &str, provider: ProviderKind) -> AccountRecord {
    AccountRecord {
        facets: Default::default(),
        id: AccountId(id.to_string()),
        label: id.to_string(),
        provider,
        host_id: None,
        pinned_host: None,
        config_dir: None,
        readiness: AccountReadiness::Ready,
        usage: None,
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: true,
    }
}

async fn spawn_test_server(state: DaemonState) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    state.set_local_token("person".into());
    let handle = tokio::spawn(async move {
        let _ = serve_tcp(listener, state).await;
    });
    (addr, handle)
}

/// Minimal raw HTTP/1.1 client over `TcpStream` (no `reqwest` dependency needed), which sends
/// the person's token.
async fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.expect("connect to vapord");
    let payload = body.unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Authorization: Bearer person\r\n\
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
    let status_line = head.lines().next().expect("status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code token")
        .parse()
        .expect("numeric status code");
    (status, body_part.to_string())
}

/// Reads one unmasked server-to-client WebSocket text frame from a raw stream.
async fn read_ws_text_frame(stream: &mut TcpStream) -> String {
    let mut hdr = [0u8; 2];
    stream.read_exact(&mut hdr).await.expect("read ws header");
    let opcode = hdr[0] & 0x0f;
    assert_eq!(opcode, 0x1, "expected text frame opcode 1, got {opcode}");
    assert_eq!(hdr[1] & 0x80, 0, "server frames must not be masked");

    let len_byte = hdr[1] & 0x7f;
    let payload_len: usize = match len_byte {
        0..=125 => usize::from(len_byte),
        126 => {
            let mut ext = [0u8; 2];
            stream.read_exact(&mut ext).await.expect("read 16-bit len");
            usize::from(u16::from_be_bytes(ext))
        }
        127 => {
            let mut ext = [0u8; 8];
            stream.read_exact(&mut ext).await.expect("read 64-bit len");
            usize::try_from(u64::from_be_bytes(ext)).expect("payload len fits usize")
        }
        _ => unreachable!(),
    };

    let mut payload = vec![0u8; payload_len];
    stream
        .read_exact(&mut payload)
        .await
        .expect("read ws payload");
    String::from_utf8(payload).expect("valid utf8 ws payload")
}

#[tokio::test]
async fn full_http_api_lifecycle() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let (addr, handle) = spawn_test_server(state).await;

    // 1. Health check
    let (status, body) = http_request(addr, "GET", "/v1/health", None).await;
    assert_eq!(status, 200);
    let health: HealthResponse = serde_json::from_str(&body).expect("parse health");
    assert_eq!(health.status, "ok");
    assert_eq!(health.version, env!("CARGO_PKG_VERSION"));

    // 2. Upsert accounts
    let acc1 = make_account("claude-a", ProviderKind::Claude);
    let acc2 = make_account("codex-a", ProviderKind::Codex);
    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/accounts",
        Some(&serde_json::to_string(&acc1).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let stored1: AccountRecord = serde_json::from_str(&body).expect("parse stored account");
    assert_eq!(stored1.id, AccountId("claude-a".into()));

    let (status, _) = http_request(
        addr,
        "POST",
        "/v1/accounts",
        Some(&serde_json::to_string(&acc2).unwrap()),
    )
    .await;
    assert_eq!(status, 200);

    // 3. Snapshot lists both accounts and 0 leases
    let (status, body) = http_request(addr, "GET", "/v1/snapshot", None).await;
    assert_eq!(status, 200);
    let snap: PoolSnapshot = serde_json::from_str(&body).expect("parse snapshot");
    assert_eq!(snap.accounts.len(), 2);
    assert!(snap.leases.is_empty());

    // 4. Acquire lease
    let req = AcquireLeaseRequest {
        session_id: SessionId("sess-1".into()),
        host_id: HostId("rex-home".into()),
        provider: ProviderKind::Claude,
        tier: ModelTier::Frontier,
        exclude_accounts: vec![],
        allow_model_fallback: true,
        allow_cross_provider: true,
        has_queued_images: false,
        ttl_secs: 60,
    };
    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/leases/acquire",
        Some(&serde_json::to_string(&req).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let lease: Option<Lease> = serde_json::from_str(&body).expect("parse lease");
    let lease = lease.expect("expected acquired lease");
    assert_eq!(lease.account_id, AccountId("claude-a".into()));
    assert_eq!(lease.token, LeaseToken(1));

    // 5. Renew lease (valid & invalid token)
    let renew_req = RenewLeaseRequest {
        token: lease.token,
        ttl_secs: 120,
    };
    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/leases/renew",
        Some(&serde_json::to_string(&renew_req).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let renew_resp: RenewLeaseResponse = serde_json::from_str(&body).expect("parse renew");
    assert!(renew_resp.renewed);

    let bad_renew = RenewLeaseRequest {
        token: LeaseToken(999),
        ttl_secs: 60,
    };
    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/leases/renew",
        Some(&serde_json::to_string(&bad_renew).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let bad_resp: RenewLeaseResponse = serde_json::from_str(&body).expect("parse bad renew");
    assert!(!bad_resp.renewed);

    // 6. Commit handoff receipt
    let receipt = HandoffReceipt {
        session_id: SessionId("sess-1".into()),
        swap_epoch: SwapEpoch(1),
        from_account: AccountId("claude-a".into()),
        to_account: AccountId("codex-a".into()),
        to_provider: ProviderKind::Codex,
        committed_at_secs: DaemonState::now_secs(),
        reason: None,
    };
    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/handoffs",
        Some(&serde_json::to_string(&receipt).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let returned: HandoffReceipt = serde_json::from_str(&body).expect("parse handoff");
    assert_eq!(returned, receipt);

    // 7. Release lease (first succeeds, second returns false)
    let release_req = ReleaseLeaseRequest { token: lease.token };
    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/leases/release",
        Some(&serde_json::to_string(&release_req).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let rel_resp: ReleaseLeaseResponse = serde_json::from_str(&body).expect("parse release");
    assert!(rel_resp.released);

    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/leases/release",
        Some(&serde_json::to_string(&release_req).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let rel_resp2: ReleaseLeaseResponse = serde_json::from_str(&body).expect("parse release 2");
    assert!(!rel_resp2.released);

    // Snapshot now shows 0 active leases and 0 active_sessions on claude-a.
    let (status, body) = http_request(addr, "GET", "/v1/snapshot", None).await;
    assert_eq!(status, 200);
    let snap: PoolSnapshot = serde_json::from_str(&body).expect("parse final snapshot");
    assert!(snap.leases.is_empty());
    let claude = snap
        .accounts
        .iter()
        .find(|a| a.id == AccountId("claude-a".into()))
        .unwrap();
    assert_eq!(claude.active_sessions, 0);

    handle.abort();
}

#[tokio::test]
async fn state_persistence_round_trip() {
    let dir = unique_temp_dir("persist");
    let state_path = dir.join("pool.json");

    {
        let state =
            DaemonState::load_or_new(RoutingPolicy::default(), Some(state_path.clone()), None)
                .expect("init empty state");
        let (addr, handle) = spawn_test_server(state).await;

        let acc = make_account("claude-persist", ProviderKind::Claude);
        let (status, _) = http_request(
            addr,
            "POST",
            "/v1/accounts",
            Some(&serde_json::to_string(&acc).unwrap()),
        )
        .await;
        assert_eq!(status, 200);

        handle.abort();
    }

    // Verify pool.json exists and no leftover temp files remain.
    assert!(state_path.exists());
    let entries: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(entries.iter().any(|file| file == "vapor.db"));
    assert!(
        entries.iter().all(|file| matches!(
            file.as_str(),
            "pool.json" | "vapor.db" | "vapor.db-shm" | "vapor.db-wal"
        )),
        "unexpected state files: {entries:?}"
    );

    // Reload a fresh DaemonState from pool.json and verify account is restored.
    let reloaded =
        DaemonState::load_or_new(RoutingPolicy::default(), Some(state_path.clone()), None)
            .expect("reload state");
    let snap = reloaded.snapshot().await;
    assert_eq!(snap.accounts.len(), 1);
    assert_eq!(snap.accounts[0].id, AccountId("claude-persist".into()));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn websocket_pushes_initial_snapshot_and_live_events() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let (addr, handle) = spawn_test_server(state).await;

    // Upgrade a raw TcpStream to WebSocket at /v1/events.
    let mut ws = TcpStream::connect(addr).await.expect("connect ws");
    let upgrade_req = format!(
        "GET /v1/events HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    );
    ws.write_all(upgrade_req.as_bytes())
        .await
        .expect("write ws upgrade");

    // Read HTTP 101 response headers byte-by-byte until \r\n\r\n so we don't over-read WS frames.
    let mut header_buf = Vec::new();
    let mut byte = [0u8; 1];
    while !header_buf.ends_with(b"\r\n\r\n") {
        ws.read_exact(&mut byte).await.expect("read ws header byte");
        header_buf.push(byte[0]);
    }
    let header_str = String::from_utf8(header_buf).expect("utf8 ws upgrade response");
    assert!(
        header_str.starts_with("HTTP/1.1 101"),
        "expected 101 Switching Protocols, got: {header_str}"
    );

    // 1. Initial event must be PoolEvent::Snapshot.
    let first = tokio::time::timeout(Duration::from_secs(2), read_ws_text_frame(&mut ws))
        .await
        .expect("initial snapshot frame");
    let ev1: PoolEvent = serde_json::from_str(&first).expect("parse initial event");
    assert!(matches!(ev1, PoolEvent::Snapshot(s) if s.accounts.is_empty()));

    // 2. Upsert an account over HTTP -> WS receives PoolEvent::AccountUpdated.
    let acc = make_account("ws-acc", ProviderKind::Claude);
    let (status, _) = http_request(
        addr,
        "POST",
        "/v1/accounts",
        Some(&serde_json::to_string(&acc).unwrap()),
    )
    .await;
    assert_eq!(status, 200);

    let second = tokio::time::timeout(Duration::from_secs(2), read_ws_text_frame(&mut ws))
        .await
        .expect("account updated frame");
    let ev2: PoolEvent = serde_json::from_str(&second).expect("parse account updated");
    assert!(matches!(ev2, PoolEvent::AccountUpdated(a) if a.id == AccountId("ws-acc".into())));

    // 3. Acquire a lease -> WS receives PoolEvent::LeaseAcquired.
    let req = AcquireLeaseRequest {
        session_id: SessionId("ws-sess".into()),
        host_id: HostId("rex-1".into()),
        provider: ProviderKind::Claude,
        tier: ModelTier::Frontier,
        exclude_accounts: vec![],
        allow_model_fallback: true,
        allow_cross_provider: true,
        has_queued_images: false,
        ttl_secs: 30,
    };
    let (status, _) = http_request(
        addr,
        "POST",
        "/v1/leases/acquire",
        Some(&serde_json::to_string(&req).unwrap()),
    )
    .await;
    assert_eq!(status, 200);

    let third = tokio::time::timeout(Duration::from_secs(2), read_ws_text_frame(&mut ws))
        .await
        .expect("lease acquired frame");
    let ev3: PoolEvent = serde_json::from_str(&third).expect("parse lease acquired");
    assert!(
        matches!(ev3, PoolEvent::LeaseAcquired(l) if l.session_id == SessionId("ws-sess".into()))
    );

    // 4. An event that a wrapper posts reaches the WebSocket unchanged.
    let ended = EmitEventRequest {
        event: PoolEvent::SessionEnded {
            session_id: SessionId("sess-42".into()),
            account_id: AccountId("claude:work".into()),
            provider: ProviderKind::Claude,
            cwd: "/tmp/demo".to_string(),
            exit_code: 0,
            transcript_path: Some("/tmp/demo/transcript.jsonl".to_string()),
            duration_secs: 120,
        },
    };
    let (status, _) = http_request(
        addr,
        "POST",
        "/v1/events/emit",
        Some(&serde_json::to_string(&ended).unwrap()),
    )
    .await;
    assert_eq!(status, 204);
    let received = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let frame = read_ws_text_frame(&mut ws).await;
            let event: PoolEvent = serde_json::from_str(&frame).expect("parse event");
            if matches!(event, PoolEvent::SessionEnded { .. }) {
                return event;
            }
        }
    })
    .await
    .expect("session ended frame");
    assert_eq!(received, ended.event);

    handle.abort();
}

#[tokio::test]
async fn reaper_expires_stale_leases_and_reset_hook_runs() {
    #[cfg(target_os = "macos")]
    let _slot = NATIVE_FIXTURES.acquire().await.unwrap();
    let dir = unique_temp_dir("reaper-hook");
    let hook_out = dir.join("hook.out");
    let hook_cmd = format!(
        "printf '%s|%s|%s' \"$VAPOR_ACCOUNT_ID\" \"$VAPOR_PROVIDER\" \"$VAPOR_CLAIM_URL\" > \"{}\"",
        hook_out.display()
    );

    let state = DaemonState::new(RoutingPolicy::default(), None, Some(hook_cmd));
    let mut rx = state.subscribe();
    let reaper = state.spawn_reaper(Duration::from_millis(50));

    // Upsert an account with earned_reset_available = true.
    let mut acc = make_account("claude-reset", ProviderKind::Claude);
    acc.usage = Some(UsageSnapshot {
        observed_at_secs: DaemonState::now_secs(),
        five_hour: None,
        weekly: None,
        groups: vec![],
        earned_reset_available: true,
    });
    state.upsert_account(acc).await.expect("upsert");

    // Expect AccountUpdated followed by ResetEligible.
    let ev1 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev1, PoolEvent::AccountUpdated(_)));
    let ev2 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev2,
        PoolEvent::ResetEligible {
            ref account_id,
            provider: ProviderKind::Claude,
            ..
        } if account_id == &AccountId("claude-reset".into())
    ));

    // Wait briefly for the async reset hook process to write its output file.
    let mut hook_content = None;
    for _ in 0..40 {
        if let Ok(content) = std::fs::read_to_string(&hook_out)
            && !content.is_empty()
        {
            hook_content = Some(content);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(hook_content.as_deref(), Some("claude-reset|claude|"));

    // Acquire a lease with ttl_secs = 0 so it is immediately stale and reaped by the background reaper.
    let req = AcquireLeaseRequest {
        session_id: SessionId("ephemeral-sess".into()),
        host_id: HostId("rex-1".into()),
        provider: ProviderKind::Claude,
        tier: ModelTier::Standard,
        exclude_accounts: vec![],
        allow_model_fallback: true,
        allow_cross_provider: true,
        has_queued_images: false,
        ttl_secs: 0,
    };
    let lease = state
        .acquire_lease(req)
        .await
        .expect("acquire")
        .expect("lease");

    let ev3 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev3, PoolEvent::LeaseAcquired(l) if l.token == lease.token));

    let ev4 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev4,
        PoolEvent::LeaseReleased { token, ref session_id }
            if token == lease.token && session_id == &SessionId("ephemeral-sess".into())
    ));

    let snap = state.snapshot().await;
    assert!(snap.leases.is_empty());

    reaper.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn unix_socket_serves_health_endpoint() {
    use tokio::net::{UnixListener, UnixStream};
    use vapord::http::serve_unix;

    let dir = unique_temp_dir("uds");
    let sock_path = dir.join("vapord.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind uds");

    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let handle = tokio::spawn(async move {
        let _ = serve_unix(listener, state).await;
    });

    let mut stream = UnixStream::connect(&sock_path).await.expect("connect uds");
    stream
        .write_all(b"GET /v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .expect("write uds req");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read uds resp");
    let resp = String::from_utf8(buf).expect("utf8 uds resp");
    assert!(resp.starts_with("HTTP/1.1 200"));
    let (_, body) = resp.split_once("\r\n\r\n").unwrap();
    let health: HealthResponse = serde_json::from_str(body).expect("parse uds health");
    assert_eq!(health.status, "ok");

    handle.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

// Import and submitted reset claims can both start native usage probes. Give these API
// tests a private environment, including the background work that outlives the response.
#[cfg(unix)]
fn account_fixture_home(test: &str) -> Option<PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    const FIXTURE: &str = "VAPOR_TEST_ACCOUNT_API_HOME";
    const PREFIX: &str = "vapord-account-api-";
    const MARKER: &str = ".fixture-owner";
    let temp_root = std::env::temp_dir().canonicalize().unwrap();
    if let Some(path) = std::env::var_os(FIXTURE) {
        let path = PathBuf::from(path);
        assert!(
            path.parent() == Some(temp_root.as_path())
                && path
                    .file_name()
                    .is_some_and(|name| name.as_encoded_bytes().starts_with(PREFIX.as_bytes()))
                && std::env::var_os("HOME").as_deref() == Some(path.as_os_str())
                && path
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_dir() && m.permissions().mode() & 0o077 == 0)
                && path
                    .join(MARKER)
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o077 == 0)
                && std::fs::read_to_string(path.join(MARKER)).is_ok_and(|owner| owner == test),
            "account fixture requires the parent-created private test home"
        );
        return Some(path);
    }
    let home = tempfile::Builder::new()
        .prefix(PREFIX)
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(&temp_root)
        .unwrap();
    std::fs::File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(home.path().join(MARKER))
        .unwrap()
        .write_all(test.as_bytes())
        .unwrap();
    let claude = home.path().join("fixture-claude");
    vapor_test_support::write_executable(
        &claude,
        r#"#!/bin/sh
case "$*" in
  "auth status --json")
    [ "${CLAUDE_CONFIG_DIR:-$HOME/.claude}" = "$HOME/.claude" ] || exit 1
    : > "$HOME/fixture-status-read"
    echo '{"loggedIn":true}' ;;
  *"-p /usage")
    [ -z "$CLAUDE_CONFIG_DIR" ] || exit 1
    echo '{"type":"result","num_turns":0,"total_cost_usd":0,"result":"Current session: 25% used · resets 3pm (UTC)"}' ;;
  *) exit 1 ;;
esac
"#,
        0o700,
    );
    // A test left out of the timed run is ignored, so the child names ignored tests too;
    // the count below proves the test ran there rather than being filtered out.
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--include-ignored", "--nocapture"])
        .env_clear()
        .env("HOME", home.path())
        .env("TMPDIR", &temp_root)
        .env("PATH", "/usr/bin:/bin")
        .env("VAPOR_CLAUDE_BIN", claude)
        .env("VAPOR_CODEX_BIN", home.path().join("unavailable-codex"))
        .env(FIXTURE, home.path())
        .stderr(std::process::Stdio::inherit())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed;"),
        "{test} failed in the isolated account fixture\n{stdout}"
    );
    None
}

#[cfg(unix)]
#[test]
#[ignore = "after the timed run: re-runs this binary as a child (see long_run)"]
fn account_fixture_rejects_an_external_home_before_writing() {
    use std::os::unix::fs::PermissionsExt;
    let temp_root = std::env::temp_dir().canonicalize().unwrap();
    let home = tempfile::Builder::new()
        .prefix("vapord-account-api-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(&temp_root)
        .unwrap();
    let claude = home.path().join(".claude.json");
    let codex = home.path().join(".codex/auth.json");
    std::fs::create_dir(codex.parent().unwrap()).unwrap();
    for file in [&claude, &codex] {
        std::fs::write(file, "existing fixture data").unwrap();
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "import_accounts_is_insert_only_and_preserves_existing_state",
            "--include-ignored",
        ])
        .env_clear()
        .env("PATH", home.path())
        .env("TMPDIR", &temp_root)
        .env("HOME", home.path())
        .env("VAPOR_TEST_ACCOUNT_API_HOME", home.path())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("parent-created private test home"));
    for file in [&claude, &codex] {
        assert_eq!(
            std::fs::read_to_string(file).unwrap(),
            "existing fixture data"
        );
    }
}

#[tokio::test]
#[ignore = "after the timed run: re-runs this binary as a child (see long_run)"]
async fn import_accounts_is_insert_only_and_preserves_existing_state() {
    #[cfg(target_os = "macos")]
    let _slot = NATIVE_FIXTURES.acquire().await.unwrap();
    #[cfg(unix)]
    let Some(home) =
        account_fixture_home("import_accounts_is_insert_only_and_preserves_existing_state")
    else {
        return;
    };
    #[cfg(not(unix))]
    let home = unique_temp_dir("import-home");
    let state_path = home.join("state/pool.json");

    let claude_dir = home.join(".claude");
    std::fs::create_dir_all(&claude_dir).unwrap();
    use std::io::Write;
    std::fs::File::create_new(home.join(".claude.json"))
        .unwrap()
        .write_all(br#"{"oauthAccount":{"emailAddress":"dev@example.com"}}"#)
        .unwrap();

    let codex_dir = home.join(".codex");
    std::fs::create_dir_all(&codex_dir).unwrap();
    std::fs::File::create_new(codex_dir.join("auth.json"))
        .unwrap()
        .write_all(br#"{"email":"codex@example.com"}"#)
        .unwrap();

    let state = DaemonState::new(RoutingPolicy::default(), Some(state_path.clone()), None)
        .with_home_dir(home.clone());
    let mut rx = state.subscribe();

    // Pre-enroll an account with a custom ID and Held readiness pointing to the same claude_dir.
    let mut existing = make_account("claude:custom", ProviderKind::Claude);
    existing.label = "My Custom Claude".to_string();
    existing.config_dir = Some(claude_dir.to_string_lossy().into_owned());
    existing.readiness = AccountReadiness::Held {
        reason: "keep-held".to_string(),
    };
    existing.usage = Some(UsageSnapshot {
        observed_at_secs: 1_700_000_000,
        five_hour: Some(QuotaWindow {
            used: BasisPoints(4_200),
            resets_at_secs: Some(1_700_010_000),
            window_secs: 18_000,
        }),
        weekly: None,
        groups: vec![],
        earned_reset_available: false,
    });
    state.upsert_account(existing.clone()).await.unwrap();
    let _ = rx.recv().await; // drain pre-enroll AccountUpdated

    let (addr, handle) = spawn_test_server(state.clone()).await;

    // First import: skips claude (same config_dir), imports codex.
    let (status, body) = http_request(addr, "POST", "/v1/accounts/import", None).await;
    assert_eq!(status, 200);
    let resp: ImportAccountsResponse = serde_json::from_str(&body).expect("parse import resp");
    assert_eq!(resp.imported.len(), 1);
    assert_eq!(resp.imported[0].provider, ProviderKind::Codex);
    assert_eq!(resp.skipped.len(), 1);

    // Broadcasts AccountUpdated for the newly imported account.
    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev,
        PoolEvent::AccountUpdated(a) if a.provider == ProviderKind::Codex
    ));

    // Existing claude account was NOT clobbered.
    let snap = state.snapshot().await;
    let stored = snap
        .accounts
        .iter()
        .find(|a| a.id == AccountId("claude:custom".into()))
        .expect("custom account still present");
    assert_eq!(stored.label, "My Custom Claude");
    assert_eq!(stored.readiness, existing.readiness);
    assert_eq!(stored.usage, existing.usage);

    // Second import: skips everything.
    let (status, body) = http_request(addr, "POST", "/v1/accounts/import", None).await;
    assert_eq!(status, 200);
    let resp2: ImportAccountsResponse = serde_json::from_str(&body).expect("parse import resp 2");
    assert!(resp2.imported.is_empty());
    assert_eq!(resp2.skipped.len(), 2);

    handle.abort();
    #[cfg(unix)]
    assert!(
        home.join("fixture-status-read").is_file(),
        "the fixture must handle native Claude sign-in checks"
    );
    #[cfg(not(unix))]
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn harness_commands_never_ignore_a_host_in_the_json_body() {
    let home = tempfile::tempdir().unwrap();
    let state = DaemonState::new(RoutingPolicy::default(), None, None)
        .with_host_id(HostId("desk:2".into()))
        .with_home_dir(home.path().to_owned());
    // This fixture cannot redeem a reset. The final request can only remove this row.
    state
        .upsert_account(make_account("antigravity:a", ProviderKind::Antigravity))
        .await
        .unwrap();
    let before = state.snapshot().await.accounts;
    let events = state.subscribe();
    let (addr, server) = spawn_test_server(state.clone()).await;
    for field in ["reason", "until_secs"] {
        for (method, suffix) in [
            ("POST", "/unhold"),
            ("POST", "/claim-reset"),
            ("DELETE", ""),
        ] {
            let path = format!("/v1/accounts/antigravity:a{suffix}");
            let body = format!(r#"{{"{field}":null}}"#);
            let (status, _) = http_request(addr, method, &path, Some(&body)).await;
            assert_eq!(status, 400, "{method} {suffix} {body}");
        }
    }
    for (query, body, expected) in [
        ("", r#"{"host_id":"desk:1"}"#, 412),
        ("", r#"{"hostId":"desk:1"}"#, 412),
        ("", r#"{"host_id":null}"#, 400),
        ("", r#"["desk:2"]"#, 400),
        ("", r#"{"host":"desk:2"}"#, 400),
        ("", r#"{"host_id":"desk+2"}"#, 400),
        ("", r#"{"hostId":{}}"#, 400),
        ("", r#"{"hostId":"desk:2","hostId":"desk:2"}"#, 400),
        ("", r#"{"hostId":""}"#, 400),
        ("", r#"{"host_id":"desk:1","hostId":"desk:2"}"#, 400),
        ("", r#"{"host_id":"desk:1","host_\u0069d":"desk:2"}"#, 400),
        ("?host_id=desk:2", r#"{"hostId":"desk:1"}"#, 400),
        ("?hostId=desk:2", r#"{"host_id":"desk:2"}"#, 400),
    ] {
        let mut statuses = Vec::new();
        for (method, suffix) in [
            ("POST", "/unhold"),
            ("POST", "/claim-reset"),
            ("DELETE", ""),
        ] {
            let path = format!("/v1/accounts/antigravity:a{suffix}{query}");
            statuses.push(http_request(addr, method, &path, Some(body)).await.0);
        }
        assert_eq!(statuses, [expected; 3], "{query} {body}");
    }
    assert_eq!(state.snapshot().await.accounts, before);
    assert!(events.is_empty());

    let path = "/v1/accounts/antigravity:a";
    assert_eq!(
        http_request(
            addr,
            "POST",
            &format!("{path}/hold"),
            Some(r#"{"reason":null,"until_secs":null}"#)
        )
        .await
        .0,
        404,
    );
    for (method, suffix, body) in [
        ("POST", "/unhold", r#"{"host_id":"desk:2"}"#),
        ("POST", "/claim-reset", r#"{"hostId":"desk:2"}"#),
        ("DELETE", "", r#"{"host_id":"desk:2"}"#),
    ] {
        let (status, response) =
            http_request(addr, method, &format!("{path}{suffix}"), Some(body)).await;
        assert_eq!(status, 200, "{method} {suffix} {response}");
    }
    assert!(state.snapshot().await.accounts.is_empty());
    server.abort();
}

#[tokio::test]
async fn unhold_and_claim_reset_require_the_addressed_host() {
    let home = tempfile::tempdir().unwrap();
    let state = DaemonState::new(RoutingPolicy::default(), None, None)
        .with_host_id(HostId("desk:2".into()))
        .with_home_dir(home.path().to_owned());
    // This synthetic harness has neither a native reset nor a plugin.
    let account = make_account("antigravity:a", ProviderKind::Antigravity);
    state.upsert_account(account).await.unwrap();
    let before = state.snapshot().await.accounts;
    let events = state.subscribe();
    let (addr, server) = spawn_test_server(state.clone()).await;
    for (target, expected) in [
        ("host_id=desk:1", 412),
        ("hostId=Desk%3A2", 412),
        ("host_id=", 400),
        ("host_id=desk:2&hostId=desk:1", 400),
        ("host_id=desk%FF", 400),
    ] {
        let mut statuses = Vec::new();
        for action in ["unhold?", "claim-reset?"] {
            let path = format!("/v1/accounts/antigravity:a/{action}{target}");
            statuses.push(http_request(addr, "POST", &path, None).await.0);
        }
        assert_eq!(statuses, [expected; 2], "{target}");
    }
    assert_eq!(state.snapshot().await.accounts, before);
    assert!(events.is_empty());

    for action in ["unhold?host_id=desk%3A2", "unhold?hostId=desk:2"] {
        let path = format!("/v1/accounts/antigravity:a/{action}");
        assert_eq!(http_request(addr, "POST", &path, None).await.0, 200);
    }
    for query in ["", "?host_id=desk:2"] {
        let path = format!("/v1/accounts/antigravity:a/claim-reset{query}");
        let (status, body) = http_request(addr, "POST", &path, None).await;
        assert_eq!(status, 200, "{body}");
        let claim: ClaimResetResponse = serde_json::from_str(&body).unwrap();
        assert_eq!(claim.status, ClaimResetStatus::Unavailable);
    }
    for query in ["by=person", "session=wrap"] {
        let path = format!("/v1/accounts/antigravity:a/claim-reset?host_id=desk:2&{query}");
        assert_eq!(http_request(addr, "POST", &path, None).await.0, 400);
    }
    server.abort();
}

#[tokio::test]
async fn only_a_saved_hold_can_be_resumed_before_deleting_the_login() {
    let dir = unique_temp_dir("hold-delete");
    let state_path = dir.join("pool.json");
    let profile_dir = dir.join("profile-claude-a");
    std::fs::create_dir_all(&profile_dir).unwrap();
    std::fs::write(profile_dir.join("sentinel.txt"), "do-not-delete").unwrap();

    let state = DaemonState::new(RoutingPolicy::default(), Some(state_path.clone()), None)
        .with_host_id(HostId("desk:2".into()))
        .with_home_dir(dir.to_path_buf());
    let mut rx = state.subscribe();
    let (addr, handle) = spawn_test_server(state.clone()).await;

    // 404 on unknown account for hold, unhold, and delete.
    let (status, _) = http_request(addr, "POST", "/v1/accounts/missing/hold", None).await;
    assert_eq!(status, 404);
    let (status, _) = http_request(addr, "POST", "/v1/accounts/missing/unhold", None).await;
    assert_eq!(status, 404);
    let (status, _) = http_request(addr, "DELETE", "/v1/accounts/missing", None).await;
    assert_eq!(status, 404);

    // Enroll an account with usage and config_dir.
    let mut acc = make_account("claude:a", ProviderKind::Claude);
    acc.config_dir = Some(profile_dir.to_string_lossy().into_owned());
    acc.usage = Some(UsageSnapshot {
        observed_at_secs: 1_700_000_000,
        five_hour: Some(QuotaWindow {
            used: BasisPoints(2_000),
            resets_at_secs: Some(1_700_018_000),
            window_secs: 18_000,
        }),
        weekly: None,
        groups: vec![],
        earned_reset_available: false,
    });
    state.upsert_account(acc.clone()).await.unwrap();
    let _ = rx.recv().await;

    // [usage.actions] A retired endpoint cannot put an active login on hold.
    for body in [
        None,
        Some(r#"{"reason":"review"}"#),
        Some(r#"{"until_secs":2000000000}"#),
    ] {
        let (status, _) = http_request(addr, "POST", "/v1/accounts/claude:a/hold", body).await;
        assert_eq!(status, 404);
    }
    assert_eq!(
        state.snapshot().await.accounts[0].readiness,
        AccountReadiness::Ready
    );
    assert!(rx.is_empty());
    // Simulate an earlier release. Registration also refuses old hold payloads.
    let paused = AccountRecord {
        readiness: AccountReadiness::Held {
            reason: "review".into(),
        },
        ..acc.clone()
    };
    let body = serde_json::to_string(&paused).unwrap();
    assert_eq!(
        http_request(addr, "POST", "/v1/accounts", Some(&body))
            .await
            .0,
        400
    );
    assert!(rx.is_empty());
    state.upsert_account(paused).await.unwrap();
    let _ = rx.recv().await;

    // Unhold -> Ready, preserves usage.
    let (status, body) = http_request(addr, "POST", "/v1/accounts/claude:a/unhold", None).await;
    assert_eq!(status, 200);
    let unheld: AccountRecord = serde_json::from_str(&body).expect("parse unheld");
    assert_eq!(unheld.readiness, AccountReadiness::Ready);
    assert_eq!(unheld.usage, acc.usage);
    let _ = rx.recv().await;

    // [usage.actions] A late sign-in may update the display name, but its
    // old pause and old reading have no effect. It cannot recreate a login.
    let mut details = AccountRecord {
        label: "Updated name".into(),
        readiness: vapor_core::ranking::hold_readiness("old".into(), Some(2_000_000_000)),
        usage: None,
        supports_images: !acc.supports_images,
        ..acc.clone()
    };
    let body = serde_json::to_string(&details).unwrap();
    let (status, body) = http_request(addr, "PATCH", "/v1/accounts", Some(&body)).await;
    assert_eq!(status, 200, "{body}");
    let updated: AccountRecord = serde_json::from_str(&body).unwrap();
    assert_eq!(updated.label, details.label);
    assert_eq!(updated.readiness, unheld.readiness);
    assert_eq!(updated.usage, unheld.usage);
    assert_eq!(updated.supports_images, unheld.supports_images);
    let _ = rx.recv().await;
    details.id = AccountId("claude:gone".into());
    let body = serde_json::to_string(&details).unwrap();
    let (status, _) = http_request(addr, "PATCH", "/v1/accounts", Some(&body)).await;
    assert_eq!(status, 409);
    assert_eq!(state.snapshot().await.accounts.len(), 1);
    assert!(rx.is_empty());

    // Acquire a lease on claude:a so active_sessions == 1.
    let lease_req = AcquireLeaseRequest {
        session_id: SessionId("sess-del".into()),
        host_id: state.host_id().clone(),
        provider: ProviderKind::Claude,
        tier: ModelTier::Frontier,
        exclude_accounts: vec![],
        allow_model_fallback: true,
        allow_cross_provider: true,
        has_queued_images: false,
        ttl_secs: 60,
    };
    let (status, _) = http_request(
        addr,
        "POST",
        "/v1/leases/acquire",
        Some(&serde_json::to_string(&lease_req).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let _ = rx.recv().await; // LeaseAcquired

    // A different host can serve the same address after the person confirms.
    // Neither a stale target nor an ambiguous one can revoke a lease.
    for (target, expected) in [
        ("host_id=desk:1", 412),
        ("host%5Fid=desk%3A1", 412),
        ("hostId=Desk:2", 412),
        ("host_id", 400),
        ("host_id=", 400),
        ("host_id=%20", 400),
        ("host_id=desk:2%20", 400),
        ("host_id=desk%3", 400),
        ("host_id=desk%FF", 400),
        ("host_id=desk:2&host_id=desk:2", 400),
        ("hostId=desk:2&host%5fid=desk:1", 400),
        ("host_id%00=desk:1", 400),
    ] {
        let path = format!("/v1/accounts/claude:a?{target}&force=true");
        let (status, _) = http_request(addr, "DELETE", &path, None).await;
        assert_eq!(status, expected, "{target}");
    }
    let snapshot = state.snapshot().await;
    assert_eq!(snapshot.accounts.len(), 1);
    assert_eq!(snapshot.leases.len(), 1);
    assert!(rx.is_empty());

    // A repeated flag cannot turn an ordinary request into a forced removal.
    for flags in [
        "force=false&force=true",
        "force=true&f%6Frce=false",
        "force=0&force=%74rue",
    ] {
        let path = format!("/v1/accounts/claude:a?host_id=desk:2&{flags}");
        assert_eq!(
            http_request(addr, "DELETE", &path, None).await.0,
            400,
            "{flags}"
        );
    }
    assert_eq!(state.snapshot().await.leases.len(), 1);
    assert!(rx.is_empty());

    // A matching target cannot turn an encoded value into a new force spelling.
    let (status, _) = http_request(
        addr,
        "DELETE",
        "/v1/accounts/claude:a?hostId=desk:2&force=%74rue",
        None,
    )
    .await;
    assert_eq!(status, 409);

    // DELETE without force -> 409 Conflict with active_sessions == 1.
    let (status, body) = http_request(addr, "DELETE", "/v1/accounts/claude:a", None).await;
    assert_eq!(status, 409);
    let conflict: RemoveAccountConflict = serde_json::from_str(&body).expect("parse conflict");
    assert_eq!(conflict.error, "account has active sessions");
    assert_eq!(conflict.active_sessions, 1);

    // A matching target and explicit force revoke the lease and remove the account.
    let (status, body) = http_request(
        addr,
        "DELETE",
        "/v1/accounts/claude:a?force=true&host_id=desk%3A2",
        None,
    )
    .await;
    assert_eq!(status, 200);
    let removed: RemoveAccountResponse = serde_json::from_str(&body).expect("parse removed");
    assert!(removed.removed);
    assert_eq!(removed.revoked_leases, 1);

    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev,
        PoolEvent::Snapshot(s) if s.accounts.is_empty() && s.leases.is_empty()
    ));

    // A stale target also fails on an idle account without force.
    state.upsert_account(acc).await.unwrap();
    let (status, _) =
        http_request(addr, "DELETE", "/v1/accounts/claude:a?host_id=desk:1", None).await;
    assert_eq!(status, 412);

    // The CLI can omit the host and explicitly revoke an active lease.
    state.acquire_lease(lease_req).await.unwrap().unwrap();
    let (status, body) =
        http_request(addr, "DELETE", "/v1/accounts/claude:a?force=true", None).await;
    assert_eq!(status, 200);
    let removed: RemoveAccountResponse = serde_json::from_str(&body).unwrap();
    assert!(removed.removed);
    assert_eq!(removed.revoked_leases, 1);

    // Profile directory on disk must NEVER be deleted!
    assert!(profile_dir.join("sentinel.txt").is_file());

    handle.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[derive(Default)]
struct MockRexState {
    /// How often it was asked to show a pane.
    focus_calls: usize,
    closed: Vec<String>,
    block_pid: Option<u32>,
    hold_after_close: bool,
    close_receipt: Option<(
        tokio::sync::oneshot::Sender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
    /// Holds the next question about a pane.
    inspect_receipt: Option<(
        tokio::sync::oneshot::Sender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
    /// Blocks Rex has, when a test asks for pane presence; `None` answers "cannot say".
    live_blocks: Option<Vec<String>>,
    /// Each key press as (block, key).
    keys: Vec<(String, String)>,
}

/// A Rex client that does nothing. The trigger, event log, and report tests run their
/// daemons with it, so nothing they do can reach a terminal or a client.
struct RefusingRex;

impl RexClient for RefusingRex {}

/// A daemon state for a test that never launches a session.
fn refusing_state() -> DaemonState {
    DaemonState::new(RoutingPolicy::default(), None, None).with_rex_client(Arc::new(RefusingRex))
}

/// A Rex client whose `focus_block` says which pane it was asked for and then waits to
/// be let go, so a test can hold one request in Rex while others arrive.
struct HeldFocusRex {
    started: Mutex<std::sync::mpsc::Sender<String>>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl RexClient for HeldFocusRex {
    fn focus_exact_block(&self, block: &str) -> Result<FocusTaskResponse, String> {
        self.focus_block("", None, Some(block))
    }

    fn focus_block(
        &self,
        session: &str,
        window: Option<&str>,
        block: Option<&str>,
    ) -> Result<FocusTaskResponse, String> {
        let block = block.unwrap_or_default().to_string();
        let _ = self.started.lock().unwrap().send(block.clone());
        // A request the test never lets go fails here, so a wrong turn order ends the
        // test and does not hang it.
        self.release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(20))
            .map_err(|_| "the test did not let this focus go".to_string())?;
        Ok(FocusTaskResponse {
            focused_block: true,
            needs_app_activate: false,
            rex_session: session.to_string(),
            rex_window: window.map(ToString::to_string),
            rex_block: Some(block),
            rex_session_label: None,
        })
    }
}

/// A daemon whose Rex holds each focus until the test lets it go, with one session per
/// pane in `blocks`. Returns the session ids in the same order.
async fn held_focus_state(
    blocks: &[&str],
) -> (
    DaemonState,
    Vec<String>,
    std::sync::mpsc::Receiver<String>,
    std::sync::mpsc::Sender<()>,
) {
    let (started_tx, started) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let state = DaemonState::new(RoutingPolicy::default(), None, None).with_rex_client(Arc::new(
        HeldFocusRex {
            started: Mutex::new(started_tx),
            release: Mutex::new(release_rx),
        },
    ));
    let mut ids = Vec::new();
    for block in blocks {
        let record = state
            .adopt_session(AdoptSessionRequest {
                native_session_id: None,
                pid: std::process::id(),
                host_id: Some(state.host_id().clone()),
                session_id: SessionId(format!("wrap-{block}")),
                account_id: AccountId("claude:work".into()),
                provider: ProviderKind::Claude,
                cwd: "/work/project".into(),
                rex_session: Some("rex-sess-1".into()),
                rex_block: Some((*block).into()),
            })
            .await
            .unwrap();
        ids.push(record.id);
    }
    (state, ids, started, release)
}

/// Lets every spawned task run as far as it can on this single-threaded runtime.
async fn settle() {
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
}

fn focus_in_background(
    state: &DaemonState,
    id: &str,
) -> tokio::task::JoinHandle<Result<Option<FocusTaskResponse>, FocusError>> {
    let (state, id) = (state.clone(), id.to_string());
    tokio::spawn(async move { state.focus_task(&id).await })
}

/// Someone opens a session in Rex, Rex is slow, and they open two more. All three
/// requests used to run at once and Rex ended on whichever finished last. They take
/// turns, and one that is not the latest when its turn comes is skipped, so Rex ends on
/// the session asked for last.
#[tokio::test]
async fn overlapping_focus_requests_end_on_the_latest_session() {
    let (state, ids, started, release) = held_focus_state(&["blk-a", "blk-b", "blk-c"]).await;
    let wait = Duration::from_secs(10);

    let first = focus_in_background(&state, &ids[0]);
    settle().await;
    assert_eq!(started.recv_timeout(wait).unwrap(), "blk-a");
    let second = focus_in_background(&state, &ids[1]);
    settle().await;
    let third = focus_in_background(&state, &ids[2]);
    settle().await;
    // While Rex is busy with the first, it is asked for nothing else.
    assert!(started.try_recv().is_err());

    release.send(()).unwrap();
    let shown = first.await.unwrap().unwrap().expect("the first session");
    assert_eq!(shown.rex_block.as_deref(), Some("blk-a"));
    assert_eq!(second.await.unwrap(), Err(FocusError::Superseded));
    settle().await;
    assert_eq!(started.recv_timeout(wait).unwrap(), "blk-c");
    release.send(()).unwrap();
    let shown = third.await.unwrap().unwrap().expect("the latest session");
    assert_eq!(shown.rex_block.as_deref(), Some("blk-c"));
    assert!(started.try_recv().is_err(), "Rex was never asked for blk-b");
}

/// A second click on the same session while Rex still shows it for the first is the
/// same request: it gets that answer, and Rex is asked once. A click after Rex answered
/// asks again.
#[tokio::test]
async fn a_repeated_focus_request_shares_the_answer_in_flight() {
    let (state, ids, started, release) = held_focus_state(&["blk-a", "blk-b"]).await;
    let wait = Duration::from_secs(10);

    let first = focus_in_background(&state, &ids[0]);
    settle().await;
    assert_eq!(started.recv_timeout(wait).unwrap(), "blk-a");
    // Another session is asked for in between, and then the first one again.
    let other = focus_in_background(&state, &ids[1]);
    settle().await;
    let again = focus_in_background(&state, &ids[0]);
    settle().await;

    release.send(()).unwrap();
    let shown = first.await.unwrap().unwrap().expect("the session");
    assert_eq!(other.await.unwrap(), Err(FocusError::Superseded));
    assert_eq!(again.await.unwrap().unwrap(), Some(shown));
    assert!(started.try_recv().is_err(), "Rex was asked once");

    let later = focus_in_background(&state, &ids[0]);
    settle().await;
    assert_eq!(started.recv_timeout(wait).unwrap(), "blk-a");
    release.send(()).unwrap();
    assert!(later.await.unwrap().unwrap().is_some());
}

/// The apps tell a replaced request (409) from one Rex failed (502).
#[tokio::test]
async fn a_replaced_focus_request_answers_conflict() {
    use tower::ServiceExt;
    let blocks = ["blk-a", "blk-b", "blk-c"];
    let (state, ids, started, release) = held_focus_state(&blocks).await;
    let app = vapord::http::router(state);
    let post = |n: usize| {
        let (id, block) = (&ids[n], blocks[n]);
        let path = format!("/v1/tasks/{id}/focus-pane?block={block}&wrapper=wrap-{block}");
        let request = axum::http::Request::post(path)
            .body(axum::body::Body::empty())
            .unwrap();
        let app = app.clone();
        tokio::spawn(async move { app.oneshot(request).await.unwrap() })
    };

    let first = post(0);
    settle().await;
    assert_eq!(
        started.recv_timeout(Duration::from_secs(10)).unwrap(),
        "blk-a"
    );
    let second = post(1);
    settle().await;
    let third = post(2);
    settle().await;
    release.send(()).unwrap();
    release.send(()).unwrap();

    assert_eq!(first.await.unwrap().status(), 200);
    let replaced = second.await.unwrap();
    assert_eq!(replaced.status(), 409);
    let body = axum::body::to_bytes(replaced.into_body(), 4096)
        .await
        .unwrap();
    assert!(
        String::from_utf8_lossy(&body).contains("replaced this one"),
        "{body:?}"
    );
    assert_eq!(third.await.unwrap().status(), 200);
}

struct MockRexClient {
    inner: Mutex<MockRexState>,
}

impl MockRexClient {
    fn new() -> Self {
        Self {
            inner: Mutex::new(MockRexState::default()),
        }
    }
}

impl RexClient for MockRexClient {
    fn focus_exact_block(&self, block: &str) -> Result<FocusTaskResponse, String> {
        self.focus_block("", None, Some(block))
    }

    fn focus_block(
        &self,
        rex_session: &str,
        rex_window: Option<&str>,
        rex_block: Option<&str>,
    ) -> Result<FocusTaskResponse, String> {
        let mut st = self.inner.lock().unwrap();
        st.focus_calls += 1;
        let open = |block: &str| {
            let live = st.live_blocks.as_ref();
            live.is_none_or(|live| live.iter().any(|b| b == block))
        };
        Ok(FocusTaskResponse {
            focused_block: rex_block.is_some_and(open),
            needs_app_activate: true,
            rex_session: rex_session.to_string(),
            rex_window: rex_window.map(ToString::to_string),
            rex_block: rex_block.map(ToString::to_string),
            rex_session_label: None,
        })
    }

    fn block_root_pid(&self, _session: &str, _block: &str) -> Result<Option<u32>, String> {
        Ok(self.inner.lock().unwrap().block_pid)
    }
    fn block_exists(&self, block_id: &str) -> Result<Option<bool>, String> {
        let pause = self.inner.lock().unwrap().inspect_receipt.take();
        if let Some((started, finish)) = pause {
            started.send(()).unwrap();
            finish.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        let st = self.inner.lock().unwrap();
        Ok(st
            .live_blocks
            .as_ref()
            .map(|live| live.iter().any(|b| b == block_id)))
    }

    fn send_key(&self, _session_id: &str, block_id: &str, key: &str) -> Result<(), String> {
        let mut st = self.inner.lock().unwrap();
        if st
            .live_blocks
            .as_ref()
            .is_some_and(|live| !live.iter().any(|b| b == block_id))
        {
            return Err(format!("Error: block target \"{block_id}\" not found"));
        }
        st.keys.push((block_id.to_string(), key.to_string()));
        Ok(())
    }

    fn close_block(&self, _session_id: &str, block_id: &str) -> Result<(), String> {
        let pause = self.inner.lock().unwrap().close_receipt.take();
        if let Some((started, finish)) = pause {
            started.send(()).unwrap();
            finish
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
        }
        let mut st = self.inner.lock().unwrap();
        st.closed.push(block_id.to_string());
        if st.hold_after_close {
            return Ok(());
        }
        if let Some(live) = st.live_blocks.as_mut() {
            live.retain(|b| b != block_id);
        }
        Ok(())
    }
}

#[tokio::test]
async fn a_session_attaches_reports_ends_and_is_dismissed_over_http() {
    let mock = Arc::new(MockRexClient::new());
    let (task, other) = (launching("one", "fix lint"), launching("two", "run tests"));
    let (dir, state) = state_with("lifecycle", &mock, &[task.clone(), other]);
    std::fs::create_dir_all(dir.join("home/src/vapor/.git")).unwrap();
    let mut rx = state.subscribe();
    let (addr, handle) = spawn_test_server(state.clone()).await;
    let one = format!("/v1/tasks/{}", task.id);

    // 1. GET /v1/projects discovers ~/src/vapor, and says that sessions run there.
    let (status, body) = http_request(addr, "GET", "/v1/projects", None).await;
    assert_eq!(status, 200);
    let projects: Vec<ProjectInfo> = serde_json::from_str(&body).expect("parse projects");
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].name, "vapor");
    assert!(projects[0].active_rex_session);

    // 2. GET /v1/tasks lists both sessions; GET /v1/tasks/{id} returns the first.
    let (status, body) = http_request(addr, "GET", "/v1/tasks", None).await;
    assert_eq!(status, 200);
    let tasks: Vec<TaskRecord> = serde_json::from_str(&body).expect("parse tasks");
    assert_eq!(tasks.len(), 2);

    let (status, body) = http_request(addr, "GET", &one, None).await;
    assert_eq!(status, 200);
    let fetched: TaskRecord = serde_json::from_str(&body).expect("parse task 1");
    assert_eq!(fetched.prompt, task.prompt);

    // 3. POST /v1/tasks/{id}/attach transitions the first to Working.
    let attach = AttachTaskRequest {
        native_session_id: None,
        pid: std::process::id(),
        host_id: Some(state.host_id().clone()),
        session_id: SessionId("sess-task-1".into()),
        account_id: AccountId("claude:work".into()),
        rex_block: task.rex_block.clone(),
    };
    let (status, body) = http_request(
        addr,
        "POST",
        &format!("{one}/attach"),
        Some(&serde_json::to_string(&attach).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let attached: TaskRecord = serde_json::from_str(&body).expect("parse attached");
    assert_eq!(attached.state, TaskState::Working);
    assert_eq!(attached.pid, Some(std::process::id()));
    assert_eq!(attached.account_id, Some(AccountId("claude:work".into())));
    // The open screens hear of it.
    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev, PoolEvent::TaskUpdated(t) if t.id == task.id));

    // 4. LimitHit starts an automatic account switch, so the task keeps working; only a
    //    SessionStatus with a reason makes it wait on the person. SessionEnded(0) -> Exited.
    let limit_ev = EmitEventRequest {
        event: PoolEvent::LimitHit {
            session_id: SessionId("sess-task-1".into()),
            account_id: AccountId("claude:work".into()),
            provider: ProviderKind::Claude,
            reason: "5h limit".into(),
            resolved_by_reset: false,
        },
    };
    let (status, _) = http_request(
        addr,
        "POST",
        "/v1/events/emit",
        Some(&serde_json::to_string(&limit_ev).unwrap()),
    )
    .await;
    assert_eq!(status, 204);
    let (status, body) = http_request(addr, "GET", &one, None).await;
    assert_eq!(status, 200);
    let switching: TaskRecord = serde_json::from_str(&body).unwrap();
    assert_eq!(switching.state, TaskState::Working);
    assert_eq!(switching.attention, None);

    let needs_you_ev = EmitEventRequest {
        event: PoolEvent::SessionStatus {
            session_id: SessionId("sess-task-1".into()),
            activity: SessionActivity::NeedsYou,
            attention: Some(TaskAttention {
                kind: AttentionKind::Permission,
                message: "Allow Bash: cargo test".into(),
                since_secs: 1_765_000_000,
            }),
            detail: None,
        },
    };
    let (status, _) = http_request(
        addr,
        "POST",
        "/v1/events/emit",
        Some(&serde_json::to_string(&needs_you_ev).unwrap()),
    )
    .await;
    assert_eq!(status, 204);
    let (status, body) = http_request(addr, "GET", &one, None).await;
    assert_eq!(status, 200);
    let waiting: TaskRecord = serde_json::from_str(&body).unwrap();
    assert_eq!(waiting.state, TaskState::Waiting);
    assert_eq!(
        waiting.attention.as_ref().map(|a| a.kind),
        Some(AttentionKind::Permission)
    );
    assert_eq!(waiting.headline, "Allow Bash: cargo test");

    let ended_ev = EmitEventRequest {
        event: PoolEvent::SessionEnded {
            session_id: SessionId("sess-task-1".into()),
            account_id: AccountId("claude:work".into()),
            provider: ProviderKind::Claude,
            cwd: task.cwd.clone(),
            exit_code: 0,
            transcript_path: None,
            duration_secs: 45,
        },
    };
    let (status, _) = http_request(
        addr,
        "POST",
        "/v1/events/emit",
        Some(&serde_json::to_string(&ended_ev).unwrap()),
    )
    .await;
    assert_eq!(status, 204);
    let (status, body) = http_request(addr, "GET", &one, None).await;
    assert_eq!(status, 200);
    let exited: TaskRecord = serde_json::from_str(&body).unwrap();
    assert_eq!(exited.state, TaskState::Exited);

    // 5. A dismissed task is gone.
    assert!(state.dismiss_task(&task.id).await.unwrap());
    let (status, _) = http_request(addr, "GET", &one, None).await;
    assert_eq!(status, 404);

    // 6. Verify SQLite persistence round-trip beside pool.json.
    let path = Some(dir.join("pool.json"));
    let reloaded = DaemonState::load_or_new(RoutingPolicy::default(), path, None).unwrap();
    assert_eq!(reloaded.list_tasks().len(), 1);

    handle.abort();
}

/// A session whose pane has opened and whose wrapper hasn't attached yet.
fn launching(id: &str, prompt: &str) -> TaskRecord {
    let now = DaemonState::now_secs();
    serde_json::from_value(serde_json::json!({
        "id": id, "host_id": "here", "origin": "dispatch", "provider": "claude",
        "cwd": "/work/vapor", "project": "vapor", "title": prompt, "prompt": prompt,
        "headline": "", "state": "launching", "rex_session": "rex-group",
        "rex_block": format!("block-{id}"), "created_at_secs": now, "updated_at_secs": now,
    }))
    .unwrap()
}

/// A daemon with a mock Rex that finds `tasks` in its database.
fn state_with(
    label: &str,
    mock: &Arc<MockRexClient>,
    tasks: &[TaskRecord],
) -> (support::TempDir, DaemonState) {
    let dir = unique_temp_dir(label);
    let db = vapor_store::VaporStore::open(&dir.join("vapor.db"), "here").unwrap();
    for task in tasks {
        db.upsert_task(task).unwrap();
    }
    drop(db);
    let (path, here) = (dir.join("pool.json"), HostId("here".into()));
    let state = DaemonState::load_for_host(RoutingPolicy::default(), Some(path), None, here)
        .unwrap()
        .with_home_dir(dir.join("home"))
        .with_rex_client(mock.clone());
    (dir, state)
}

fn switch_request(state: &DaemonState) -> AcquireLeaseRequest {
    AcquireLeaseRequest {
        session_id: SessionId("switch".into()),
        host_id: state.host_id().clone(),
        provider: ProviderKind::Codex,
        tier: ModelTier::Frontier,
        exclude_accounts: vec![],
        allow_model_fallback: false,
        allow_cross_provider: false,
        has_queued_images: false,
        ttl_secs: 300,
    }
}

#[tokio::test]
async fn a_started_session_can_register_the_replacement_without_a_receipt() {
    let mut task = launching("one", "switch");
    task.provider = ProviderKind::Codex;
    let mock = Arc::new(MockRexClient::new());
    let (_dir, state) = state_with("register-switch", &mock, std::slice::from_ref(&task));
    let mut request = switch_request(&state);
    let register = |lease: &Lease, id: &str| AttachTaskRequest {
        session_id: lease.session_id.clone(),
        account_id: lease.account_id.clone(),
        host_id: Some(lease.host_id.clone()),
        pid: std::process::id(),
        rex_block: task.rex_block.clone(),
        native_session_id: Some(id.into()),
    };
    state
        .ledger()
        .write()
        .await
        .upsert_account(make_account("codex:a", request.provider));
    let first = state.acquire_lease(request.clone()).await.unwrap().unwrap();
    let original = state
        .attach_task(&task.id, register(&first, "original"))
        .await
        .unwrap()
        .unwrap();
    request.exclude_accounts.push(first.account_id.clone());
    request.tier = ModelTier::Standard;
    request.provider = ProviderKind::Claude;
    state
        .ledger()
        .write()
        .await
        .upsert_account(make_account("claude:b", request.provider));
    let next = state.acquire_lease(request).await.unwrap().unwrap();
    assert_eq!(state.get_task(&task.id).unwrap(), original);
    let native = "7c757bc6-7f01-4deb-90ee-80a972cbc26b";
    let live = state
        .attach_task(&task.id, register(&next, native))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(live.provider, next.provider);
    assert_eq!(live.account_id.as_ref(), Some(&next.account_id));
    assert_eq!(live.tier, Some(next.tier));
    assert_eq!(
        live.facets[vapor_proto::NATIVE_SESSION_FACET],
        serde_json::json!({"id":native,"provider":"claude","account_id":next.account_id})
    );
    assert_eq!(state.get_task(&task.id).unwrap(), live);
}

#[tokio::test]
async fn registration_recovers_a_move_after_the_daemon_missed_it_and_the_lease_expired() {
    let mut old = launching("one", "switch");
    old.session_id = Some(SessionId("switch".into()));
    old.account_id = Some(AccountId("claude:a".into()));
    old.tier = Some(ModelTier::Frontier);
    old.state = TaskState::Waiting;
    old.attention = Some(TaskAttention {
        kind: AttentionKind::Limit,
        message: "Waiting for usage".into(),
        since_secs: 1,
    });
    let mock = Arc::new(MockRexClient::new());
    let (_dir, state) = state_with("late-switch", &mock, std::slice::from_ref(&old));
    let login = make_account("codex:b", ProviderKind::Codex);
    let request = AttachTaskRequest {
        session_id: old.session_id.clone().unwrap(),
        account_id: login.id.clone(),
        host_id: Some(state.host_id().clone()),
        pid: std::process::id(),
        rex_block: old.rex_block.clone(),
        native_session_id: Some("new-conversation".into()),
    };
    state.ledger().write().await.upsert_account(login);
    let moved = state
        .attach_task(&old.id, request.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(moved.provider, ProviderKind::Codex);
    assert_eq!(moved.account_id.as_ref(), Some(&request.account_id));
    assert_eq!(moved.tier, None);
    assert_eq!(moved.state, TaskState::Working);
    assert_eq!(moved.attention, None);
    assert_eq!(
        moved.facets[vapor_proto::NATIVE_SESSION_FACET],
        serde_json::json!({"id":"new-conversation","provider":"codex","account_id":"codex:b"})
    );

    state.emit_event(PoolEvent::SessionStatus {
        session_id: request.session_id.clone(),
        activity: SessionActivity::Idle,
        attention: None,
        detail: None,
    });
    let again = state.attach_task(&old.id, request).await.unwrap().unwrap();
    assert_eq!(again.state, TaskState::Idle);
}

#[tokio::test]
async fn the_session_follows_the_committed_client_during_overlapping_leases() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None)
        .with_rex_client(Arc::new(MockRexClient::new()));
    let mut request = switch_request(&state);
    let register = |lease: &Lease| AdoptSessionRequest {
        session_id: lease.session_id.clone(),
        account_id: lease.account_id.clone(),
        provider: lease.provider,
        host_id: Some(lease.host_id.clone()),
        native_session_id: None,
        pid: std::process::id(),
        cwd: "/work/example".into(),
        rex_session: None,
        rex_block: None,
    };
    state
        .ledger()
        .write()
        .await
        .upsert_account(make_account("codex:a", request.provider));
    let first = state.acquire_lease(request.clone()).await.unwrap().unwrap();
    let task = state.adopt_session(register(&first)).await.unwrap();
    assert_eq!(task.tier, Some(ModelTier::Frontier));

    request.exclude_accounts.push(first.account_id.clone());
    request.tier = ModelTier::Standard;
    for (id, provider) in [
        ("codex:b", ProviderKind::Codex),
        ("claude:c", ProviderKind::Claude),
    ] {
        request.provider = provider;
        state
            .ledger()
            .write()
            .await
            .upsert_account(make_account(id, provider));
        let candidate = state.acquire_lease(request.clone()).await.unwrap().unwrap();
        assert_eq!(candidate.account_id.0, id);
        assert_eq!(state.get_task(&task.id).unwrap(), task);
        assert!(state.release_lease(candidate.token).await.unwrap());
        assert_eq!(state.get_task(&task.id).unwrap(), task);
    }
    let next = state.acquire_lease(request).await.unwrap().unwrap();
    state.emit_event(PoolEvent::HandoffCommitted(HandoffReceipt {
        session_id: next.session_id.clone(),
        swap_epoch: SwapEpoch(1),
        from_account: first.account_id.clone(),
        to_account: next.account_id.clone(),
        to_provider: next.provider,
        committed_at_secs: DaemonState::now_secs(),
        reason: None,
    }));
    // Registration can arrive before the original lease is released.
    let live = state.adopt_session(register(&next)).await.unwrap();
    assert_eq!(live.id, task.id);
    assert_eq!(live.session_id, task.session_id);
    assert_eq!(live.account_id.as_ref(), Some(&next.account_id));
    assert_eq!(live.provider, next.provider);
    assert_eq!(live.tier, Some(next.tier));
    state.emit_event(PoolEvent::LeaseAcquired(first.clone()));
    assert!(state.release_lease(first.token).await.unwrap());
    assert_eq!(state.get_task(&task.id).unwrap(), live);
    state.ledger().read().await.verify_invariants().unwrap();
}

#[tokio::test]
async fn terminal_sessions_are_adopted_tracked_and_forgotten_when_they_end() {
    // A Rex that cannot say whether panes are open: never the real one on this machine.
    let state = DaemonState::new(RoutingPolicy::default(), None, None)
        .with_rex_client(Arc::new(MockRexClient::new()));
    let mut rx = state.subscribe();
    let (addr, handle) = spawn_test_server(state.clone()).await;

    let here = state.host_id().clone();
    let adopt = |session: &str, pid: u32| AdoptSessionRequest {
        native_session_id: None,
        pid,
        host_id: Some(here.clone()),
        session_id: SessionId(session.into()),
        account_id: AccountId("claude:work".into()),
        provider: ProviderKind::Claude,
        cwd: "/work/acme-api".into(),
        rex_session: None,
        rex_block: Some("rex-blk-9".into()),
    };

    // A person runs `vapor claude` themselves: one task appears for the session.
    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/sessions/adopt",
        Some(&serde_json::to_string(&adopt("sess-term-1", std::process::id())).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let adopted: TaskRecord = serde_json::from_str(&body).expect("parse adopted");
    assert_eq!(adopted.id, "session-sess-term-1");
    assert_eq!(adopted.title, "acme-api");
    assert_eq!(adopted.origin, TaskOrigin::Terminal);
    assert_eq!(adopted.state, TaskState::Working);
    assert!(matches!(rx.recv().await, Ok(PoolEvent::TaskUpdated(_))));

    // It reports needing the person: subscribers see the task change, never the raw report.
    let needs_you = EmitEventRequest {
        event: PoolEvent::SessionStatus {
            session_id: SessionId("sess-term-1".into()),
            activity: SessionActivity::NeedsYou,
            attention: Some(TaskAttention {
                kind: AttentionKind::Permission,
                message: "trust this folder".into(),
                since_secs: 1_765_000_000,
            }),
            detail: None,
        },
    };
    let (status, _) = http_request(
        addr,
        "POST",
        "/v1/events/emit",
        Some(&serde_json::to_string(&needs_you).unwrap()),
    )
    .await;
    assert_eq!(status, 204);
    match rx.recv().await {
        Ok(PoolEvent::TaskUpdated(task)) => {
            assert_eq!(task.state, TaskState::Waiting);
            assert_eq!(
                task.attention.map(|a| a.message),
                Some("trust this folder".to_string())
            );
        }
        other => panic!("expected task_updated, got {other:?}"),
    }

    // The process is alive, so the liveness sweep leaves it alone.
    assert_eq!(state.reap_dead_tasks().await.unwrap(), 0);
    assert_eq!(state.list_tasks().len(), 1);
    // A request it asked about is under review when it ends.
    state.emit_event(PoolEvent::ApprovalUpdated(reviewing("sess-term-1")));
    assert!(matches!(rx.recv().await, Ok(PoolEvent::ApprovalUpdated(_))));

    // When the session ends its row is gone rather than kept as history.
    let ended = EmitEventRequest {
        event: PoolEvent::SessionEnded {
            session_id: SessionId("sess-term-1".into()),
            account_id: AccountId("claude:work".into()),
            provider: ProviderKind::Claude,
            cwd: "/work/acme-api".into(),
            exit_code: 0,
            transcript_path: None,
            duration_secs: 12,
        },
    };
    let (status, _) = http_request(
        addr,
        "POST",
        "/v1/events/emit",
        Some(&serde_json::to_string(&ended).unwrap()),
    )
    .await;
    assert_eq!(status, 204);
    assert!(matches!(
        rx.recv().await,
        Ok(PoolEvent::SessionEnded { .. })
    ));
    // A connected client must close the same request as a later history read.
    let Ok(PoolEvent::ApprovalUpdated(closed)) = rx.try_recv() else {
        panic!("missing withdrawal at session end");
    };
    assert_eq!(closed.approval_id, "sess-term-1/1");
    assert_eq!(closed.state, ApprovalState::Withdrawn);
    assert_eq!(
        closed.withdrawn_on,
        Some(vapor_proto::WithdrawalEvent::SessionEnded)
    );
    match rx.recv().await {
        Ok(PoolEvent::TaskRemoved { task_id }) => assert_eq!(task_id, "session-sess-term-1"),
        other => panic!("expected task_removed, got {other:?}"),
    }
    assert!(state.list_tasks().is_empty());
    // No one will answer the request in that client: it is withdrawn.
    let settled = state.session_approvals("sess-term-1").unwrap();
    assert_eq!(settled[0].state, ApprovalState::Withdrawn);
    assert!(settled[0].decided_at_secs.is_some());
    // A late report that it is under review does not reopen it, and is not broadcast.
    state.emit_event(PoolEvent::ApprovalUpdated(reviewing("sess-term-1")));
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    let settled = state.session_approvals("sess-term-1").unwrap();
    assert_eq!(settled[0].state, ApprovalState::Withdrawn);
    let (status, body) = http_request(addr, "GET", "/v1/tasks/sess-term-1/approvals", None).await;
    assert_eq!(status, 200);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap(),
        serde_json::json!({ "approvals": [closed] })
    );

    // A wrapper that died without reporting an exit is settled by the liveness sweep.
    let mut gone = std::process::Command::new("true").spawn().expect("spawn");
    let dead_pid = gone.id();
    gone.wait().expect("wait");
    state
        .adopt_session(adopt("sess-term-2", dead_pid))
        .await
        .unwrap();
    let _ = rx.recv().await;
    state.emit_event(PoolEvent::ApprovalUpdated(reviewing("sess-term-2")));
    assert!(matches!(rx.recv().await, Ok(PoolEvent::ApprovalUpdated(_))));
    assert_eq!(state.reap_dead_tasks().await.unwrap(), 1);
    let Ok(PoolEvent::ApprovalUpdated(closed)) = rx.try_recv() else {
        panic!("missing withdrawal after the wrapper stopped");
    };
    assert_eq!(closed.approval_id, "sess-term-2/1");
    assert_eq!(closed.state, ApprovalState::Withdrawn);
    assert_eq!(
        closed.withdrawn_on,
        Some(vapor_proto::WithdrawalEvent::SessionEnded)
    );
    assert!(matches!(rx.recv().await, Ok(PoolEvent::TaskRemoved { .. })));
    assert!(state.list_tasks().is_empty());
    // Its open request is withdrawn too.
    let settled = state.session_approvals("sess-term-2").unwrap();
    assert_eq!(settled[0].state, ApprovalState::Withdrawn);

    // A wrapper on another machine, or one that does not say where it runs, reports a pid
    // that names nothing here. Its session is live however that number looks locally.
    for (session, host) in [
        ("sess-far", Some(HostId("another-machine".into()))),
        ("sess-old", None),
    ] {
        let mut request = adopt(session, dead_pid);
        request.host_id = host;
        let (status, body) = http_request(
            addr,
            "POST",
            "/v1/sessions/adopt",
            Some(&serde_json::to_string(&request).unwrap()),
        )
        .await;
        assert_eq!(status, 200);
        let task: TaskRecord = serde_json::from_str(&body).expect("parse adopted");
        assert_eq!(task.pid, None, "{session}");
    }
    assert_eq!(state.reap_dead_tasks().await.unwrap(), 0);
    assert_eq!(state.list_tasks().len(), 2);

    handle.abort();
}

#[tokio::test]
async fn the_reaper_uses_exit_codes_saved_while_the_daemon_was_away() {
    let mut wrapper = std::process::Command::new("true").spawn().unwrap();
    let pid = wrapper.id();
    wrapper.wait().unwrap();
    let mock = Arc::new(MockRexClient::new());
    let exits = [
        ("done", pid, 0),
        ("failed", pid, 7),
        ("closed", pid, 1),
        ("terminal", pid, 0),
        ("other", pid + 1, 0),
    ];
    let tasks = exits.map(|(id, _, _)| {
        let mut task = launching(id, "Check the build");
        task.session_id = Some(SessionId(id.into()));
        task.pid = Some(pid);
        task.state = TaskState::Waiting;
        task.attention = Some(TaskAttention {
            kind: AttentionKind::Limit,
            message: "Waiting for usage".into(),
            since_secs: 1,
        });
        // A session that somebody started stays, because its conversation can be reopened.
        if id == "terminal" {
            task.origin = TaskOrigin::Terminal;
            task.facets.insert(
                vapor_proto::NATIVE_SESSION_FACET.into(),
                serde_json::json!({"id":"thread","provider":"claude","account_id":"claude:a"}),
            );
        }
        task
    });
    mock.inner.lock().unwrap().live_blocks = Some(
        tasks
            .iter()
            .filter(|task| task.id != "closed")
            .filter_map(|task| task.rex_block.clone())
            .collect(),
    );
    let (dir, state) = state_with("missed-exit", &mock, &tasks);
    for (id, wrapper_pid, code) in exits {
        vapor_providers::mission_receipts::record_exit(
            &dir.join("home"),
            &SessionId(id.into()),
            wrapper_pid,
            code,
        )
        .unwrap();
    }

    assert_eq!(state.reap_dead_tasks().await.unwrap(), 5);
    for (id, expected, code) in [
        ("done", TaskState::Exited, 0),
        ("failed", TaskState::Failed, 7),
        ("terminal", TaskState::Exited, 0),
    ] {
        let task = state.get_task(id).unwrap();
        assert_eq!(task.state, expected);
        assert_eq!(task.headline, vapor_proto::dispatch::exit_message(code));
        assert_eq!(task.facets["vapor.exit_code"], code);
        assert!(task.attention.is_none());
        assert!(!task.facets.contains_key(vapor_proto::LOST_FACET));
    }
    assert_eq!(state.get_task("closed").unwrap().headline, "Closed in Rex");
    assert!(
        state
            .get_task("other")
            .unwrap()
            .facets
            .contains_key(vapor_proto::LOST_FACET)
    );
    assert_eq!(state.reap_dead_tasks().await.unwrap(), 0);
}

#[tokio::test]
async fn panes_closed_in_rex_or_from_vapor_list_the_session_as_closed_and_working_ones_stop() {
    let mock_rex = Arc::new(MockRexClient::new());
    mock_rex.inner.lock().unwrap().live_blocks = Some(vec![
        "blk-closed-in-rex".into(),
        "blk-crashed".into(),
        "blk-idle".into(),
        "blk-working".into(),
    ]);
    let state =
        DaemonState::new(RoutingPolicy::default(), None, None).with_rex_client(mock_rex.clone());
    let here = state.host_id().clone();
    let adopt = |session: &str, pid: u32, block: &str| AdoptSessionRequest {
        native_session_id: None,
        pid,
        host_id: Some(here.clone()),
        session_id: SessionId(session.into()),
        account_id: AccountId("claude:work".into()),
        provider: ProviderKind::Claude,
        cwd: "/work/acme-api".into(),
        rex_session: Some("rex-sess-1".into()),
        rex_block: Some(block.into()),
    };
    let mut gone = std::process::Command::new("true").spawn().expect("spawn");
    let dead_pid = gone.id();
    gone.wait().expect("wait");
    let alive = std::process::id();
    for (session, pid, block) in [
        ("sess-closed", dead_pid, "blk-closed-in-rex"),
        ("sess-crashed", dead_pid, "blk-crashed"),
        ("sess-idle", alive, "blk-idle"),
        ("sess-working", alive, "blk-working"),
    ] {
        state
            .adopt_session(adopt(session, pid, block))
            .await
            .unwrap();
    }

    // The person closes one pane in Rex; the other wrapper died with its pane still open.
    mock_rex
        .inner
        .lock()
        .unwrap()
        .live_blocks
        .as_mut()
        .unwrap()
        .retain(|b| b != "blk-closed-in-rex");
    assert_eq!(state.reap_dead_tasks().await.unwrap(), 2);
    let closed = state
        .get_task("session-sess-closed")
        .expect("kept as closed");
    assert_eq!(closed.state, TaskState::Exited);
    assert_eq!(closed.headline, "Closed in Rex");
    assert!(
        state.get_task("session-sess-crashed").is_none(),
        "a terminal session that died with its pane open is still forgotten"
    );

    // An idle session closes from Vapor: its pane closes in Rex and it lists as closed.
    state.emit_event(PoolEvent::SessionStatus {
        session_id: SessionId("sess-idle".into()),
        activity: SessionActivity::Idle,
        attention: None,
        detail: None,
    });
    // A client that saw an older version of the session (it may have started working
    // again since) is refused rather than closing on a stale view.
    let idle = state.get_task("session-sess-idle").unwrap();
    let close = |updated_at| state.close_task(&idle.id, Some(updated_at));
    let stale = close(idle.updated_at_secs.saturating_sub(1)).await;
    assert!(matches!(stale, Err(TaskControlError::Conflict(_))));
    assert!(mock_rex.inner.lock().unwrap().closed.is_empty());
    let task = close(idle.updated_at_secs).await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Exited);
    assert_eq!(task.headline, "Closed from Vapor");
    assert!(
        mock_rex
            .inner
            .lock()
            .unwrap()
            .closed
            .contains(&"blk-idle".to_string())
    );

    // A working session cannot be closed; it can be stopped, which presses Escape in its
    // pane and leaves it open.
    let closed = state.close_task("session-sess-working", None).await;
    assert!(matches!(closed, Err(TaskControlError::Conflict(_))));
    assert!(state.stop_task("session-sess-working").await.is_ok());
    assert_eq!(
        mock_rex.inner.lock().unwrap().keys,
        vec![("blk-working".to_string(), "escape".to_string())]
    );
    assert_eq!(
        state.get_task("session-sess-working").unwrap().state,
        TaskState::Working
    );
    assert!(
        !mock_rex
            .inner
            .lock()
            .unwrap()
            .closed
            .contains(&"blk-working".to_string())
    );

    // Stopping something that is not working, or a session that does not exist, says so.
    let stopped = state.stop_task(&idle.id).await;
    assert!(matches!(stopped, Err(TaskControlError::Conflict(_))));
    assert_eq!(state.close_task("nope", None).await.unwrap(), None);
}

#[tokio::test]
async fn an_old_record_cannot_stop_or_close_a_pane_another_local_session_claims() {
    let rex = Arc::new(MockRexClient::new());
    let state = DaemonState::new(RoutingPolicy::default(), None, None).with_rex_client(rex.clone());
    for id in ["previous", "successor"] {
        state
            .adopt_session(AdoptSessionRequest {
                native_session_id: None,
                pid: std::process::id(),
                host_id: Some(state.host_id().clone()),
                session_id: SessionId(id.into()),
                account_id: AccountId("claude:fixture".into()),
                provider: ProviderKind::Claude,
                cwd: "/work/fixture".into(),
                rex_session: Some("rex-fixture".into()),
                rex_block: Some("shared-block".into()),
            })
            .await
            .unwrap();
    }
    assert!(state.stop_task("session-previous").await.is_err());
    state.emit_event(PoolEvent::SessionStatus {
        session_id: SessionId("previous".into()),
        activity: SessionActivity::Idle,
        attention: None,
        detail: None,
    });
    assert!(state.close_task("session-previous", None).await.is_err());
    assert_eq!(
        state.get_task("session-successor").unwrap().state,
        TaskState::Working
    );
    let seen = rex.inner.lock().unwrap();
    assert!(seen.keys.is_empty());
    assert!(seen.closed.is_empty());
}

#[tokio::test]
async fn a_late_rex_close_cannot_settle_a_session_reattached_to_a_new_pane() {
    let rex = Arc::new(MockRexClient::new());
    let state = DaemonState::new(RoutingPolicy::default(), None, None).with_rex_client(rex.clone());
    let mut owner = AdoptSessionRequest {
        native_session_id: None,
        pid: std::process::id(),
        host_id: Some(state.host_id().clone()),
        session_id: SessionId("moving".into()),
        account_id: AccountId("claude:fixture".into()),
        provider: ProviderKind::Claude,
        cwd: "/work/fixture".into(),
        rex_session: Some("rex-fixture".into()),
        rex_block: Some("old-block".into()),
    };
    state.adopt_session(owner.clone()).await.unwrap();
    state.emit_event(PoolEvent::SessionStatus {
        session_id: owner.session_id.clone(),
        activity: SessionActivity::Idle,
        attention: None,
        detail: None,
    });
    let (started, begun) = tokio::sync::oneshot::channel();
    let (released, finish) = std::sync::mpsc::channel();
    rex.inner.lock().unwrap().close_receipt = Some((started, finish));
    let closing = {
        let state = state.clone();
        tokio::spawn(async move { state.close_task("session-moving", None).await })
    };
    begun.await.unwrap();
    let mut contender = owner.clone();
    contender.session_id = SessionId("new-owner".into());
    let competing = state.adopt_session(contender).await;
    owner.rex_block = Some("new-block".into());
    state.adopt_session(owner).await.unwrap();
    released.send(()).unwrap();
    assert!(closing.await.unwrap().is_err());
    assert!(
        competing.is_err(),
        "a second wrapper claimed the block during its Rex close"
    );
    assert!(state.get_task("session-new-owner").is_none());
    assert_eq!(rex.inner.lock().unwrap().closed, ["old-block"]);
    let now = state.get_task("session-moving").unwrap();
    assert_eq!(now.rex_block.as_deref(), Some("new-block"));
    assert_eq!(now.state, TaskState::Idle);
}

#[tokio::test]
async fn archiving_a_working_session_requires_explicit_stop_and_confirmed_matching_pane_closure() {
    let rex = Arc::new(MockRexClient::new());
    let state = DaemonState::new(RoutingPolicy::default(), None, None).with_rex_client(rex.clone());
    let task = state
        .adopt_session(AdoptSessionRequest {
            native_session_id: None,
            pid: std::process::id(),
            host_id: Some(state.host_id().clone()),
            session_id: SessionId("archive-fixture".into()),
            account_id: AccountId("claude:fixture".into()),
            provider: ProviderKind::Claude,
            cwd: "/work/fixture".into(),
            rex_session: Some("test-rex".into()),
            rex_block: Some("test-block".into()),
        })
        .await
        .unwrap();
    state.set_local_token("person".into());
    let app = vapord::http::router(state.clone());
    let target = serde_json::json!({"action":"archive", "host_id":task.host_id,"session_id":task.session_id, "pid":task.pid,
            "created_at_secs":task.created_at_secs,"updated_at_secs":task.updated_at_secs,"rex_session":task.rex_session,
            "rex_window":task.rex_window,"rex_block":task.rex_block});
    let path = format!("/v1/tasks/{}/archive", task.id);
    let post = async |selected: &serde_json::Value| {
        use tower::ServiceExt;
        let request = axum::http::Request::post(&path)
            .header("content-type", "application/json")
            .header("authorization", "Bearer person")
            .body(axum::body::Body::from(selected.to_string()))
            .unwrap();
        let reply = app.clone().oneshot(request).await.unwrap();
        let status = reply.status().as_u16();
        let body = axum::body::to_bytes(reply.into_body(), 4096).await.unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    };
    let (addr, server) = spawn_test_server(state.clone()).await;
    let (status, raw) = http_request(addr, "GET", "/v2/meta", None).await;
    assert_eq!(status, 200);
    server.abort();
    let meta: vapor_events::Meta = serde_json::from_str(&raw).unwrap();
    assert!(
        meta.features
            .iter()
            .any(|feature| feature.name == "confirmed-session-archive")
    );
    let (status, body) = post(&target).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["outcome"],
        "working"
    );
    assert!(rex.inner.lock().unwrap().keys.is_empty());
    assert!(rex.inner.lock().unwrap().closed.is_empty());
    rex.inner.lock().unwrap().live_blocks = Some(vec!["test-block".into()]);
    let mut stop = target.clone();
    stop["action"] = "stop".into();
    // A shell or an unknown process is insufficient proof at effect time.
    let (status, _) = post(&stop).await;
    assert_eq!(status, 409);
    assert!(rex.inner.lock().unwrap().keys.is_empty());
    rex.inner.lock().unwrap().block_pid = Some(std::process::id());
    let mut wrong = stop.clone();
    wrong["rex_block"] = "other-block".into();
    assert_eq!(post(&wrong).await.0, 409);
    let (status, body) = post(&stop).await;
    assert_eq!(status, 200);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["outcome"],
        "stop_requested"
    );
    assert_eq!(
        rex.inner.lock().unwrap().keys,
        [("test-block".into(), "escape".into())]
    );
    assert!(rex.inner.lock().unwrap().closed.is_empty());
    assert_eq!(state.get_task(&task.id).unwrap().state, TaskState::Working);
    state.emit_event(PoolEvent::SessionStatus {
        session_id: task.session_id.clone().unwrap(),
        activity: SessionActivity::Idle,
        attention: None,
        detail: None,
    });
    let mut idle = target.clone();
    idle["updated_at_secs"] = state.get_task(&task.id).unwrap().updated_at_secs.into();
    rex.inner.lock().unwrap().hold_after_close = true;
    assert_eq!(post(&idle).await.0, 409);
    assert_eq!(state.get_task(&task.id).unwrap().state, TaskState::Idle);
    rex.inner.lock().unwrap().hold_after_close = false;
    state.emit_event(PoolEvent::SessionStatus {
        session_id: task.session_id.clone().unwrap(),
        activity: SessionActivity::NeedsYou,
        attention: Some(vapor_proto::TaskAttention {
            kind: vapor_proto::AttentionKind::Question,
            message: "Choose a fixture".into(),
            since_secs: 1,
        }),
        detail: None,
    });
    assert_eq!(post(&idle).await.0, 409);
    assert_eq!(rex.inner.lock().unwrap().closed.len(), 1);
    state.emit_event(PoolEvent::SessionStatus {
        session_id: task.session_id.clone().unwrap(),
        activity: SessionActivity::Idle,
        attention: None,
        detail: None,
    });
    idle["updated_at_secs"] = state.get_task(&task.id).unwrap().updated_at_secs.into();
    let (status, body) = post(&idle).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["outcome"],
        "closed"
    );
    assert_eq!(
        rex.inner.lock().unwrap().closed,
        ["test-block", "test-block"]
    );
    assert_eq!(state.get_task(&task.id).unwrap().state, TaskState::Exited);
    server.abort();
}

#[tokio::test]
async fn a_pid_taken_over_by_a_newer_process_is_settled_when_the_daemon_starts() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let here = state.host_id().clone();
    let session = SessionId("sess-before-reboot".into());
    let request = AdoptSessionRequest {
        native_session_id: None,
        // This test process stands in for whatever now holds the wrapper's old number.
        pid: std::process::id(),
        host_id: Some(here),
        session_id: session.clone(),
        account_id: AccountId("claude:work".into()),
        provider: ProviderKind::Claude,
        cwd: "/work/acme-api".into(),
        rex_session: None,
        rex_block: None,
    };
    state.adopt_session(request.clone()).await.unwrap();

    // Registered just now by a process that was already running: nothing to settle.
    assert_eq!(state.reap_reused_pids().await.unwrap(), 0);
    // The liveness sweep alone cannot tell: the number is alive.
    assert_eq!(state.reap_dead_tasks().await.unwrap(), 0);
    assert_eq!(state.list_tasks().len(), 1);

    // The task was last heard from long before the process holding that number started
    // (the machine restarted since): the session it stood for is gone.
    state.backdate_task_for_test(&session, 3600);
    assert_eq!(state.reap_reused_pids().await.unwrap(), 1);
    assert!(state.list_tasks().is_empty());
}

#[tokio::test]
async fn load_or_new_restores_unexpired_leases_and_recomputes_counts() {
    let dir = unique_temp_dir("lease-restore");
    let state_path = dir.join("pool.json");
    let now = DaemonState::now_secs();

    let snapshot = PoolSnapshot {
        generated_at_secs: now,
        accounts: vec![
            make_account("claude:work", ProviderKind::Claude),
            make_account("codex:work", ProviderKind::Codex),
        ],
        leases: vec![
            Lease {
                token: LeaseToken(5),
                session_id: SessionId("sess-expired".into()),
                host_id: HostId("mac-1".into()),
                account_id: AccountId("claude:work".into()),
                provider: ProviderKind::Claude,
                tier: ModelTier::Frontier,
                acquired_at_secs: now.saturating_sub(200),
                expires_at_secs: now.saturating_sub(1),
            },
            Lease {
                token: LeaseToken(9),
                session_id: SessionId("sess-live".into()),
                host_id: HostId("mac-1".into()),
                account_id: AccountId("claude:work".into()),
                provider: ProviderKind::Claude,
                tier: ModelTier::Frontier,
                acquired_at_secs: now,
                expires_at_secs: now + 300,
            },
        ],
        metadata: Default::default(),
    };
    vapord::state::save_snapshot_atomic(&state_path, &snapshot).expect("save pool.json");

    let restored =
        DaemonState::load_or_new(RoutingPolicy::default(), Some(state_path.clone()), None)
            .expect("reload DaemonState");
    let snap = restored.snapshot().await;
    assert_eq!(snap.leases.len(), 1);
    assert_eq!(snap.leases[0].token, LeaseToken(9));

    let claude = snap
        .accounts
        .iter()
        .find(|a| a.id == AccountId("claude:work".into()))
        .unwrap();
    assert_eq!(claude.active_sessions, 1);
    assert_eq!(claude.active_frontier_sessions, 1);

    // Acquiring a new lease must issue a strictly greater fencing token (> 9).
    let next_lease = restored
        .acquire_lease(AcquireLeaseRequest {
            session_id: SessionId("sess-next".into()),
            host_id: HostId("mac-1".into()),
            provider: ProviderKind::Codex,
            tier: ModelTier::Frontier,
            exclude_accounts: vec![],
            allow_model_fallback: true,
            allow_cross_provider: true,
            has_queued_images: false,
            ttl_secs: 60,
        })
        .await
        .unwrap()
        .expect("acquire next lease");
    assert_eq!(next_lease.token, LeaseToken(10));

    // Released tokens remain fenced after another persisted restart.
    restored.release_lease(next_lease.token).await.unwrap();
    let restarted =
        DaemonState::load_or_new(RoutingPolicy::default(), Some(state_path), None).unwrap();
    let after_release = restarted
        .acquire_lease(AcquireLeaseRequest {
            session_id: SessionId("after-release".into()),
            host_id: HostId("mac-1".into()),
            provider: ProviderKind::Codex,
            tier: ModelTier::Standard,
            exclude_accounts: vec![],
            allow_model_fallback: true,
            allow_cross_provider: true,
            has_queued_images: false,
            ttl_secs: 60,
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_release.token, LeaseToken(11));
    restarted.ledger().read().await.verify_invariants().unwrap();

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn projects_are_tagged_with_local_host_id() {
    let dir = unique_temp_dir("host-tag");
    let repo_dir = dir.join("src").join("alpha");
    std::fs::create_dir_all(repo_dir.join(".git")).unwrap();

    let state = refusing_state()
        .with_home_dir(dir.to_path_buf())
        .with_host_id(HostId("studio-m4".to_string()));

    let projects = state.list_projects().await;
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].name, "alpha");
    assert_eq!(projects[0].host_id, Some(HostId("studio-m4".to_string())));
    let (addr, server) = spawn_test_server(state.clone()).await;
    let (status, body) = http_request(addr, "GET", "/v1/hosts", None).await;
    assert_eq!(status, 200);
    let hosts: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(hosts[0]["host_id"], "studio-m4");
    assert_eq!(hosts[0]["project_count"], 1);
    server.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn configured_bearer_hosts_do_not_offer_or_serve_session_recovery() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let app = vapord::http::router_with_auth(state, Some("fixture-person".into()));
    let request = |method: &str, path: &str| {
        Request::builder()
            .method(method)
            .uri(path)
            .header("Content-Type", "application/json")
            .header("Authorization", "Bearer fixture-person")
            .body(Body::empty())
            .unwrap()
    };
    let reply = app
        .clone()
        .oneshot(request("GET", "/v2/meta"))
        .await
        .unwrap();
    assert_eq!(reply.status(), 200);
    let meta: vapor_events::Meta = serde_json::from_slice(
        &axum::body::to_bytes(reply.into_body(), 262144)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(!meta.has_feature(vapor_proto::session_approval::ENROLL_FEATURE));
    let reply = app
        .oneshot(request("POST", "/v2/events/reports/enroll"))
        .await
        .unwrap();
    assert_eq!(reply.status(), 404);
}

#[tokio::test]
async fn bearer_auth_middleware_protects_v1_http_and_ws_while_leaving_health_open() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = vapord::http::serve_tcp_with_auth_and_shutdown(
            listener,
            state,
            Some("super-secret-token".to_string()),
            std::future::pending(),
        )
        .await;
    });

    // Public health endpoints remain open without Authorization.
    let (status, _) = http_request(addr, "GET", "/v1/health", None).await;
    assert_eq!(status, 200);
    let (status, _) = http_request(addr, "GET", "/healthz", None).await;
    assert_eq!(status, 200);

    // Protected HTTP endpoint without token -> 401.
    let (status, _) = http_request(addr, "GET", "/v1/snapshot", None).await;
    assert_eq!(status, 401);

    // Protected HTTP endpoint with wrong token -> 401.
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            format!(
                "GET /v1/snapshot HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer wrong\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    assert!(String::from_utf8_lossy(&raw).starts_with("HTTP/1.1 401 "));

    // Protected HTTP endpoint with valid token -> 200.
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            format!(
                "GET /v1/snapshot HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer super-secret-token\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    assert!(String::from_utf8_lossy(&raw).starts_with("HTTP/1.1 200 "));

    // Protected WS endpoint without token -> 401.
    let mut ws_unauth = TcpStream::connect(addr).await.unwrap();
    ws_unauth
        .write_all(
            format!(
                "GET /v1/events HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    // Rejected upgrades remain ordinary keep-alive HTTP connections. Read the
    // response header instead of waiting forever for the server to close it.
    let mut raw = [0u8; 512];
    let n = tokio::time::timeout(Duration::from_secs(2), ws_unauth.read(&mut raw))
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&raw[..n]).starts_with("HTTP/1.1 401 "));

    // Protected WS endpoint with valid token -> 101 Switching Protocols.
    let mut ws_auth = TcpStream::connect(addr).await.unwrap();
    ws_auth
        .write_all(
            format!(
                "GET /v1/events HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer super-secret-token\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut hdr_buf = [0u8; 256];
    let n = ws_auth.read(&mut hdr_buf).await.unwrap();
    assert!(String::from_utf8_lossy(&hdr_buf[..n]).starts_with("HTTP/1.1 101 "));

    handle.abort();
}

#[tokio::test]
async fn a_failed_wrapper_launch_settles_only_the_session_that_never_attached() {
    let (task, live) = (launching("one", "first"), launching("two", "second"));
    let mock = Arc::new(MockRexClient::new());
    let (_dir, state) = state_with("launch-failure", &mock, &[task.clone(), live.clone()]);
    attach(&state, &live, "running").await;
    let (addr, server) = spawn_test_server(state.clone()).await;
    for id in [&task.id, &task.id, &live.id] {
        let path = format!("/v1/tasks/{id}/launch-failed");
        let (status, _) = http_request(addr, "POST", &path, None).await;
        assert_eq!(status, 204);
    }
    let failed = state.get_task(&task.id).unwrap();
    assert_eq!(failed.state, TaskState::Failed);
    assert!(failed.headline.contains("Open its terminal"));
    // The failure is on disk at once, with the title unchanged.
    let db = state.vapor_store().unwrap();
    let saved = db.get_task(&task.id).unwrap().unwrap();
    assert_eq!(unnamed(saved), unnamed(failed.clone()));
    assert_eq!(failed.prompt, task.prompt);
    assert_eq!(state.get_task(&live.id).unwrap().state, TaskState::Working);
    server.abort();
    let _ = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("the test server did not stop");
}

/// A record without what the namer can change between two reads of it.
fn unnamed(mut task: TaskRecord) -> TaskRecord {
    task.updated_at_secs = 0;
    task
}

/// Attaches a wrapper to `task`, so events for `session` reach it.
async fn attach(state: &DaemonState, task: &TaskRecord, session: &str) {
    state
        .attach_task(
            &task.id,
            AttachTaskRequest {
                native_session_id: None,
                pid: std::process::id(),
                host_id: Some(state.host_id().clone()),
                session_id: SessionId(session.into()),
                account_id: AccountId("claude:work".into()),
                rex_block: task.rex_block.clone(),
            },
        )
        .await
        .unwrap()
        .expect("task exists");
}

fn end_session(state: &DaemonState, session: &str) {
    state.emit_event(PoolEvent::SessionEnded {
        session_id: SessionId(session.into()),
        account_id: AccountId("claude:work".into()),
        provider: ProviderKind::Claude,
        cwd: "/tmp".into(),
        exit_code: 0,
        transcript_path: None,
        duration_secs: 1,
    });
}

fn report_title(state: &DaemonState, session: &str, title: &str) {
    state.emit_event(PoolEvent::SessionTitle {
        session_id: SessionId(session.into()),
        title: title.into(),
    });
}

/// Waits until the task's title is `want`, or fails with what it was.
async fn wait_for_title(state: &DaemonState, id: &str, want: &str) {
    let mut updates = state.subscribe();
    tokio::time::timeout(Duration::from_secs(5), async {
        while state.get_task(id).is_none_or(|task| task.title != want) {
            updates.recv().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "title never became {want:?}; it is {:?}",
            state.get_task(id).map(|task| task.title)
        )
    });
}

#[tokio::test]
async fn focusing_a_pane_refuses_a_stale_block_or_wrapper() {
    let mock = Arc::new(MockRexClient::new());
    let task = launching("one", "review");
    let (_dir, state) = state_with("focus-pane", &mock, std::slice::from_ref(&task));
    let (addr, server) = spawn_test_server(state.clone()).await;
    let stale = format!("/v1/tasks/{}/focus-pane?block=block%3Aold", task.id);
    let (status, _) = http_request(addr, "POST", &stale, None).await;
    assert_eq!(status, 409);
    let target = format!(
        "/v1/tasks/{}/focus-pane?block={}",
        task.id,
        task.rex_block.as_ref().unwrap()
    );
    let (status, _) = http_request(addr, "POST", &format!("{target}&wrapper=stale"), None).await;
    assert_eq!(status, 409);
    assert_eq!(mock.inner.lock().unwrap().focus_calls, 0);
    let (status, body) = http_request(addr, "POST", &target, None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(mock.inner.lock().unwrap().focus_calls, 1);
    let unscoped = format!("/v1/tasks/{}/focus-pane", task.id);
    for invalid in [unscoped, format!("{target}&block=other")] {
        assert_eq!(http_request(addr, "POST", &invalid, None).await.0, 400);
    }
    let competing = claim_existing_pane(&state, task.rex_block.as_deref().unwrap());
    state.adopt_session(competing).await.unwrap();
    assert_eq!(http_request(addr, "POST", &target, None).await.0, 409);
    assert_eq!(mock.inner.lock().unwrap().focus_calls, 1);
    end_session(&state, "successor");
    // Rex lost the block.
    mock.inner.lock().unwrap().live_blocks = Some(Vec::new());
    let (status, body) = http_request(addr, "POST", &target, None).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(mock.inner.lock().unwrap().focus_calls, 2);
    server.abort();
    let _ = server.await;
}

fn claim_existing_pane(state: &DaemonState, block: &str) -> AdoptSessionRequest {
    AdoptSessionRequest {
        native_session_id: None,
        pid: std::process::id(),
        host_id: Some(state.host_id().clone()),
        session_id: SessionId("successor".into()),
        account_id: AccountId("claude:fixture".into()),
        provider: ProviderKind::Claude,
        cwd: "/work/fixture".into(),
        rex_session: Some("rex-sess-1".into()),
        rex_block: Some(block.into()),
    }
}

#[tokio::test]
async fn sessions_never_accept_manual_titles() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let mock = Arc::new(MockRexClient::new());
    let task = launching("one", "router");
    let (_dir, state) = state_with("automatic-title", &mock, std::slice::from_ref(&task));
    let app = vapord::http::router_with_auth(state.clone(), Some("fixture-person".into()));
    for body in [r#"{"title":"My name"}"#, r#"{"title":null}"#] {
        let request = Request::builder()
            .method("POST")
            .uri(format!("/v1/tasks/{}/rename", task.id))
            .header("Content-Type", "application/json")
            .header("Authorization", "Bearer fixture-person")
            .body(Body::from(body))
            .unwrap();
        assert_eq!(app.clone().oneshot(request).await.unwrap().status(), 404);
        assert_eq!(state.get_task(&task.id).unwrap().title, task.title);
    }
}

#[tokio::test]
async fn the_first_terminal_topic_names_the_session() {
    let mock = Arc::new(MockRexClient::new());
    // The start of the prompt is the title until the client names its topic.
    let task = launching("one", "Fix the lint of the router");
    let (_dir, state) = state_with("rename", &mock, std::slice::from_ref(&task));
    attach(&state, &task, "sess-rename").await;

    // The client's own name and an empty title say nothing about the work.
    report_title(&state, "sess-rename", "Claude Code");
    report_title(&state, "sess-rename", "");
    settle().await;
    assert_eq!(state.get_task(&task.id).unwrap().title, task.title);

    // A real title renames the task.
    report_title(&state, "sess-rename", "Router lint cleanup");
    wait_for_title(&state, &task.id, "Router lint cleanup").await;
}

/// A command approval of the wrapper session `session`, under review.
fn reviewing(session: &str) -> vapor_proto::ApprovalRecord {
    vapor_proto::ApprovalRecord {
        approval_id: format!("{session}/1"),
        session_id: SessionId(session.into()),
        provider: ProviderKind::Claude,
        account_id: AccountId("claude:work".into()),
        kind: vapor_proto::ApprovalActionKind::Command,
        summary: "cargo test".into(),
        client_reason: None,
        cwd: "/work/acme-api".into(),
        state: ApprovalState::Reviewing,
        judge: None,
        rationale: None,
        withdrawn_on: None,
        requested_at_secs: 1_765_000_000,
        decided_at_secs: None,
    }
}

/// A limit a session reports keeps its harness out of routing until the reset its meters
/// name, even when the all-model meter says there is room, and a hold placed until a time
/// lifts by itself then.
#[tokio::test]
async fn a_legacy_limit_is_telemetry_and_a_timed_hold_stops_leasing() {
    let dir = unique_temp_dir("limit-seen");
    let state = DaemonState::new(RoutingPolicy::default(), Some(dir.join("pool.json")), None)
        .with_home_dir(dir.to_path_buf());
    let (addr, handle) = spawn_test_server(state.clone()).await;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut acc = make_account("claude:a", ProviderKind::Claude);
    acc.usage = Some(UsageSnapshot {
        observed_at_secs: now,
        five_hour: None,
        weekly: Some(QuotaWindow {
            used: BasisPoints(5_100),
            resets_at_secs: Some(now + 90_000),
            window_secs: 604_800,
        }),
        groups: vec![vapor_proto::QuotaGroup {
            name: "fable".into(),
            models: vec!["fable".into()],
            five_hour: None,
            weekly: Some(QuotaWindow {
                used: BasisPoints(10_000),
                resets_at_secs: Some(now + 80_000),
                window_secs: 604_800,
            }),
        }],
        earned_reset_available: false,
    });
    state.upsert_account(acc).await.unwrap();
    state
        .upsert_account(make_account("claude:b", ProviderKind::Claude))
        .await
        .unwrap();

    let limit = EmitEventRequest {
        event: PoolEvent::LimitHit {
            session_id: SessionId("s1".into()),
            account_id: AccountId("claude:a".into()),
            provider: ProviderKind::Claude,
            reason: "Claude usage limit reached".into(),
            resolved_by_reset: false,
        },
    };
    let (status, _) = http_request(
        addr,
        "POST",
        "/v1/events/emit",
        Some(&serde_json::to_string(&limit).unwrap()),
    )
    .await;
    assert_eq!(status, 204);
    let row = |id: &str| {
        let state = state.clone();
        let id = AccountId(id.into());
        async move {
            state
                .snapshot()
                .await
                .accounts
                .into_iter()
                .find(|a| a.id == id)
                .unwrap()
        }
    };
    assert_eq!(row("claude:a").await.readiness, AccountReadiness::Ready);
    // Restore both forms that an older release could have written.
    let mut a = row("claude:a").await;
    a.readiness = vapor_core::ranking::hold_readiness("maintenance".into(), None);
    state.upsert_account(a).await.unwrap();
    let mut b = row("claude:b").await;
    b.readiness = vapor_core::ranking::hold_readiness("weekly limit".into(), Some(now + 5));
    let held = state.upsert_account(b).await.unwrap();
    assert_eq!(
        vapor_core::ranking::lifts_at(&held.readiness),
        Some(now + 5)
    );
    // Neither takes a session now.
    let req = AcquireLeaseRequest {
        session_id: SessionId("s2".into()),
        host_id: HostId("local".into()),
        provider: ProviderKind::Claude,
        tier: ModelTier::Standard,
        exclude_accounts: vec![],
        allow_model_fallback: true,
        allow_cross_provider: false,
        has_queued_images: false,
        ttl_secs: 60,
    };
    assert_eq!(state.acquire_lease(req).await.unwrap(), None);
    handle.abort();
    let _ = handle.await;
}

#[tokio::test]
async fn harness_health_reports_the_exclusive_slot() {
    let dir = unique_temp_dir("health");
    let state = DaemonState::new(RoutingPolicy::default(), Some(dir.join("pool.json")), None);
    let (addr, server) = spawn_test_server(state.clone()).await;

    let now = DaemonState::now_secs();
    let mut agy_active = AccountRecord {
        facets: Default::default(),
        id: AccountId("antigravity:primary".into()),
        label: "Primary AGY".into(),
        provider: ProviderKind::Antigravity,
        host_id: Some(state.host_id().clone()),
        pinned_host: Some(state.host_id().clone()),
        config_dir: None,
        readiness: AccountReadiness::Ready,
        usage: Some(UsageSnapshot {
            observed_at_secs: now,
            five_hour: Some(QuotaWindow {
                used: BasisPoints::from_percent(90),
                resets_at_secs: Some(now + 3_600),
                window_secs: 18_000,
            }),
            weekly: None,
            groups: vec![],
            earned_reset_available: false,
        }),
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: false,
    };
    vapor_proto::ExclusiveSlotMeta {
        state: vapor_proto::ExclusiveSlotState::Active,
        email: Some("primary@example.com".into()),
        browser_profile: Some("antigravity:primary".into()),
        last_active_at_secs: Some(now),
        last_switch_error: None,
    }
    .apply_to_record(&mut agy_active);

    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/accounts",
        Some(&serde_json::to_string(&agy_active).unwrap()),
    )
    .await;
    assert_eq!(status, 200, "{body}");

    let (status, body) = http_request(addr, "GET", "/v1/accounts/health", None).await;
    assert_eq!(status, 200, "{body}");
    let report: vapor_proto::HealthComparisonReport = serde_json::from_str(&body).unwrap();
    assert_eq!(report.harnesses.len(), 1);
    assert_eq!(
        report.harnesses[0].slot_state,
        Some(vapor_proto::ExclusiveSlotState::Active)
    );
    server.abort();
    let _ = server.await;
}
