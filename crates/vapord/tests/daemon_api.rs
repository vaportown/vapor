// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Integration tests for `vapord` HTTP/1.1, WebSocket, persistence, reaper, and reset hook.

#[cfg(unix)]
mod support;

mod confirmed_focus;
mod event_log;
mod forum_quotes;
mod landings;
mod long_run;
mod notifications;
mod reports;
mod reviewed_sessions;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use vapor_core::{RexBlockSlot, RexSessionInfo, RexWindowInfo, RoutingPolicy, SplitDirection};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, AcquireLeaseRequest, AdoptSessionRequest,
    ApprovalState, AttachTaskRequest, AttentionKind, BasisPoints, ClaimResetResponse,
    ClaimResetStatus, DismissTaskResponse, DispatchRequest, DispatchResponse, EmitEventRequest,
    FocusTaskResponse, HandoffReceipt, HostId, ImportAccountsResponse, Lease, LeaseToken,
    ModelTier, PoolEvent, PoolSnapshot, ProjectInfo, ProviderKind, QuotaWindow,
    RemoveAccountConflict, RemoveAccountResponse, SessionActivity, SessionId, SwapEpoch,
    TaskAttention, TaskOrigin, TaskRecord, TaskState, UsageSnapshot,
};
use vapord::http::{
    HealthResponse, ReleaseLeaseRequest, ReleaseLeaseResponse, RenewLeaseRequest,
    RenewLeaseResponse, serve_tcp,
};
use vapord::plugins::PluginRegistry;
use vapord::rex_client::{BlockProcess, RexClient, RexSpawnResult, locate_focus_target};
use vapord::state::{DaemonState, FocusError};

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
    let handle = tokio::spawn(async move {
        let _ = serve_tcp(listener, state).await;
    });
    (addr, handle)
}

/// Minimal raw HTTP/1.1 client over `TcpStream` (no `reqwest` dependency needed).
async fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.expect("connect to vapord");
    let req = match body {
        Some(payload) => format!(
            "{method} {path} HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n\
             {payload}",
            payload.len()
        ),
        None => format!(
            "{method} {path} HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Connection: close\r\n\r\n"
        ),
    };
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
            "pool.json" | "vapor.db" | "vapor.db-shm" | "vapor.db-wal" | "vapor.db.session-views"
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
    [ "$CLAUDE_CONFIG_DIR" = "$HOME/.claude" ] || exit 1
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
            ("POST", "/hold"),
            ("POST", "/unhold"),
            ("POST", "/claim-reset"),
            ("DELETE", ""),
        ] {
            let path = format!("/v1/accounts/antigravity:a{suffix}{query}");
            statuses.push(http_request(addr, method, &path, Some(body)).await.0);
        }
        assert_eq!(statuses, [expected; 4], "{query} {body}");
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
        200,
    );
    for (method, suffix, body) in [
        ("POST", "/hold", r#"{"hostId":"desk:2","reason":"review"}"#),
        ("POST", "/unhold", r#"{"host_id":"desk:2"}"#),
        ("POST", "/claim-reset", r#"{"hostId":"desk:2"}"#),
        ("DELETE", "", r#"{"host_id":"desk:2"}"#),
    ] {
        let (status, response) =
            http_request(addr, method, &format!("{path}{suffix}"), Some(body)).await;
        assert_eq!(status, 200, "{method} {suffix} {response}");
        if suffix == "/hold" {
            let account: AccountRecord = serde_json::from_str(&response).unwrap();
            assert_eq!(
                account.readiness,
                AccountReadiness::Held {
                    reason: "review".into()
                }
            );
        }
    }
    assert!(state.snapshot().await.accounts.is_empty());
    server.abort();
}

#[tokio::test]
async fn hold_unhold_and_claim_reset_require_the_addressed_host() {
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
        for action in ["hold?", "unhold?", "claim-reset?by=person&"] {
            let path = format!("/v1/accounts/antigravity:a/{action}{target}");
            statuses.push(http_request(addr, "POST", &path, None).await.0);
        }
        assert_eq!(statuses, [expected; 3], "{target}");
    }
    assert_eq!(state.snapshot().await.accounts, before);
    assert!(events.is_empty());

    for action in ["hold?host_id=desk%3A2", "unhold?hostId=desk:2"] {
        let path = format!("/v1/accounts/antigravity:a/{action}");
        assert_eq!(http_request(addr, "POST", &path, None).await.0, 200);
    }
    for query in [
        "",
        "?host_id=desk:2&by=person",
        "?by=person&session=&host_id=desk:2",
    ] {
        let path = format!("/v1/accounts/antigravity:a/claim-reset{query}");
        let (status, body) = http_request(addr, "POST", &path, None).await;
        assert_eq!(status, 200, "{body}");
        let claim: ClaimResetResponse = serde_json::from_str(&body).unwrap();
        assert_eq!(claim.status, ClaimResetStatus::Unavailable);
    }
    for query in ["by=person&by=session", "session=&session=wrap"] {
        let path = format!("/v1/accounts/antigravity:a/claim-reset?host_id=desk:2&{query}");
        assert_eq!(http_request(addr, "POST", &path, None).await.0, 400);
    }
    server.abort();
}

#[tokio::test]
async fn hold_unhold_and_delete_account_endpoints() {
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

    // Hold with omitted body -> default reason "held by operator", preserves usage.
    let (status, body) = http_request(addr, "POST", "/v1/accounts/claude:a/hold", None).await;
    assert_eq!(status, 200);
    let held: AccountRecord = serde_json::from_str(&body).expect("parse held");
    assert_eq!(
        held.readiness,
        AccountReadiness::Held {
            reason: "held by operator".to_string()
        }
    );
    assert_eq!(held.usage, acc.usage);
    let ev = rx.recv().await.unwrap();
    assert!(matches!(
        ev,
        PoolEvent::AccountUpdated(a) if a.readiness == AccountReadiness::Held { reason: "held by operator".into() }
    ));

    // Hold with explicit reason.
    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/accounts/claude:a/hold",
        Some(r#"{"reason":"quota audit"}"#),
    )
    .await;
    assert_eq!(status, 200);
    let held2: AccountRecord = serde_json::from_str(&body).expect("parse held2");
    assert_eq!(
        held2.readiness,
        AccountReadiness::Held {
            reason: "quota audit".to_string()
        }
    );
    assert_eq!(held2.usage, acc.usage);
    let _ = rx.recv().await;

    // Unhold -> Ready, preserves usage.
    let (status, body) = http_request(addr, "POST", "/v1/accounts/claude:a/unhold", None).await;
    assert_eq!(status, 200);
    let unheld: AccountRecord = serde_json::from_str(&body).expect("parse unheld");
    assert_eq!(unheld.readiness, AccountReadiness::Ready);
    assert_eq!(unheld.usage, acc.usage);
    let _ = rx.recv().await;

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
    lose_resume_reply: Option<bool>,
    unconfirmed_resumes: std::collections::HashMap<String, RexSpawnResult>,
    resume_lookup_unavailable: bool,
    reject_new_session: bool,
    inspect_launch: Option<vapor_store::VaporStore>,
    sessions: Vec<RexSessionInfo>,
    next_id: usize,
    focus_calls: Vec<(String, Option<String>, Option<String>)>,
    focus_hold: Option<(
        tokio::sync::oneshot::Sender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
    /// Each relabel as (block, label).
    renames: Vec<(String, String)>,
    closed: Vec<String>,
    block_pid: Option<u32>,
    hold_after_close: bool,
    inspect_receipt: Option<(
        tokio::sync::oneshot::Sender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
    close_receipt: Option<(
        tokio::sync::oneshot::Sender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
    /// Blocks whose program has ended.
    exited: Vec<String>,
    /// Blocks Rex has, when a test asks for pane presence; `None` answers "cannot say".
    live_blocks: Option<Vec<String>>,
    /// Each key press as (block, key).
    keys: Vec<(String, String)>,
}

fn full_window_slot(block_id: &str) -> RexBlockSlot {
    RexBlockSlot {
        block_id: block_id.to_string(),
        x: 0,
        y: 0,
        w: 1000,
        h: 1000,
        reusable: false,
    }
}

/// A Rex client that opens no pane and starts no program: every launch is
/// refused. The trigger, event log, and report tests run their daemons with it,
/// so nothing they do can reach a terminal or a client.
struct RefusingRex;

impl RexClient for RefusingRex {
    fn list_sessions(&self) -> Result<Vec<RexSessionInfo>, String> {
        Ok(Vec::new())
    }
    fn create_session(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        Err("this test opens no pane".into())
    }
    fn create_window(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        Err("this test opens no pane".into())
    }
    fn split_block(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: SplitDirection,
        _: &str,
        _: &str,
        _: &str,
        _: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        Err("this test opens no pane".into())
    }
    fn focus_block(
        &self,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
    ) -> Result<FocusTaskResponse, String> {
        Err("this test opens no pane".into())
    }
}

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
    fn list_sessions(&self) -> Result<Vec<RexSessionInfo>, String> {
        Ok(Vec::new())
    }
    fn create_session(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        Err("this test opens no pane".into())
    }
    fn create_window(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        Err("this test opens no pane".into())
    }
    fn split_block(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: SplitDirection,
        _: &str,
        _: &str,
        _: &str,
        _: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        Err("this test opens no pane".into())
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
    let (state, ids, started, release) = held_focus_state(&["blk-a", "blk-b", "blk-c"]).await;
    let app = vapord::http::router(state);
    let post = |id: &str| {
        let request = axum::http::Request::post(format!("/v1/tasks/{id}/focus"))
            .body(axum::body::Body::empty())
            .unwrap();
        let app = app.clone();
        tokio::spawn(async move { app.oneshot(request).await.unwrap() })
    };

    let first = post(&ids[0]);
    settle().await;
    assert_eq!(
        started.recv_timeout(Duration::from_secs(10)).unwrap(),
        "blk-a"
    );
    let second = post(&ids[1]);
    settle().await;
    let third = post(&ids[2]);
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
    fn list_sessions(&self) -> Result<Vec<RexSessionInfo>, String> {
        Ok(self.inner.lock().unwrap().sessions.clone())
    }

    fn find_unconfirmed_resume(&self, task_id: &str) -> Result<Option<RexSpawnResult>, String> {
        let state = self.inner.lock().unwrap();
        if state.resume_lookup_unavailable {
            return Err("Rex could not check the pane".into());
        }
        Ok(state.unconfirmed_resumes.get(task_id).cloned())
    }

    fn spawn_resumed_task(
        &self,
        plan: &vapor_core::RoutePlan,
        task_id: &str,
    ) -> Result<RexSpawnResult, String> {
        let lose_reply = self.inner.lock().unwrap().lose_resume_reply.take();
        if lose_reply == Some(false) {
            return Err("Rex did not answer in time".into());
        }
        let launched = self.create_session(
            &plan.session_label,
            &plan.cwd,
            &plan.window_label,
            &plan.pane_label,
            task_id,
            ProviderKind::Claude,
        )?;
        if lose_reply == Some(true) {
            self.inner
                .lock()
                .unwrap()
                .unconfirmed_resumes
                .insert(task_id.into(), launched);
            return Err("Rex did not answer in time".into());
        }
        Ok(launched)
    }

    fn create_session(
        &self,
        label: &str,
        cwd: &str,
        window_label: &str,
        _pane_label: &str,
        _task_id: &str,
        _provider: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        let mut st = self.inner.lock().unwrap();
        if st.reject_new_session {
            return Err("Rex rejected the new session".into());
        }
        if let Some(db) = &st.inspect_launch {
            let tasks = db.list_tasks().map_err(|error| error.to_string())?;
            if !tasks
                .iter()
                .any(|task| task.id == _task_id && task.state == TaskState::Launching)
            {
                return Err("missing durable launch intent".into());
            }
        }
        st.next_id += 1;
        let sess_id = format!("rex-sess-{}", st.next_id);
        let win_id = format!("rex-win-{}", st.next_id);
        let blk_id = format!("rex-blk-{}", st.next_id);
        st.sessions.push(RexSessionInfo {
            id: sess_id.clone(),
            label: label.to_string(),
            cwd: Some(cwd.to_string()),
            windows: vec![RexWindowInfo {
                slots: vec![full_window_slot(&blk_id)],
                id: win_id.clone(),
                label: Some(window_label.to_string()),
                block_ids: vec![blk_id.clone()],
            }],
        });
        Ok(RexSpawnResult {
            session_id: sess_id,
            window_id: Some(win_id),
            block_id: Some(blk_id),
        })
    }

    fn create_window(
        &self,
        session_id: &str,
        _cwd: &str,
        window_label: &str,
        _pane_label: &str,
        _task_id: &str,
        _provider: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        let mut st = self.inner.lock().unwrap();
        st.next_id += 1;
        let win_id = format!("rex-win-{}", st.next_id);
        let blk_id = format!("rex-blk-{}", st.next_id);
        let sess = st
            .sessions
            .iter_mut()
            .find(|s| s.id == session_id)
            .ok_or_else(|| format!("missing session {session_id}"))?;
        sess.windows.push(RexWindowInfo {
            slots: vec![full_window_slot(&blk_id)],
            id: win_id.clone(),
            label: Some(window_label.to_string()),
            block_ids: vec![blk_id.clone()],
        });
        Ok(RexSpawnResult {
            session_id: session_id.to_string(),
            window_id: Some(win_id),
            block_id: Some(blk_id),
        })
    }

    fn split_block(
        &self,
        session_id: &str,
        window_id: &str,
        anchor_block_id: &str,
        direction: SplitDirection,
        _cwd: &str,
        _pane_label: &str,
        _task_id: &str,
        _provider: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        let mut st = self.inner.lock().unwrap();
        st.next_id += 1;
        let blk_id = format!("rex-blk-{}", st.next_id);
        let sess = st
            .sessions
            .iter_mut()
            .find(|s| s.id == session_id)
            .ok_or_else(|| format!("missing session {session_id}"))?;
        let win = sess
            .windows
            .iter_mut()
            .find(|w| w.id == window_id)
            .ok_or_else(|| format!("missing window {window_id}"))?;
        // As Rex does: the anchor keeps the left or top half, and the new block follows it
        // in layout order.
        assert!(win.block_ids.iter().any(|id| id == anchor_block_id));
        let Some(at) = win
            .slots
            .iter()
            .position(|slot| slot.block_id == anchor_block_id)
        else {
            // A window set up without a layout: only the order of blocks is known.
            win.block_ids.push(blk_id.clone());
            return Ok(RexSpawnResult {
                session_id: session_id.to_string(),
                window_id: Some(window_id.to_string()),
                block_id: Some(blk_id),
            });
        };
        let old = win.slots[at].clone();
        let keep = |span: u16| span * (100 - direction.added_percent()) / 100;
        let (kept, added) = match direction {
            SplitDirection::Right | SplitDirection::RightTwoThirds => (
                RexBlockSlot {
                    w: keep(old.w),
                    ..old.clone()
                },
                RexBlockSlot {
                    block_id: blk_id.clone(),
                    x: old.x + keep(old.w),
                    w: old.w - keep(old.w),
                    ..old.clone()
                },
            ),
            SplitDirection::Below | SplitDirection::BelowTwoThirds => (
                RexBlockSlot {
                    h: keep(old.h),
                    ..old.clone()
                },
                RexBlockSlot {
                    block_id: blk_id.clone(),
                    y: old.y + keep(old.h),
                    h: old.h - keep(old.h),
                    ..old.clone()
                },
            ),
        };
        win.slots[at] = kept;
        win.slots.insert(at + 1, added);
        win.block_ids = win.slots.iter().map(|slot| slot.block_id.clone()).collect();
        Ok(RexSpawnResult {
            session_id: session_id.to_string(),
            window_id: Some(window_id.to_string()),
            block_id: Some(blk_id),
        })
    }

    fn focus_exact_block(&self, block: &str) -> Result<FocusTaskResponse, String> {
        self.focus_block("", None, Some(block))
    }

    fn focus_block(
        &self,
        rex_session: &str,
        rex_window: Option<&str>,
        rex_block: Option<&str>,
    ) -> Result<FocusTaskResponse, String> {
        self.inner.lock().unwrap().focus_calls.push((
            rex_session.to_string(),
            rex_window.map(ToString::to_string),
            rex_block.map(ToString::to_string),
        ));
        let hold = self.inner.lock().unwrap().focus_hold.take();
        if let Some((started, release)) = hold {
            let _ = started.send(());
            release
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| "Focus test timed out")?;
        }
        let sessions = self.inner.lock().unwrap().sessions.clone();
        let target = locate_focus_target(&sessions, rex_session, rex_window, rex_block);
        Ok(FocusTaskResponse {
            focused_block: target.block_id.is_some(),
            needs_app_activate: true,
            rex_session: target.session_id.unwrap_or_else(|| rex_session.to_string()),
            rex_window: target
                .window_id
                .or_else(|| rex_window.map(ToString::to_string)),
            rex_block: target
                .block_id
                .or_else(|| rex_block.map(ToString::to_string)),
            rex_session_label: target.session_label,
        })
    }

    fn block_process(
        &self,
        _session_id: &str,
        block_id: &str,
    ) -> Result<Option<BlockProcess>, String> {
        let st = self.inner.lock().unwrap();
        let exited = st.exited.iter().any(|b| b == block_id);
        Ok(Some(if exited {
            BlockProcess::Exited
        } else {
            BlockProcess::Running
        }))
    }

    fn present_panes<'a>(
        &'a self,
        panes: &'a [vapord::rex_client::RexPane],
    ) -> vapord::rex_client::PaneUpdate<'a> {
        Box::pin(async move {
            self.inner.lock().unwrap().renames.extend(
                panes
                    .iter()
                    .filter_map(|pane| Some((pane.block.clone(), pane.title.clone()?))),
            );
            vapord::rex_client::PaneLabels {
                written: (0..panes.len())
                    .filter(|&i| panes[i].title.is_some())
                    .collect(),
                ..Default::default()
            }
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
        for session in &mut st.sessions {
            for window in &mut session.windows {
                window.slots.retain(|slot| slot.block_id != block_id);
                window.block_ids.retain(|id| id != block_id);
            }
        }
        Ok(())
    }
}

#[tokio::test]
async fn dispatch_attach_focus_events_dismiss_and_projects_lifecycle() {
    let dir = unique_temp_dir("dispatch-lifecycle");
    let home = dir.join("home");
    let vapor_repo = home.join("src").join("vapor");
    std::fs::create_dir_all(vapor_repo.join(".git")).unwrap();
    let state_path = dir.join("pool.json");

    let mock_rex = Arc::new(MockRexClient::new());
    let state = DaemonState::load_or_new(RoutingPolicy::default(), Some(state_path.clone()), None)
        .unwrap()
        .with_home_dir(home.clone())
        .with_rex_client(mock_rex.clone());
    let mut rx = state.subscribe();
    let attach_host = state.host_id().clone();
    let (addr, handle) = spawn_test_server(state).await;

    // 1. GET /v1/projects discovers ~/src/vapor before any Rex session is open.
    let (status, body) = http_request(addr, "GET", "/v1/projects", None).await;
    assert_eq!(status, 200);
    let projects: Vec<ProjectInfo> = serde_json::from_str(&body).expect("parse projects");
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].name, "vapor");
    assert!(!projects[0].active_rex_session);

    // 2. First dispatch creates a new Rex session in window "ci".
    let req1 = DispatchRequest {
        host_id: None,
        prompt: {
            let prefix = "    @vapor fix ci lint errors\n";
            let padding =
                "\\".repeat(vapor_core::dispatch::MAX_DIRECT_PROMPT_BYTES - prefix.len() - 1);
            format!("{prefix}{padding}\n")
        },
        project: None,
        cwd: None,
        provider: Some(ProviderKind::Claude),
    };
    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/dispatch",
        Some(&serde_json::to_string(&req1).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let resp1: DispatchResponse = serde_json::from_str(&body).expect("parse dispatch 1");
    assert_eq!(resp1.task.project, "vapor");
    assert_eq!(resp1.task.title, "fix-ci-lint");
    assert_eq!(resp1.task.state, TaskState::Launching);
    assert_eq!(resp1.task.rex_session, "rex-sess-1");
    assert_eq!(resp1.task.rex_window.as_deref(), Some("rex-win-1"));
    assert_eq!(resp1.task.rex_block.as_deref(), Some("rex-blk-1"));

    // WebSocket/broadcast receives TaskUpdated.
    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev, PoolEvent::TaskUpdated(t) if t.id == resp1.task.id));

    // GET /v1/projects now marks vapor as active_rex_session = true.
    let (status, body) = http_request(addr, "GET", "/v1/projects", None).await;
    assert_eq!(status, 200);
    let projects: Vec<ProjectInfo> = serde_json::from_str(&body).expect("parse projects 2");
    assert!(projects[0].active_rex_session);

    // 3. A second dispatch opens its own pane in the same Rex session.
    let req2 = DispatchRequest {
        host_id: None,
        prompt: "@vapor run test suite".to_string(),
        project: None,
        cwd: None,
        provider: Some(ProviderKind::Codex),
    };
    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/dispatch",
        Some(&serde_json::to_string(&req2).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let resp2: DispatchResponse = serde_json::from_str(&body).expect("parse dispatch 2");
    assert_eq!(resp2.task.rex_session, "rex-sess-1");
    assert_eq!(resp2.task.rex_block.as_deref(), Some("rex-blk-2"));
    let _ = rx.recv().await;

    // 4. A third dispatch names no client and opens another pane.
    let req3 = DispatchRequest {
        host_id: None,
        prompt: "@vapor check build release".to_string(),
        project: None,
        cwd: None,
        provider: None,
    };
    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/dispatch",
        Some(&serde_json::to_string(&req3).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let resp3: DispatchResponse = serde_json::from_str(&body).expect("parse dispatch 3");
    assert_eq!(resp3.task.rex_session, "rex-sess-1");
    assert_eq!(resp3.task.rex_block.as_deref(), Some("rex-blk-3"));
    let _ = rx.recv().await;

    // 5. GET /v1/tasks lists all 3 tasks; GET /v1/tasks/{id} returns task 1.
    let (status, body) = http_request(addr, "GET", "/v1/tasks", None).await;
    assert_eq!(status, 200);
    let tasks: Vec<TaskRecord> = serde_json::from_str(&body).expect("parse tasks");
    assert_eq!(tasks.len(), 3);

    let (status, body) =
        http_request(addr, "GET", &format!("/v1/tasks/{}", resp1.task.id), None).await;
    assert_eq!(status, 200);
    let fetched: TaskRecord = serde_json::from_str(&body).expect("parse task 1");
    assert_eq!(fetched.prompt, req1.prompt);

    // 6. POST /v1/tasks/{id}/attach transitions task 1 to Working.
    let attach = AttachTaskRequest {
        native_session_id: None,
        pid: 9876,
        host_id: Some(attach_host),
        session_id: SessionId("sess-task-1".into()),
        account_id: AccountId("claude:work".into()),
        rex_block: Some("rex-blk-1".into()),
    };
    let (status, body) = http_request(
        addr,
        "POST",
        &format!("/v1/tasks/{}/attach", resp1.task.id),
        Some(&serde_json::to_string(&attach).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let attached: TaskRecord = serde_json::from_str(&body).expect("parse attached");
    assert_eq!(attached.state, TaskState::Working);
    assert_eq!(attached.pid, Some(9876));
    assert_eq!(attached.account_id, Some(AccountId("claude:work".into())));
    let _ = rx.recv().await;

    // 7. LimitHit starts an automatic account switch, so the task keeps working; only a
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
    let (status, body) =
        http_request(addr, "GET", &format!("/v1/tasks/{}", resp1.task.id), None).await;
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
    let (status, body) =
        http_request(addr, "GET", &format!("/v1/tasks/{}", resp1.task.id), None).await;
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
            cwd: vapor_repo.to_string_lossy().into_owned(),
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
    let (status, body) =
        http_request(addr, "GET", &format!("/v1/tasks/{}", resp1.task.id), None).await;
    assert_eq!(status, 200);
    let exited: TaskRecord = serde_json::from_str(&body).unwrap();
    assert_eq!(exited.state, TaskState::Exited);

    // 8. POST /v1/tasks/{id}/focus invokes RexClient::focus_block.
    let (status, body) = http_request(
        addr,
        "POST",
        &format!("/v1/tasks/{}/focus", resp1.task.id),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let focus: FocusTaskResponse = serde_json::from_str(&body).expect("parse focus");
    assert!(focus.focused_block);
    assert!(
        focus.needs_app_activate,
        "the app was not switched, so the caller is told to do it"
    );
    assert_eq!(focus.rex_session, "rex-sess-1");
    assert_eq!(focus.rex_session_label.as_deref(), Some("vapor"));
    assert_eq!(focus.rex_window.as_deref(), Some("rex-win-1"));
    assert_eq!(focus.rex_block.as_deref(), Some("rex-blk-1"));

    // 9. DELETE /v1/tasks/{id} dismisses the task and broadcasts TaskRemoved.
    let (status, body) = http_request(
        addr,
        "DELETE",
        &format!("/v1/tasks/{}", resp1.task.id),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let dismissed: DismissTaskResponse = serde_json::from_str(&body).expect("parse dismiss");
    assert!(dismissed.dismissed);

    let (status, _) =
        http_request(addr, "GET", &format!("/v1/tasks/{}", resp1.task.id), None).await;
    assert_eq!(status, 404);

    // 10. Verify SQLite persistence round-trip beside pool.json.
    assert!(dir.join("vapor.db").is_file());
    let reloaded =
        DaemonState::load_or_new(RoutingPolicy::default(), Some(state_path), None).unwrap();
    assert_eq!(reloaded.list_tasks().len(), 2);

    handle.abort();
    let _ = std::fs::remove_dir_all(&dir);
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
async fn a_dispatched_session_can_register_the_replacement_without_a_receipt() {
    let (_dir, state) = state_with_project("register-switch", &Arc::new(MockRexClient::new()));
    let state = state.with_plugins(PluginRegistry::from_manifests(Vec::new()));
    let mut request = switch_request(&state);
    let mut dispatch = dispatch_req("switch");
    dispatch.provider = Some(request.provider);
    let task = state.dispatch_task(dispatch).await.unwrap().task;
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
async fn the_session_follows_the_committed_client_during_overlapping_leases() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None)
        .with_plugins(PluginRegistry::from_manifests(Vec::new()))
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
    let (status, _) = http_request(
        addr,
        "POST",
        "/v1/sessions/adopt",
        Some(&serde_json::to_string(&adopt("sess-term-2", dead_pid)).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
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
    let (addr, handle) = spawn_test_server(state.clone()).await;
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
    let stale = format!(
        "/v1/tasks/session-sess-idle/close?updated_at={}",
        idle.updated_at_secs.saturating_sub(1)
    );
    let (status, _) = http_request(addr, "POST", &stale, None).await;
    assert_eq!(status, 409);
    assert!(mock_rex.inner.lock().unwrap().closed.is_empty());
    let current = format!(
        "/v1/tasks/session-sess-idle/close?updated_at={}",
        idle.updated_at_secs
    );
    let (status, body) = http_request(addr, "POST", &current, None).await;
    assert_eq!(status, 200, "{body}");
    let task: TaskRecord = serde_json::from_str(&body).expect("parse closed");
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
    let (status, _) =
        http_request(addr, "POST", "/v1/tasks/session-sess-working/close", None).await;
    assert_eq!(status, 409);
    let (status, body) =
        http_request(addr, "POST", "/v1/tasks/session-sess-working/stop", None).await;
    assert_eq!(status, 200, "{body}");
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
    let (status, _) = http_request(addr, "POST", "/v1/tasks/session-sess-idle/stop", None).await;
    assert_eq!(status, 409);
    let (status, _) = http_request(addr, "POST", "/v1/tasks/nope/close", None).await;
    assert_eq!(status, 404);

    handle.abort();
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
    let (addr, server) = spawn_test_server(state.clone()).await;
    let target = serde_json::json!({"action":"archive", "host_id":task.host_id,"session_id":task.session_id, "pid":task.pid,
            "created_at_secs":task.created_at_secs,"updated_at_secs":task.updated_at_secs,"rex_session":task.rex_session,
            "rex_window":task.rex_window,"rex_block":task.rex_block});
    let path = format!("/v1/tasks/{}/archive", task.id);
    let (status, raw) = http_request(addr, "GET", "/v2/meta", None).await;
    assert_eq!(status, 200);
    let meta: vapor_events::Meta = serde_json::from_str(&raw).unwrap();
    assert!(
        meta.features
            .iter()
            .any(|feature| feature.name == "confirmed-session-archive")
    );
    let (status, body) = http_request(addr, "POST", &path, Some(&target.to_string())).await;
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
    let (status, _) = http_request(addr, "POST", &path, Some(&stop.to_string())).await;
    assert_eq!(status, 409);
    assert!(rex.inner.lock().unwrap().keys.is_empty());
    rex.inner.lock().unwrap().block_pid = Some(std::process::id());
    let mut wrong = stop.clone();
    wrong["rex_block"] = "other-block".into();
    assert_eq!(
        http_request(addr, "POST", &path, Some(&wrong.to_string()))
            .await
            .0,
        409
    );
    let (status, body) = http_request(addr, "POST", &path, Some(&stop.to_string())).await;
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
    assert_eq!(
        http_request(addr, "POST", &path, Some(&idle.to_string()))
            .await
            .0,
        409
    );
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
    assert_eq!(
        http_request(addr, "POST", &path, Some(&idle.to_string()))
            .await
            .0,
        409
    );
    assert_eq!(rex.inner.lock().unwrap().closed.len(), 1);
    state.emit_event(PoolEvent::SessionStatus {
        session_id: task.session_id.clone().unwrap(),
        activity: SessionActivity::Idle,
        attention: None,
        detail: None,
    });
    idle["updated_at_secs"] = state.get_task(&task.id).unwrap().updated_at_secs.into();
    let (status, body) = http_request(addr, "POST", &path, Some(&idle.to_string())).await;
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
async fn dispatch_validates_prompt_and_cwd_and_serializes_concurrent_spawns() {
    let dir = unique_temp_dir("dispatch-hardening");
    let home = dir.join("home");
    let vapor_repo = home.join("src").join("vapor");
    std::fs::create_dir_all(vapor_repo.join(".git")).unwrap();

    let mock_rex = Arc::new(MockRexClient::new());
    let state = DaemonState::new(RoutingPolicy::default(), None, None)
        .with_home_dir(home.clone())
        .with_rex_client(mock_rex.clone());
    let (addr, handle) = spawn_test_server(state).await;

    // 1. Empty prompt body after @project prefix -> 400 Bad Request.
    let empty_body_req = DispatchRequest {
        host_id: None,
        prompt: "@vapor   ".to_string(),
        project: None,
        cwd: None,
        provider: None,
    };
    let (status, _) = http_request(
        addr,
        "POST",
        "/v1/dispatch",
        Some(&serde_json::to_string(&empty_body_req).unwrap()),
    )
    .await;
    assert_eq!(status, 400);

    // 2. Non-existent cwd -> 400 Bad Request.
    let bad_cwd_req = DispatchRequest {
        host_id: None,
        prompt: "fix lint".to_string(),
        project: None,
        cwd: Some(dir.join("does-not-exist").to_string_lossy().into_owned()),
        provider: None,
    };
    let (status, _) = http_request(
        addr,
        "POST",
        "/v1/dispatch",
        Some(&serde_json::to_string(&bad_cwd_req).unwrap()),
    )
    .await;
    assert_eq!(status, 400);

    // 3. Concurrent dispatches to the same project/bucket are serialized:
    // 3 concurrent ci tasks must produce 1 session with one group of 3 panes, never 3 sessions.
    let mut futs = Vec::new();
    for idx in 0..3 {
        let req = DispatchRequest {
            host_id: None,
            prompt: format!("@vapor fix ci flake {idx}"),
            project: None,
            cwd: None,
            provider: Some(ProviderKind::Claude),
        };
        let payload = serde_json::to_string(&req).unwrap();
        futs.push(tokio::spawn(async move {
            http_request(addr, "POST", "/v1/dispatch", Some(&payload)).await
        }));
    }
    for fut in futs {
        let (status, _) = fut.await.unwrap();
        assert_eq!(status, 200);
    }

    let sessions = mock_rex.list_sessions().unwrap();
    assert_eq!(
        sessions.len(),
        1,
        "concurrent dispatches must create exactly 1 session, got: {sessions:?}"
    );
    assert_eq!(sessions[0].windows.len(), 1);
    assert_eq!(sessions[0].windows[0].block_ids.len(), 3);

    handle.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ordinary_dispatch_records_work_class_unless_a_provider_is_pinned() {
    use ProviderKind::{Claude, Codex};
    enum Expected {
        Class(&'static str),
        Pin(ProviderKind),
    }
    use Expected::{Class, Pin};

    let home = unique_temp_dir("dispatch-work-class");
    let state_path = home.join("pool.json");
    let state = DaemonState::new(RoutingPolicy::default(), Some(state_path.clone()), None)
        .with_home_dir(home.to_path_buf())
        .with_plugins(PluginRegistry::default())
        .with_rex_client(Arc::new(MockRexClient::new()));
    let mut expected = Vec::new();
    for (prompt, provider, route) in [
        ("Draft release notes", None, Class("taste")),
        ("Review the architecture", None, Class("complex")),
        ("Rename a fixture", None, Class("routine")),
        ("Draft release notes", Some(Codex), Pin(Codex)),
        ("Review the architecture", Some(Claude), Pin(Claude)),
    ] {
        let task = state
            .dispatch_task(DispatchRequest {
                provider,
                ..dispatch_req(prompt)
            })
            .await
            .unwrap()
            .task;
        // The wrapper reads this flag from
        // the task to constrain the first lease, before any limit is reached.
        let initial = matches!(route, Pin(_)).then_some(serde_json::Value::Bool(true));
        assert_eq!(
            task.facets.get("vapor.initial_provider"),
            initial.as_ref(),
            "{prompt}"
        );
        assert_eq!(task.facets["vapor.native_auto_review"], true);
        expected.push((task.id, route));
    }
    drop(state);

    let restored =
        DaemonState::load_or_new(RoutingPolicy::default(), Some(state_path), None).unwrap();
    for (id, route) in expected {
        let task = restored.get_task(&id).expect("persisted dispatch task");
        match route {
            Class(class) => assert_eq!(
                task.facets["vapor.routing"]["work_class"], class,
                "{}",
                task.prompt
            ),
            Pin(provider) => {
                assert_eq!(task.provider, provider, "{}", task.prompt);
                assert_eq!(task.facets["vapor.initial_provider"], true);
                assert!(
                    !task.facets.contains_key("vapor.routing"),
                    "{}",
                    task.prompt
                );
            }
        }
    }
    drop(restored);
    std::fs::remove_dir_all(home).unwrap();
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
async fn projects_and_dispatched_tasks_are_tagged_with_local_host_id() {
    let dir = unique_temp_dir("host-tag");
    let repo_dir = dir.join("src").join("alpha");
    std::fs::create_dir_all(repo_dir.join(".git")).unwrap();

    let mock_rex = Arc::new(MockRexClient::new());
    let state = DaemonState::new(RoutingPolicy::default(), None, None)
        .with_home_dir(dir.to_path_buf())
        .with_host_id(HostId("studio-m4".to_string()))
        .with_rex_client(mock_rex);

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

    assert!(
        state
            .dispatch_task(DispatchRequest {
                prompt: "run tests".to_string(),
                project: None,
                cwd: None,
                provider: None,
                host_id: Some(HostId("another-host".to_string())),
            })
            .await
            .is_err()
    );
    assert!(state.list_tasks().is_empty());

    let resp = state
        .dispatch_task(DispatchRequest {
            prompt: "@alpha run unit tests".to_string(),
            project: None,
            cwd: None,
            provider: Some(ProviderKind::Claude),
            host_id: None,
        })
        .await
        .expect("dispatch");
    assert_eq!(resp.task.host_id, Some(HostId("studio-m4".to_string())));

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

fn dispatch_req(prompt: &str) -> DispatchRequest {
    DispatchRequest {
        host_id: None,
        prompt: prompt.to_string(),
        project: Some("vapor".into()),
        cwd: None,
        provider: Some(ProviderKind::Claude),
    }
}

/// A daemon with a mock Rex and a `~/src/vapor` project to dispatch into.
fn state_with_project(label: &str, mock: &Arc<MockRexClient>) -> (support::TempDir, DaemonState) {
    let dir = unique_temp_dir(label);
    let home = dir.join("home");
    std::fs::create_dir_all(home.join("src").join("vapor").join(".git")).unwrap();
    let state = DaemonState::new(RoutingPolicy::default(), None, None)
        .with_home_dir(home)
        .with_rex_client(mock.clone());
    (dir, state)
}

#[tokio::test]
async fn a_failed_wrapper_launch_settles_only_the_unattached_dispatched_task() {
    let (_dir, state) = state_with_project("launch-failure", &Arc::new(MockRexClient::new()));
    let task = state
        .dispatch_task(dispatch_req("first"))
        .await
        .unwrap()
        .task;
    let live = state
        .dispatch_task(dispatch_req("second"))
        .await
        .unwrap()
        .task;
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
    task.facets.remove("session-art");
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
    let (_dir, state) = state_with_project("focus-pane", &mock);
    let (addr, server) = spawn_test_server(state.clone()).await;
    let task = state
        .dispatch_task(dispatch_req("review"))
        .await
        .unwrap()
        .task;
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
    assert!(mock.inner.lock().unwrap().focus_calls.is_empty());
    let (status, body) = http_request(addr, "POST", &target, None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(mock.inner.lock().unwrap().focus_calls.len(), 1);
    let unscoped = format!("/v1/tasks/{}/focus-pane", task.id);
    for invalid in [unscoped, format!("{target}&block=other")] {
        assert_eq!(http_request(addr, "POST", &invalid, None).await.0, 400);
    }
    let competing = claim_existing_pane(&state, task.rex_block.as_deref().unwrap());
    state.adopt_session(competing).await.unwrap();
    assert_eq!(http_request(addr, "POST", &target, None).await.0, 409);
    assert_eq!(mock.inner.lock().unwrap().focus_calls.len(), 1);
    end_session(&state, "successor");
    // Rex lost the block, but the task and its old tab survived.
    {
        let mut live = mock.inner.lock().unwrap();
        let window = live
            .sessions
            .iter_mut()
            .flat_map(|s| s.windows.iter_mut())
            .find(|w| Some(&w.id) == task.rex_window.as_ref())
            .unwrap();
        window.block_ids = vec!["block:somebody-else".into()];
        window.slots.clear();
    }
    let (status, body) = http_request(addr, "POST", &target, None).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(mock.inner.lock().unwrap().focus_calls.len(), 2);
    let (status, _) =
        http_request(addr, "POST", &format!("/v1/tasks/{}/focus", task.id), None).await;
    assert_eq!(status, 200, "the app can open a surviving tab");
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
    let (_dir, state) = state_with_project("automatic-title", &mock);
    let app = vapord::http::router_with_auth(state.clone(), Some("fixture-person".into()));
    let task = state
        .dispatch_task(dispatch_req("router"))
        .await
        .unwrap()
        .task;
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
#[ignore = "after the timed run: waits for pane synchronization (see long_run)"]
async fn the_first_terminal_topic_names_the_session_and_its_pane() {
    let mock = Arc::new(MockRexClient::new());
    let (_dir, state) = state_with_project("rename", &mock);

    // The launch slug and request fallback agree before the first terminal topic.
    let task = state
        .dispatch_task(dispatch_req("fix-router-lint"))
        .await
        .unwrap()
        .task;
    assert_eq!(task.title, "fix-router-lint");
    attach(&state, &task, "sess-rename").await;

    // The client's own name and an empty title say nothing about the work.
    report_title(&state, "sess-rename", "Claude Code");
    report_title(&state, "sess-rename", "");
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(state.get_task(&task.id).unwrap().title, "fix-router-lint");

    // A real title renames the task, and the pane's label follows.
    report_title(&state, "sess-rename", "Router lint cleanup");
    wait_for_title(&state, &task.id, "Router lint cleanup").await;
    let panes = state.spawn_pane_sync();
    for _ in 0..200 {
        if !mock.inner.lock().unwrap().renames.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        mock.inner.lock().unwrap().renames,
        vec![("rex-blk-1".to_string(), "Router lint cleanup".to_string())]
    );
    panes.abort();
    assert_eq!(
        mock.inner.lock().unwrap().sessions[0].windows[0]
            .label
            .as_deref(),
        Some("ci"),
        "window labels are what routing matches on, and stay"
    );
}

#[tokio::test]
async fn mission_dispatch_records_intent_before_rex_can_start_a_process() {
    let mock = Arc::new(MockRexClient::new());
    let (_home, state) = state_with_project("mission-launch", &mock);
    mock.inner.lock().unwrap().inspect_launch = Some(state.vapor_store().unwrap());
    state
        .dispatch_task(dispatch_req("review the project"))
        .await
        .unwrap();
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

/// A pid no process holds: a child that already exited and was reaped.
fn dead_pid() -> u32 {
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

#[tokio::test]
async fn a_lost_session_needs_a_pane_or_an_attached_wrapper_to_resume() {
    for opened in [None, Some(false), Some(true)] {
        let mock = Arc::new(MockRexClient::new());
        let (_dir, state) = state_with_project("resume-lost-receipt", &mock);
        let id = "0f8e6c1a-1111-4222-8333-444455556666";
        // Keep the opening request and pane slug identical through the failed
        // lookup. Publish a different title during a successful lookup below.
        let original = state
            .dispatch_task(dispatch_req("resume-me"))
            .await
            .unwrap()
            .task;
        state
            .attach_task(
                &original.id,
                AttachTaskRequest {
                    native_session_id: Some(id.into()),
                    pid: dead_pid(),
                    host_id: Some(state.host_id().clone()),
                    session_id: SessionId("original".into()),
                    account_id: AccountId("claude:work".into()),
                    rex_block: None,
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(state.reap_dead_tasks().await.unwrap(), 1);
        {
            let mut rex = mock.inner.lock().unwrap();
            rex.sessions.clear();
            rex.reject_new_session = opened.is_none();
            rex.lose_resume_reply = opened;
        }
        let (addr, server) = spawn_test_server(state.clone()).await;
        let path = format!("/v1/tasks/{}/resume", original.id);
        let (status, body) = http_request(addr, "POST", &path, None).await;
        assert_eq!(status, 502, "opened={opened:?}: {body}");
        let retained = state.get_task(&original.id).unwrap();
        assert_eq!(retained.resumable_conversation(), Some(id));
        assert_eq!(retained.title, "resume-me");
        let pending = state
            .list_tasks()
            .into_iter()
            .find(|t| t.id != original.id)
            .unwrap();
        assert!(!pending.has_launch_evidence());
        assert_eq!(pending.resumable_conversation(), None);
        if opened.is_some() {
            assert_eq!(pending.state, TaskState::Launching);
            mock.inner.lock().unwrap().resume_lookup_unavailable = true;
            let (status, _) = http_request(addr, "POST", &path, None).await;
            assert_eq!(status, 502);
            assert_eq!(state.list_tasks().len(), 2);
            // A lookup that Rex can't answer leaves the original as it was.
            let current = state.get_task(&original.id).unwrap();
            assert_eq!(unnamed(current), unnamed(retained));
            mock.inner.lock().unwrap().resume_lookup_unavailable = false;
        } else {
            assert_eq!(pending.state, TaskState::Failed);
            mock.inner.lock().unwrap().reject_new_session = false;
        }
        // Either entry point can retry. An uncertain attempt must not open
        // a second pane when the first one is present.
        let native = format!("/v1/tasks/{id}/resume");
        let receipt = (opened == Some(true)).then(|| {
            let (started, begun) = tokio::sync::oneshot::channel();
            let (release, finish) = std::sync::mpsc::channel();
            mock.inner.lock().unwrap().inspect_receipt = Some((started, finish));
            (begun, release)
        });
        let rename = async {
            if let Some((begun, release)) = receipt {
                // Rex is checking the pane with the old record in hand. Wait
                // for the new topic to reach the list before it answers.
                begun.await.unwrap();
                state.set_auto_rename_interval_for_test(Duration::ZERO);
                let mut updates = state.subscribe();
                report_title(&state, "original", "Resume queue");
                while state.get_task(&original.id).unwrap().title != "Resume queue" {
                    updates.recv().await.unwrap();
                }
                release.send(()).unwrap();
            }
        };
        let (first, second, renamed) = tokio::join!(
            http_request(addr, "POST", &native, None),
            http_request(addr, "POST", &path, None),
            tokio::time::timeout(Duration::from_secs(5), rename),
        );
        renamed.expect("Rex must check the existing pane while naming finishes");
        for (status, body) in [&first, &second] {
            assert_eq!(*status, 200, "{body}");
        }
        let response = |body: &str| {
            serde_json::from_str::<vapor_proto::ResumeTaskResponse>(body)
                .unwrap()
                .task
        };
        let resumed = response(&first.1);
        assert!(resumed.has_launch_evidence());
        assert_eq!(resumed.id, response(&second.1).id);
        assert_eq!(pending.id == resumed.id, opened == Some(true));
        assert_eq!(mock.inner.lock().unwrap().sessions.len(), 1);
        let closed = state.get_task(&original.id).unwrap();
        assert_eq!(closed.state, TaskState::Exited);
        if opened == Some(true) {
            assert_eq!(closed.title, "Resume queue");
            let saved = state.vapor_store().unwrap().get_task(&original.id).unwrap();
            assert_eq!(saved.unwrap().title, closed.title);
        } else {
            assert_eq!(closed.title, "resume-me");
            let retired = state.get_task(&pending.id).unwrap();
            assert_eq!(retired.state, TaskState::Failed);
            assert_eq!(retired.resumable_conversation(), None);
            let late = state
                .attach_task(
                    &retired.id,
                    AttachTaskRequest {
                        native_session_id: Some(id.into()),
                        pid: std::process::id(),
                        host_id: Some(state.host_id().clone()),
                        session_id: SessionId("too-late".into()),
                        account_id: AccountId("claude:work".into()),
                        rex_block: Some("delayed".into()),
                    },
                )
                .await
                .unwrap();
            assert!(
                late.is_none(),
                "a delayed wrapper cannot start a second conversation"
            );
        }
        // An acknowledged pane can exit before the wrapper registers.
        // Asking through either name must then reach one live replacement.
        mock.inner
            .lock()
            .unwrap()
            .exited
            .push(resumed.rex_block.clone().unwrap());
        let (status, body) = http_request(addr, "POST", &path, None).await;
        assert_eq!(status, 200, "{body}");
        let fresh = response(&body);
        assert_ne!(fresh.id, resumed.id);
        assert!(fresh.has_launch_evidence());
        assert_eq!(
            state.get_task(&resumed.id).unwrap().state,
            TaskState::Exited
        );
        for retry in [&native, &path] {
            let (status, body) = http_request(addr, "POST", retry, None).await;
            assert_eq!(status, 200, "{body}");
            assert_eq!(response(&body).id, fresh.id);
        }
        assert_eq!(mock.inner.lock().unwrap().sessions.len(), 2);
        server.abort();
        let _ = server.await;
    }
}

async fn assert_resume_saved(state: &DaemonState, resumed: &TaskRecord) {
    // The response already commits the launch. Only the automatic title, its
    // update time, and the icon can change while the two reads are in flight.
    fn launch(mut task: TaskRecord) -> TaskRecord {
        task.title.clear();
        task.updated_at_secs = 0;
        task.facets.remove("session-art");
        task
    }

    let db = state.vapor_store().unwrap();
    let expected = launch(resumed.clone());
    let read = || {
        let saved = db.get_task(&resumed.id).unwrap().unwrap();
        let live = state.get_task(&resumed.id).unwrap();
        assert_eq!(launch(saved.clone()), expected);
        assert_eq!(launch(live.clone()), expected);
        (saved, live)
    };
    let (mut saved, mut live) = read();
    // Naming publishes to the session list before its SQLite write finishes.
    // Let the writer finish on its own, then compare every field.
    tokio::time::timeout(Duration::from_secs(5), async {
        while saved != live {
            tokio::task::yield_now().await;
            (saved, live) = read();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("resume did not persist: saved {saved:?}, live {live:?}"));
}

#[tokio::test]
async fn a_session_lost_to_a_reboot_resumes_its_conversation_in_a_new_pane() {
    let (_dir, state) = state_with_project("resume-lost", &Arc::new(MockRexClient::new()));
    let conversation = "0f8e6c1a-1111-4222-8333-444455556666";
    let lost = state
        .dispatch_task(dispatch_req("train the model"))
        .await
        .unwrap()
        .task;
    let plain = state
        .dispatch_task(dispatch_req("no conversation reported"))
        .await
        .unwrap()
        .task;
    for (task, native) in [(&lost, Some(conversation)), (&plain, None)] {
        state
            .attach_task(
                &task.id,
                AttachTaskRequest {
                    native_session_id: native.map(str::to_owned),
                    pid: dead_pid(),
                    host_id: Some(state.host_id().clone()),
                    session_id: SessionId(format!("sess-{}", task.id)),
                    account_id: AccountId("claude:work".into()),
                    rex_block: None,
                },
            )
            .await
            .unwrap()
            .expect("task exists");
    }

    // Naming changes updated_at_secs, which seeds the resume ID. Let it finish
    // before each failure so the two reads agree even across a second boundary.
    wait_for_title(&state, &lost.id, &lost.prompt).await;
    // The machine went down: both wrappers are gone.
    assert_eq!(state.reap_dead_tasks().await.unwrap(), 2);
    let failed = state.get_task(&lost.id).unwrap();
    assert_eq!(failed.state, TaskState::Failed);
    assert_eq!(failed.resumable_conversation(), Some(conversation));
    assert!(failed.headline.contains("vapor sessions resume"));
    assert_eq!(
        state.get_task(&plain.id).unwrap().headline,
        "Session ended unexpectedly"
    );

    let (addr, server) = spawn_test_server(state.clone()).await;
    let path = format!("/v1/tasks/{}/resume", lost.id);
    let (status, body) = http_request(addr, "POST", &path, None).await;
    assert_eq!(status, 200, "{body}");
    let resumed = serde_json::from_str::<vapor_proto::ResumeTaskResponse>(&body)
        .unwrap()
        .task;
    assert_eq!(
        resumed.id,
        format!("{}-resume-{}", lost.id, failed.updated_at_secs)
    );
    assert_eq!(resumed.provider, ProviderKind::Claude);
    assert_eq!(resumed.cwd, failed.cwd);
    // Only a host-issued attempt can rely on registration before launch.
    assert!(resumed.resumes_native_conversation());
    for suffix in ["+1", "01", "1-resume-1", "18446744073709551616", ""] {
        let mut malformed = resumed.clone();
        malformed.id = format!("{}-resume-{suffix}", lost.id);
        assert!(!malformed.resumes_native_conversation(), "{suffix:?}");
    }
    let mut old = resumed.clone();
    old.facets
        .get_mut(vapor_proto::RESUME_FACET)
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("register_before_start");
    assert!(!old.resumes_native_conversation());
    assert_eq!(
        resumed.facets[vapor_proto::RESUME_FACET],
        serde_json::json!({"from": lost.id, "id": conversation, "account_id": "claude:work", "register_before_start": true})
    );
    assert_eq!(
        resumed.facets[vapor_proto::NATIVE_SESSION_FACET]["id"],
        conversation,
        "a resume that never starts can itself be resumed"
    );
    assert_resume_saved(&state, &resumed).await;
    let settled = state.get_task(&lost.id).unwrap();
    assert_eq!(settled.state, TaskState::Exited);
    assert_eq!(settled.headline, format!("Resumed as {}", resumed.id));

    // Asking again answers with the same session; one without a conversation is refused.
    let (status, body) = http_request(addr, "POST", &path, None).await;
    assert_eq!(status, 200, "{body}");
    let again = serde_json::from_str::<vapor_proto::ResumeTaskResponse>(&body).unwrap();
    assert_eq!(again.task.id, resumed.id);
    let (status, body) = http_request(
        addr,
        "POST",
        &format!("/v1/tasks/{}/resume", plain.id),
        None,
    )
    .await;
    assert_eq!(status, 409);
    // The refusal names the way to open that conversation anyway.
    assert!(
        body.contains("vapor claude --resume <conversation-id>"),
        "{body}"
    );
    let (status, _) = http_request(addr, "POST", "/v1/tasks/nope/resume", None).await;
    assert_eq!(status, 404);
    assert_eq!(
        state
            .list_tasks()
            .iter()
            .filter(|t| t.id.contains("-resume-"))
            .count(),
        1,
        "one resumed session"
    );

    wait_for_title(&state, &resumed.id, &resumed.prompt).await;
    // The resumed session's wrapper could not start: it can be resumed in turn.
    let (status, _) = http_request(
        addr,
        "POST",
        &format!("/v1/tasks/{}/launch-failed", resumed.id),
        None,
    )
    .await;
    assert_eq!(status, 204);
    let stalled = state.get_task(&resumed.id).unwrap();
    assert_eq!(stalled.state, TaskState::Failed);
    assert_eq!(stalled.resumable_conversation(), Some(conversation));
    assert!(
        stalled.headline.contains("Could not resume"),
        "{}",
        stalled.headline
    );
    let retry = format!("/v1/tasks/{}/resume", resumed.id);
    let ((status, body), (other_status, other_body)) = tokio::join!(
        http_request(addr, "POST", &retry, None),
        http_request(addr, "POST", &retry, None),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(other_status, 200, "{other_body}");
    let retried = serde_json::from_str::<vapor_proto::ResumeTaskResponse>(&body)
        .unwrap()
        .task;
    let other = serde_json::from_str::<vapor_proto::ResumeTaskResponse>(&other_body)
        .unwrap()
        .task;
    assert_eq!(other.id, retried.id);
    assert_eq!(
        state
            .list_tasks()
            .iter()
            .filter(|task| task.id.contains("-resume-"))
            .count(),
        2,
        "one replacement for each of the two failed wrappers"
    );
    assert_ne!(
        retried.id, stalled.id,
        "a failed wrapper cannot resume itself"
    );
    assert_eq!(retried.state, TaskState::Launching);
    assert_eq!(
        retried.facets[vapor_proto::RESUME_FACET]["from"],
        stalled.id
    );
    let mut suffix = stalled.updated_at_secs;
    if format!("{}-resume-{suffix}", lost.id) == stalled.id {
        suffix = suffix.wrapping_add(1);
    }
    assert_eq!(retried.id, format!("{}-resume-{suffix}", lost.id));

    // The next wrapper claims its resume, then fails before spawning Claude.
    // The pane survives. The original session ID must follow this lost claim
    // once and both callers must see the same new attempt.
    state
        .attach_task(
            &retried.id,
            AttachTaskRequest {
                native_session_id: Some(conversation.into()),
                pid: dead_pid(),
                host_id: Some(state.host_id().clone()),
                session_id: SessionId("sess-resume-before-spawn".into()),
                account_id: AccountId("claude:work".into()),
                rex_block: None,
            },
        )
        .await
        .unwrap()
        .unwrap();
    state.task_launch_failed(retried.id.clone()).await.unwrap();
    assert_eq!(state.reap_dead_tasks().await.unwrap(), 1);
    let claimed = state.get_task(&retried.id).unwrap();
    assert_eq!(claimed.resumable_conversation(), Some(conversation));
    let (one, two) = tokio::join!(state.resume_task(&lost.id), state.resume_task(&retried.id));
    let next = one.unwrap().unwrap();
    assert_ne!(next.id, retried.id);
    assert_eq!(next.id, two.unwrap().unwrap().id);
    assert_eq!(next.state, TaskState::Launching);
    assert_eq!(next.facets[vapor_proto::RESUME_FACET]["from"], retried.id);

    // A session that ended on its own with an error was not lost.
    let ended = state
        .dispatch_task(dispatch_req("exits with an error"))
        .await
        .unwrap()
        .task;
    state
        .attach_task(
            &ended.id,
            AttachTaskRequest {
                native_session_id: Some(conversation.into()),
                pid: std::process::id(),
                host_id: Some(state.host_id().clone()),
                session_id: SessionId("sess-ended".into()),
                account_id: AccountId("claude:work".into()),
                rex_block: None,
            },
        )
        .await
        .unwrap();
    state.emit_event(PoolEvent::SessionEnded {
        session_id: SessionId("sess-ended".into()),
        account_id: AccountId("claude:work".into()),
        provider: ProviderKind::Claude,
        cwd: "/tmp".into(),
        exit_code: 1,
        transcript_path: None,
        duration_secs: 1,
    });
    let ended = state.get_task(&ended.id).unwrap();
    assert_eq!(ended.state, TaskState::Failed);
    assert_eq!(ended.resumable_conversation(), None);
    server.abort();
    let _ = server.await;
}

/// Writes a transcript of Claude conversation `id` that ran in `cwd` under `profile`,
/// last written at `secs`.
fn claude_transcript(profile: &std::path::Path, cwd: &str, id: &str, secs: u64) {
    let path = vapor_providers::claude::conversation_path(profile, cwd, id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        format!("{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"sessionId\":\"{id}\"}}\n"),
    )
    .unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

#[tokio::test]
async fn a_conversation_started_outside_vapor_resumes_by_its_id_in_a_new_pane() {
    let mock = Arc::new(MockRexClient::new());
    let (dir, state) = state_with_project("resume-untracked", &mock);
    let project = dir.join("home").join("src").join("vapor");
    let cwd = project.to_str().unwrap();
    let conversation = "0f8e6c1a-1111-4222-8333-444455556666";
    // Two Claude harnesses keep a copy; the second wrote to it last.
    for (name, secs) in [("a", 100), ("b", 200)] {
        let profile = dir.join(name);
        claude_transcript(&profile, cwd, conversation, secs);
        let mut account = make_account(&format!("claude:{name}"), ProviderKind::Claude);
        account.config_dir = Some(profile.to_string_lossy().into_owned());
        state.upsert_account(account).await.unwrap();
    }

    let (addr, server) = spawn_test_server(state.clone()).await;
    let path = format!("/v1/tasks/{conversation}/resume");
    let (status, body) = http_request(addr, "POST", &path, None).await;
    assert_eq!(status, 200, "{body}");
    let resumed = serde_json::from_str::<vapor_proto::ResumeTaskResponse>(&body)
        .unwrap()
        .task;
    assert_eq!(resumed.id, format!("resume-{conversation}-200"));
    assert_eq!(resumed.provider, ProviderKind::Claude);
    assert_eq!(resumed.cwd, cwd, "the folder its transcript recorded");
    assert!(resumed.rex_block.is_some(), "it opened in its own pane");
    assert!(
        mock.inner
            .lock()
            .unwrap()
            .sessions
            .iter()
            .any(|s| s.cwd.as_deref() == Some(cwd)),
        "the pane opened in the recorded folder"
    );
    assert_eq!(
        resumed.facets[vapor_proto::RESUME_FACET],
        serde_json::json!({"from": conversation, "id": conversation, "account_id": "claude:b"})
    );
    assert_resume_saved(&state, &resumed).await;

    // Asking again answers with the session already open for it.
    let (status, body) = http_request(addr, "POST", &path, None).await;
    assert_eq!(status, 200, "{body}");
    let again = serde_json::from_str::<vapor_proto::ResumeTaskResponse>(&body).unwrap();
    assert_eq!(again.task.id, resumed.id);
    assert_eq!(
        state
            .list_tasks()
            .iter()
            .filter(|t| t.id.starts_with("resume-"))
            .count(),
        1
    );

    // A conversation no profile keeps is not found, and the answer says where Vapor looked.
    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/tasks/0f8e6c1a-9999-4222-8333-444455556666/resume",
        None,
    )
    .await;
    assert_eq!(status, 404);
    assert!(body.contains("every Claude harness"), "{body}");
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn concurrent_resumes_of_a_default_profile_conversation_open_once() {
    let mock = Arc::new(MockRexClient::new());
    let (dir, state) = state_with_project("resume-concurrent-default", &mock);
    let home = dir.join("home");
    let project = home.join("src").join("vapor");
    let cwd = project.to_str().unwrap();
    let id = "0f8e6c1a-1111-4222-8333-444455556666";
    claude_transcript(&home.join(".claude"), cwd, id, 100);
    let mut account = make_account("claude:local", ProviderKind::Claude);
    account.config_dir = Some(dir.join("local-claude").to_string_lossy().into_owned());
    state.upsert_account(account).await.unwrap();
    let (addr, server) = spawn_test_server(state.clone()).await;
    let path = format!("/v1/tasks/{id}/resume");
    let (first, second) = tokio::join!(
        http_request(addr, "POST", &path, None),
        http_request(addr, "POST", &path, None),
    );
    assert_eq!(first.0, 200, "{}", first.1);
    assert_eq!(second.0, 200, "{}", second.1);
    let task_id = |body: &str| {
        serde_json::from_str::<vapor_proto::ResumeTaskResponse>(body)
            .unwrap()
            .task
            .id
    };
    assert_eq!(task_id(&first.1), task_id(&second.1));
    assert_eq!(
        state
            .list_tasks()
            .iter()
            .filter(|task| task.id.starts_with("resume-"))
            .count(),
        1
    );
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn rejected_native_resume_withdraws_the_staged_copy_and_allows_a_retry() {
    let mock = Arc::new(MockRexClient::new());
    mock.inner.lock().unwrap().reject_new_session = true;
    let (dir, state) = state_with_project("resume-rejected-default", &mock);
    let home = dir.join("home");
    let project = home.join("src").join("vapor");
    let cwd = project.to_str().unwrap();
    let id = "0f8e6c1a-1111-4222-8333-444455556666";
    claude_transcript(&home.join(".claude"), cwd, id, 100);
    let enrolled = dir.join("local-claude");
    let mut account = make_account("claude:local", ProviderKind::Claude);
    account.config_dir = Some(enrolled.to_string_lossy().into_owned());
    state.upsert_account(account).await.unwrap();
    let (addr, server) = spawn_test_server(state.clone()).await;
    let path = format!("/v1/tasks/{id}/resume");
    let (status, body) = http_request(addr, "POST", &path, None).await;
    assert_eq!(status, 502, "{body}");
    let placed = vapor_providers::claude::conversation_path(&enrolled, cwd, id);
    assert!(!placed.exists());
    mock.inner.lock().unwrap().reject_new_session = false;
    let (status, body) = http_request(addr, "POST", &path, None).await;
    assert_eq!(status, 200, "{body}");
    assert!(
        placed.is_file(),
        "the accepted launch retains its staged copy"
    );
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn native_resume_recovers_after_a_missing_rex_reply() {
    for pane_opened in [false, true] {
        let mock = Arc::new(MockRexClient::new());
        mock.inner.lock().unwrap().lose_resume_reply = Some(pane_opened);
        let (dir, state) = state_with_project("resume-unconfirmed", &mock);
        let home = dir.join("home");
        let project = home.join("src").join("vapor");
        let cwd = project.to_str().unwrap();
        let id = "0f8e6c1a-1111-4222-8333-444455556666";
        claude_transcript(&home.join(".claude"), cwd, id, 100);
        let mut account = make_account("claude:local", ProviderKind::Claude);
        account.config_dir = Some(dir.join("local-claude").to_string_lossy().into_owned());
        state.upsert_account(account).await.unwrap();
        let (addr, server) = spawn_test_server(state.clone()).await;
        let path = format!("/v1/tasks/{id}/resume");
        let (status, body) = http_request(addr, "POST", &path, None).await;
        assert_eq!(status, 502, "{body}");
        let pending = state
            .list_tasks()
            .into_iter()
            .find(|task| task.state == TaskState::Launching)
            .unwrap();
        assert!(pending.rex_block.is_none());

        mock.inner.lock().unwrap().resume_lookup_unavailable = true;
        let (status, body) = http_request(addr, "POST", &path, None).await;
        assert_ne!(status, 200, "{body}");
        assert_eq!(
            state.get_task(&pending.id).unwrap().state,
            TaskState::Launching
        );
        mock.inner.lock().unwrap().resume_lookup_unavailable = false;

        let (status, body) = http_request(addr, "POST", &path, None).await;
        assert_eq!(
            status, 200,
            "pane opened before timeout={pane_opened}: {body}"
        );
        let resumed: vapor_proto::ResumeTaskResponse = serde_json::from_str(&body).unwrap();
        assert_eq!(resumed.task.id == pending.id, pane_opened);
        assert_eq!(resumed.task.rex_block.as_deref(), Some("rex-blk-1"));
        assert_eq!(mock.inner.lock().unwrap().sessions.len(), 1);

        if pane_opened {
            let copied = "55555555-aaaa-4222-8333-444455556666";
            let mut owner = AttachTaskRequest {
                pid: std::process::id(),
                host_id: Some(state.host_id().clone()),
                session_id: SessionId("first-wrapper".into()),
                account_id: AccountId("claude:local".into()),
                rex_block: Some("rex-blk-1".into()),
                native_session_id: Some(copied.into()),
            };
            assert!(
                state
                    .attach_task(&pending.id, owner.clone())
                    .await
                    .unwrap()
                    .is_some()
            );
            owner.session_id = SessionId("competing-wrapper".into());
            assert!(
                state
                    .attach_task(&pending.id, owner)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        if !pane_opened {
            // A wrapper from an already retired launch can reach the daemon late.
            let req = AttachTaskRequest {
                pid: std::process::id(),
                host_id: Some(state.host_id().clone()),
                session_id: SessionId("late-wrapper".into()),
                account_id: AccountId("claude:local".into()),
                rex_block: Some("late-block".into()),
                native_session_id: Some(id.into()),
            };
            assert!(state.attach_task(&pending.id, req).await.unwrap().is_none());
            assert_eq!(
                state.get_task(&pending.id).unwrap().state,
                TaskState::Failed
            );
        }
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn native_resume_retries_when_the_acknowledged_wrapper_exits_before_registering() {
    let mock = Arc::new(MockRexClient::new());
    let (dir, state) = state_with_project("resume-exited-before-attach", &mock);
    let home = dir.join("home");
    let project = home.join("src").join("vapor");
    let id = "0f8e6c1a-1111-4222-8333-444455556666";
    claude_transcript(&home.join(".claude"), project.to_str().unwrap(), id, 100);
    state
        .upsert_account(make_account("claude:local", ProviderKind::Claude))
        .await
        .unwrap();
    let (addr, server) = spawn_test_server(state.clone()).await;
    let path = format!("/v1/tasks/{id}/resume");
    let (status, body) = http_request(addr, "POST", &path, None).await;
    assert_eq!(status, 200, "{body}");
    let before: vapor_proto::ResumeTaskResponse = serde_json::from_str(&body).unwrap();
    assert!(before.task.session_id.is_none());
    mock.inner
        .lock()
        .unwrap()
        .exited
        .push(before.task.rex_block.unwrap());

    let (status, body) = http_request(addr, "POST", &path, None).await;
    assert_eq!(status, 200, "{body}");
    let after: vapor_proto::ResumeTaskResponse = serde_json::from_str(&body).unwrap();
    assert_ne!(before.task.id, after.task.id);
    assert_eq!(
        state.get_task(&before.task.id).unwrap().state,
        TaskState::Failed
    );
    server.abort();
    let _ = server.await;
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
    state
        .hold_account(&AccountId("claude:a".into()), "maintenance".into())
        .await
        .unwrap();

    // A hold until a time is a state that lifts by itself.
    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/accounts/claude:b/hold",
        Some(&format!(
            r#"{{"reason":"weekly limit","until_secs":{}}}"#,
            now + 5
        )),
    )
    .await;
    assert_eq!(status, 200);
    let held: AccountRecord = serde_json::from_str(&body).unwrap();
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
async fn harness_health_and_pool_horizon_endpoints_report_exclusive_slot_and_pressure() {
    let dir = unique_temp_dir("health-horizon");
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

    let signal = vapor_proto::RecordHealthSignalRequest {
        kind: vapor_proto::HarnessHealthEventKind::LatencyMs,
        value: 1_800,
        recorded_at_secs: Some(now),
    };
    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/accounts/antigravity%3Aprimary/health",
        Some(&serde_json::to_string(&signal).unwrap()),
    )
    .await;
    assert_eq!(status, 200, "{body}");

    let (status, body) = http_request(addr, "GET", "/v1/accounts/health", None).await;
    assert_eq!(status, 200, "{body}");
    let report: vapor_proto::HealthComparisonReport = serde_json::from_str(&body).unwrap();
    assert_eq!(report.harnesses.len(), 1);
    assert_eq!(report.harnesses[0].ttft_p50_ms, Some(1_800));
    assert_eq!(
        report.harnesses[0].slot_state,
        Some(vapor_proto::ExclusiveSlotState::Active)
    );
    assert_eq!(
        report.pool_horizon.pressure,
        vapor_proto::FuelPressureBand::ProtectedReserve
    );
    assert!(!report.pool_horizon.missions_admitted);

    let (status, body) =
        http_request(addr, "GET", "/v1/pool/horizon?provider=antigravity", None).await;
    assert_eq!(status, 200, "{body}");
    let horizon: vapor_proto::PoolFuelHorizon = serde_json::from_str(&body).unwrap();
    assert!(horizon.last_standing_harness);

    server.abort();
    let _ = server.await;
}
