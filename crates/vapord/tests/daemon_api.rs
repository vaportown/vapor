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
mod triggers;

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
    ModelTier, PluginInfo, PoolEvent, PoolSnapshot, ProjectInfo, ProviderKind, QuotaWindow,
    RemoveAccountConflict, RemoveAccountResponse, SessionActivity, SessionId, SwapEpoch,
    TaskAttention, TaskOrigin, TaskRecord, TaskState, UsageSnapshot,
};
use vapord::http::{
    HealthResponse, ReleaseLeaseRequest, ReleaseLeaseResponse, RenewLeaseRequest,
    RenewLeaseResponse, RoutingStatus, serve_tcp,
};
use vapord::plugins::PluginRegistry;
use vapord::rex_client::{BlockProcess, RexClient, RexSpawnResult, locate_focus_target};
use vapord::state::{DaemonState, FocusError};

// macOS can delay a burst of freshly spawned shell fixtures beyond the production
// routing deadline. Limit independent process fixtures, keeping each case's own
// concurrent requests, deadlines, process groups, and receipts intact.
#[cfg(target_os = "macos")]
static NATIVE_FIXTURES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);

/// The tests that need the daemon beside its sandbox helper, as installed. They
/// run together in one copy of this binary in that layout, which the first of them
/// to run here starts; the other waits for its result. The copy fails unless each
/// of them ran in it and passed. Both are ignored, so they run after the timed run.
#[cfg(unix)]
const INSTALLED: [&str; 2] = [
    "dispatch_persists_model_title_and_content_addressed_icon",
    "triggers::a_run_action_runs_its_command_in_the_sandbox_with_the_event_on_stdin",
];
#[cfg(unix)]
static INSTALLED_COPY: tokio::sync::OnceCell<Result<(), String>> =
    tokio::sync::OnceCell::const_new();

/// Outside the installed copy, runs it once for every test in [`INSTALLED`] and
/// returns `true` when each passed there, so the caller returns. Inside the copy,
/// returns `false` and the caller runs its body.
#[cfg(unix)]
pub(crate) async fn ran_in_installed_copy() -> bool {
    if support::in_installed_layout() {
        return false;
    }
    let ran = INSTALLED_COPY
        .get_or_init(|| async {
            // The copy starts native fixtures for each test in it.
            #[cfg(target_os = "macos")]
            let _slots = NATIVE_FIXTURES
                .acquire_many(INSTALLED.len() as u32)
                .await
                .unwrap();
            tokio::task::spawn_blocking(|| support::installed_copy(&INSTALLED))
                .await
                .unwrap_or_else(|err| Err(err.to_string()))
        })
        .await;
    if let Err(failed) = ran {
        panic!("{failed}");
    }
    true
}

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

#[cfg(unix)]
#[tokio::test]
#[ignore = "after the timed run: runs plugin processes (see long_run)"]
async fn plugins_list_and_test_endpoints() {
    #[cfg(target_os = "macos")]
    let _slot = NATIVE_FIXTURES.acquire().await.unwrap();

    let dir = unique_temp_dir("plugins-api");
    let plugin_dir = dir.join("echo-plugin");
    std::fs::create_dir_all(&plugin_dir).unwrap();

    let script = plugin_dir.join("run.sh");
    vapor_test_support::write_executable(
        &script,
        "#!/bin/sh\ncat >/dev/null\nprintf 'hello-from-plugin\\n'\n",
        0o755,
    );

    let manifest = format!(
        "name = \"echo-plugin\"\nmode = \"hook\"\nevents = [\"session_ended\"]\ncommand = [\"/bin/sh\", \"{}\"]\n",
        script.display()
    );
    std::fs::write(plugin_dir.join("plugin.toml"), manifest).unwrap();

    let registry = PluginRegistry::load_from_dir(&dir);
    let state = DaemonState::new(RoutingPolicy::default(), None, None).with_plugins(registry);
    let (addr, handle) = spawn_test_server(state).await;

    // 1. GET /v1/plugins lists our discovered plugin.
    let (status, body) = http_request(addr, "GET", "/v1/plugins", None).await;
    assert_eq!(status, 200);
    let plugins: Vec<PluginInfo> = serde_json::from_str(&body).expect("parse plugins list");
    assert_eq!(plugins[0].name, "builtin:session-namer");
    assert!(plugins[0].builtin && plugins[0].enabled);
    let plugins: Vec<PluginInfo> = plugins.into_iter().filter(|p| !p.builtin).collect();
    assert_eq!(plugins.len(), 1);
    assert_eq!(plugins[0].name, "echo-plugin");
    assert_eq!(plugins[0].events, vec!["session_ended".to_string()]);
    assert!(plugins[0].enabled);
    assert_eq!(plugins[0].last_run_secs, None, "it has not run yet");

    // 2. POST /v1/plugins/echo-plugin/test executes the hook and returns its output.
    let (status, body) = http_request(addr, "POST", "/v1/plugins/echo-plugin/test", None).await;
    assert_eq!(status, 200);
    let resp: serde_json::Value = serde_json::from_str(&body).expect("parse plugin test resp");
    let output = resp["output"].as_str().expect("output string");
    assert!(
        output.contains("hello-from-plugin"),
        "unexpected test output: {output}"
    );

    // 3. Unknown plugin returns 404.
    let (status, _) = http_request(addr, "POST", "/v1/plugins/missing-plugin/test", None).await;
    assert_eq!(status, 404);

    handle.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "after the timed run: runs plugin processes (see long_run)"]
async fn emit_event_broadcasts_over_ws_and_triggers_observer_plugin() {
    #[cfg(target_os = "macos")]
    let _slot = NATIVE_FIXTURES.acquire().await.unwrap();

    let dir = tempfile::tempdir().expect("create private observer directory");
    let plugin_dir = dir.path().join("session-observer");
    std::fs::create_dir_all(&plugin_dir).unwrap();

    let fifo = plugin_dir.join("observed.fifo");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("create observer receipt pipe")
            .success()
    );
    let pipe = tokio::net::unix::pipe::OpenOptions::new();
    let receipt = pipe.open_receiver(&fifo).unwrap();
    // Until the hook opens its end, keep the reader from seeing a premature EOF.
    let _initial_writer = pipe.open_sender(&fifo).unwrap();
    let script = plugin_dir.join("observe.sh");
    // Raw JSON cannot contain NUL. Emit it only after cat has copied all of stdin.
    vapor_test_support::write_executable(
        &script,
        "#!/bin/sh\nexec > observed.fifo\ncat && printf '\\000'\n",
        0o755,
    );

    let manifest = "name = \"session-observer\"\nmode = \"hook\"\nevents = [\"session_ended\"]\ncommand = [\"/bin/sh\", \"observe.sh\"]\n";
    std::fs::write(plugin_dir.join("plugin.toml"), manifest).unwrap();

    let registry = PluginRegistry::load_from_dir(dir.path());
    let state = DaemonState::new(RoutingPolicy::default(), None, None).with_plugins(registry);
    let (addr, handle) = spawn_test_server(state).await;

    // Connect WebSocket listener to /v1/events.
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

    let mut header_buf = Vec::new();
    let mut byte = [0u8; 1];
    while !header_buf.ends_with(b"\r\n\r\n") {
        ws.read_exact(&mut byte).await.expect("read ws header byte");
        header_buf.push(byte[0]);
    }
    let header_str = String::from_utf8(header_buf).expect("utf8 ws upgrade");
    assert!(header_str.starts_with("HTTP/1.1 101"));

    // Drain initial Snapshot frame.
    let first = tokio::time::timeout(Duration::from_secs(2), read_ws_text_frame(&mut ws))
        .await
        .expect("initial snapshot frame");
    let ev1: PoolEvent = serde_json::from_str(&first).expect("parse snapshot");
    assert!(matches!(ev1, PoolEvent::Snapshot(_)));

    // Emit SessionEnded via POST /v1/events/emit.
    let emit_req = EmitEventRequest {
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
        Some(&serde_json::to_string(&emit_req).unwrap()),
    )
    .await;
    assert_eq!(status, 204);

    // 1. WebSocket receives the emitted SessionEnded event.
    let second = tokio::time::timeout(Duration::from_secs(2), read_ws_text_frame(&mut ws))
        .await
        .expect("session_ended frame");
    let ev2: PoolEvent = serde_json::from_str(&second).expect("parse session_ended");
    assert_eq!(ev2, emit_req.event);

    // 2. Observer plugin receives the same event JSON on stdin.
    use tokio::io::{AsyncBufReadExt, BufReader};
    let mut raw = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(10),
        BufReader::new(receipt).read_until(0, &mut raw),
    )
    .await
    .expect("observer did not finish its receipt within 10 seconds")
    .expect("read observer stdin");
    assert_eq!(raw.pop(), Some(0), "missing observer completion marker");
    let observed: PoolEvent = serde_json::from_slice(&raw).expect("parse plugin stdin payload");
    assert_eq!(observed, emit_req.event);

    handle.abort();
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

#[cfg(unix)]
#[tokio::test]
#[ignore = "after the timed run: runs plugin processes (see long_run)"]
async fn claim_reset_dispatches_to_claude_capability_plugin() {
    #[cfg(target_os = "macos")]
    let _slot = NATIVE_FIXTURES.acquire().await.unwrap();

    let Some(dir) = account_fixture_home("claim_reset_dispatches_to_claude_capability_plugin")
    else {
        return;
    };
    let profile = dir.join(".claude");
    std::fs::create_dir_all(&profile).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let session_reset = now + 2 * 3600;
    let hour = (session_reset / 3600) % 24;
    let minute = (session_reset / 60) % 60;
    let meridiem = if hour < 12 { "am" } else { "pm" };
    let clock = format!("{}:{minute:02}{meridiem} (UTC)", (hour + 11) % 12 + 1);
    let weekday = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"]
        [((session_reset / 86_400 + 6) % 7) as usize];
    std::fs::write(dir.join("session-reset"), &clock).unwrap();
    std::fs::write(dir.join("weekly-reset"), format!("{weekday} at {clock}")).unwrap();
    vapor_test_support::write_executable(
        dir.join("fixture-claude"),
        r#"#!/bin/sh
root=${0%/*}
case "$*" in
  "auth status --json")
    [ "$CLAUDE_CONFIG_DIR" = "$root/.claude" ] || exit 1
    echo '{"loggedIn":true,"authMethod":"claude.ai","orgId":"org","email":"seat@example.org"}' ;;
  *"-p /usage")
    session=25
    weekly=25
    [ ! -f "$root/weekly-only" ] || weekly=100
    if [ -f "$root/exhausted" ]; then
      session=100
      weekly=100
      rm "$root/exhausted"
    fi
    printf '{"type":"result","subtype":"success","is_error":false,"num_turns":0,"duration_api_ms":0,"total_cost_usd":0,"result":"Current session: %s%% used · resets %s\\nCurrent week (all models): %s%% used · resets %s"}\n' "$session" "$(cat "$root/session-reset")" "$weekly" "$(cat "$root/weekly-reset")" ;;
  *) exit 1 ;;
esac
"#,
        0o700,
    );
    let plugin_dir = dir.join("claude-reset");
    std::fs::create_dir_all(&plugin_dir).unwrap();

    let script = plugin_dir.join("claim.sh");
    vapor_test_support::write_executable(
        &script,
        r#"#!/bin/sh
cat >/dev/null
printf '{"status":"submitted","reason":"clicked claim","claim_url":"https://claude.ai/settings/usage"}\n'
"#,
        0o755,
    );

    let manifest = format!(
        "name = \"claude-reset\"\nmode = \"hook\"\ncapabilities = [\"claim_reset:claude\"]\ncommand = [\"/bin/sh\", \"{}\"]\n",
        script.display()
    );
    std::fs::write(plugin_dir.join("plugin.toml"), manifest).unwrap();

    let registry = PluginRegistry::load_from_dir(&dir);
    let state = DaemonState::new(RoutingPolicy::default(), None, None).with_plugins(registry);
    let mut events = state.subscribe();
    let (addr, handle) = spawn_test_server(state).await;

    let mut acc = make_account("claude-work", ProviderKind::Claude);
    acc.config_dir = Some(profile.to_string_lossy().into_owned());
    let (status, _) = http_request(
        addr,
        "POST",
        "/v1/accounts",
        Some(&serde_json::to_string(&acc).unwrap()),
    )
    .await;
    assert_eq!(status, 200);

    std::fs::write(dir.join("weekly-only"), "").unwrap();
    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/accounts/claude-work/claim-reset?by=person",
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        serde_json::from_str::<ClaimResetResponse>(&body)
            .unwrap()
            .status,
        ClaimResetStatus::NotClaimed
    );
    std::fs::write(dir.join("exhausted"), "").unwrap();

    let (status, body) =
        http_request(addr, "POST", "/v1/accounts/claude-work/claim-reset", None).await;
    assert_eq!(status, 200);
    let resp: ClaimResetResponse = serde_json::from_str(&body).expect("parse claim reset resp");
    assert_eq!(resp.account_id, AccountId("claude-work".into()));
    assert_eq!(resp.provider, ProviderKind::Claude);
    assert_eq!(resp.status, ClaimResetStatus::Submitted);
    assert_eq!(resp.source, "plugin:claude-reset");
    assert_eq!(
        resp.claim_url.as_deref(),
        Some("https://claude.ai/settings/usage")
    );

    let usage = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let PoolEvent::UsageObserved {
                account_id, usage, ..
            } = events.recv().await.unwrap()
                && account_id.0 == "claude-work"
            {
                return usage;
            }
        }
    })
    .await
    .expect("the submitted claim must refresh usage through the fixture provider");
    assert_eq!(usage.five_hour.unwrap().used, BasisPoints(2500));

    handle.abort();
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
    /// Each split as (anchor block, side the new pane took).
    splits: Vec<(String, SplitDirection)>,
    /// Each relabel as (block, label).
    renames: Vec<(String, String)>,
    closed: Vec<String>,
    /// What Rex reports for a block that holds a saved recovery.
    recovery_views: std::collections::HashMap<String, serde_json::Value>,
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
    process_checks: Vec<String>,
    /// Blocks whose program has ended.
    exited: Vec<String>,
    split_receipt: Option<(
        tokio::sync::oneshot::Sender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
    unexpected_split: Option<RexSpawnResult>,
    restart_anchor_on_split: bool,
    reject_split: bool,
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
        if st.reject_split {
            return Err("Split refused".into());
        }
        if let Some(receipt) = st.unexpected_split.take() {
            return Ok(receipt);
        }
        if let Some((started, finish)) = st.split_receipt.take() {
            drop(st);
            started.send(()).unwrap();
            finish.recv().unwrap();
            st = self.inner.lock().unwrap();
        }
        if st.restart_anchor_on_split {
            st.exited.retain(|id| id != anchor_block_id);
        }
        st.splits.push((anchor_block_id.to_string(), direction));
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
        let mut st = self.inner.lock().unwrap();
        st.process_checks.push(block_id.into());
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
    fn recovery_view(&self, block: &str) -> Option<vapor_providers::rex_recovery::View> {
        let view = self
            .inner
            .lock()
            .unwrap()
            .recovery_views
            .get(block)?
            .clone();
        serde_json::from_value(view).ok()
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
    let view_store = state.vapor_store().unwrap();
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
    // The normal launch, including its initial persisted record, supplies a live view birth.
    use vapor_proto::session_views::{CreateSessionView, PrepareSessionView, SessionViewMode};
    let profile = view_store
        .create_session_view(&CreateSessionView {
            host_id: attach_host.0.clone(),
            project: resp1.task.project.clone(),
            instance_id: "test-view".into(),
        })
        .unwrap()
        .unwrap();
    let prepared = view_store
        .prepare_session_view(
            &PrepareSessionView {
                host_id: attach_host.0.clone(),
                grant_id: profile.grant_id,
                task_id: resp1.task.id.clone(),
                mode: SessionViewMode::Live,
                name: None,
                project_label: None,
            },
            &|_| Ok(true),
        )
        .unwrap()
        .unwrap();
    assert_eq!(prepared.row.name, "Session");
    assert_eq!(prepared.row.status, TaskState::Launching);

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

    // 3. Second dispatch in same bucket ("ci") splits rex-win-1, to the right of the first.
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
    assert_eq!(resp2.task.rex_window.as_deref(), Some("rex-win-1"));
    assert_eq!(resp2.task.rex_block.as_deref(), Some("rex-blk-2"));
    let _ = rx.recv().await;

    // 4. Third dispatch in "ci" joins the same group (four panes fit), below the first.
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
    assert_eq!(resp3.task.rex_window.as_deref(), Some("rex-win-1"));
    assert_eq!(
        mock_rex.inner.lock().unwrap().splits,
        vec![
            ("rex-blk-1".to_string(), SplitDirection::Right),
            ("rex-blk-1".to_string(), SplitDirection::Below),
        ]
    );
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

// spec[verify session.switch.same-session]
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

// spec[verify session.switch.same-session]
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
    // spec[verify timeline.approval.shown]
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
async fn a_session_that_a_signal_ended_keeps_its_recovery_when_its_pane_is_gone() {
    use vapor_providers::rex_recovery::{Checkpoint, Options, Recovery, Server, reference};
    const ID: &str = "12345678-aaaa-4bbb-8ccc-0123456789ab";
    let home = tempfile::tempdir().unwrap();
    let mock_rex = Arc::new(MockRexClient::new());
    let state = DaemonState::new(RoutingPolicy::default(), None, None)
        .with_rex_client(mock_rex.clone())
        .with_home_dir(home.path().to_owned());
    let files = Recovery::new(home.path());
    files.configure(Some(true)).unwrap();
    let server = Server {
        host_id: ID.into(),
        instance_id: ID.into(),
    };
    let mut gone = std::process::Command::new("true").spawn().expect("spawn");
    let dead_pid = gone.id();
    gone.wait().expect("wait");
    // Both wrappers are gone and Rex reports both panes missing. Only one wrapper
    // recorded that a signal ended it; the other pane was closed by a person.
    for (session, block, signal) in [
        ("sess-killed", "blk-killed", Some(15)),
        ("sess-closed", "blk-closed", None),
    ] {
        let account = AccountId("claude:work".into());
        state
            .adopt_session(AdoptSessionRequest {
                native_session_id: None,
                pid: dead_pid,
                host_id: Some(state.host_id().clone()),
                session_id: SessionId(session.into()),
                account_id: account.clone(),
                provider: ProviderKind::Claude,
                cwd: "/work/acme-api".into(),
                rex_session: Some("rex-sess-1".into()),
                rex_block: Some(block.into()),
            })
            .await
            .unwrap();
        files
            .save(&Checkpoint {
                generation: files.settings().unwrap().generation,
                host: state.host_id().clone(),
                session: SessionId(session.into()),
                block: block.into(),
                server: Some(server.clone()),
                replacement: None,
                wrapper: dead_pid,
                wrapper_birth: "first".into(),
                child: dead_pid,
                child_birth: "second".into(),
                saved: 10,
                cwd: "/work/acme-api".into(),
                cwd_key: "folder".into(),
                account,
                provider: ProviderKind::Claude,
                profile_key: "profile".into(),
                conversation: ID.into(),
                relative_file: PathBuf::from(format!("projects/-work/{ID}.jsonl")),
                working: true,
                earlier_terminal: None,
                options: Options::default(),
            })
            .unwrap();
        if let Some(signal) = signal {
            files
                .ended_by_signal(&SessionId(session.into()), dead_pid, signal)
                .unwrap();
        }
        mock_rex.inner.lock().unwrap().recovery_views.insert(
            block.into(),
            serde_json::json!({
                "server": server, "started": "1970-01-01T00:01:40.001Z",
                "missing": true, "pane": null,
            }),
        );
    }
    let saved = |session: &str| files.get(&reference(&SessionId(session.into())));

    assert_eq!(state.reap_dead_tasks().await.unwrap(), 2);
    let killed = state.get_task("session-sess-killed").expect("kept");
    assert_eq!(killed.state, TaskState::Failed);
    assert_eq!(killed.facets[vapor_proto::LOST_FACET]["rex_recovery"], true);
    assert!(saved("sess-killed").is_some(), "the recovery is kept");
    let closed = state.get_task("session-sess-closed").expect("kept");
    assert_eq!(closed.state, TaskState::Exited);
    assert_eq!(closed.headline, "Closed in Rex");
    assert!(
        saved("sess-closed").is_none(),
        "a closed pane is not reopened"
    );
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

// spec[verify session.archive.stop-before-close] spec[verify session.archive.close-owned-pane]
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
    let app = vapord::http::router(state.clone());
    let mut unbound = target.clone();
    unbound.as_object_mut().unwrap().remove("host_id");
    assert_eq!(
        vapord::relay::execute_rpc(&app, "POST", &path, Some(unbound))
            .await
            .0,
        403
    );
    assert_eq!(
        vapord::relay::execute_rpc(&app, "POST", &path, Some(target.clone()))
            .await
            .0,
        200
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
    use ProviderKind::{Antigravity, Codex};
    enum Expected {
        Class(&'static str),
        Pin(ProviderKind),
    }
    use Expected::{Class, Pin};

    let home = unique_temp_dir("dispatch-work-class");
    let config = home.join(".config/vapor");
    std::fs::create_dir_all(&config).unwrap();
    let routing_path = config.join("routing.toml");
    let state_path = home.join("pool.json");
    let state = DaemonState::new(RoutingPolicy::default(), Some(state_path.clone()), None)
        .with_home_dir(home.to_path_buf())
        .with_plugins(PluginRegistry::default())
        .with_rex_client(Arc::new(MockRexClient::new()));
    let mut expected = Vec::new();
    let provider_rule = "[[rules]]\nprompt_contains = ['architecture']\nset_provider = 'codex'";
    let pane_rule = "[[rules]]\nprompt_contains = ['headline']\nset_pane = 'editorial-review'";
    let default = "default_provider = 'antigravity'";
    for (prompt, provider, policy, route) in [
        ("Draft release notes", None, None, Class("taste")),
        ("Review the architecture", None, None, Class("complex")),
        ("Rename a fixture", None, None, Class("routine")),
        ("Draft release notes", Some(Codex), None, Pin(Codex)),
        (
            "Rename a fixture",
            None,
            Some(provider_rule),
            Class("routine"),
        ),
        (
            "Review the architecture",
            None,
            Some(provider_rule),
            Pin(Codex),
        ),
        (
            "Review the architecture",
            Some(ProviderKind::Claude),
            Some(provider_rule),
            Pin(ProviderKind::Claude),
        ),
        ("Polish the headline", None, Some(pane_rule), Class("taste")),
        ("Draft release notes", None, Some(default), Pin(Antigravity)),
    ] {
        if let Some(policy) = policy {
            std::fs::write(&routing_path, policy).unwrap();
        }
        let task = state
            .dispatch_task(DispatchRequest {
                provider,
                ..dispatch_req(prompt)
            })
            .await
            .unwrap()
            .task;
        // spec[ref session.rotation.at-limit] The wrapper reads this flag from
        // the task to constrain the first lease, before any limit is reached.
        let initial = matches!(route, Pin(_)).then_some(serde_json::Value::Bool(true));
        assert_eq!(
            task.facets.get("vapor.initial_provider"),
            initial.as_ref(),
            "{prompt}"
        );
        assert_eq!(task.facets["vapor.native_auto_review"], true);
        if prompt == "Polish the headline" {
            assert_eq!(task.title, "editorial-review");
        }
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
async fn declarative_routing_toml_overrides_window_pane_and_provider() {
    let dir = unique_temp_dir("routing-toml");
    let home = dir.join("home");
    let vapor_repo = home.join("src").join("vapor");
    std::fs::create_dir_all(vapor_repo.join(".git")).unwrap();

    let vapor_cfg_dir = home.join(".config").join("vapor");
    std::fs::create_dir_all(&vapor_cfg_dir).unwrap();
    let routing_toml = vapor_cfg_dir.join("routing.toml");
    std::fs::write(
        &routing_toml,
        r#"
max_panes_per_window = 3

[buckets]
deploy = ["deploy", "helm"]

[[rules]]
project = "vapor"
prompt_contains = ["migration"]
set_window = "db-ops"
set_pane = "run-migration"
set_provider = "codex"
"#,
    )
    .unwrap();

    let mock_rex = Arc::new(MockRexClient::new());
    let state = DaemonState::new(RoutingPolicy::default(), None, None)
        .with_home_dir(home.clone())
        .with_plugins(PluginRegistry::default())
        .with_rex_client(mock_rex.clone());
    let (addr, handle) = spawn_test_server(state).await;

    // 1. GET /v1/routing reports config_path, rule_count, bucket_count, and no plugins.
    let (status, body) = http_request(addr, "GET", "/v1/routing", None).await;
    assert_eq!(status, 200);
    let routing_status: RoutingStatus = serde_json::from_str(&body).expect("parse routing status");
    assert_eq!(
        routing_status.config_path.as_deref(),
        Some(routing_toml.to_string_lossy().as_ref())
    );
    assert_eq!(routing_status.rule_count, 1);
    assert_eq!(routing_status.bucket_count, 1);
    assert_eq!(routing_status.route_dispatch_plugin, None);
    assert_eq!(routing_status.select_account_plugin, None);

    // 2. POST /v1/dispatch matches the rule and overrides window, pane, and provider.
    let req = DispatchRequest {
        host_id: None,
        prompt: "@vapor apply database migration".to_string(),
        project: None,
        cwd: None,
        provider: None,
    };
    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/dispatch",
        Some(&serde_json::to_string(&req).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let resp: DispatchResponse = serde_json::from_str(&body).expect("parse dispatch");
    assert_eq!(resp.task.project, "vapor");
    assert_eq!(resp.task.title, "run-migration");
    assert_eq!(resp.task.provider, ProviderKind::Codex);
    assert_eq!(resp.task.headline, "Launching in vapor/db-ops");

    let sessions = mock_rex.list_sessions().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].label, "vapor");
    assert_eq!(sessions[0].windows[0].label.as_deref(), Some("db-ops"));

    handle.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "after the timed run: runs plugin processes (see long_run)"]
async fn route_dispatch_hook_plugin_overrides_routing_and_is_reported_by_routing_endpoint() {
    #[cfg(target_os = "macos")]
    let _slot = NATIVE_FIXTURES.acquire().await.unwrap();

    use ProviderKind::{Antigravity, Claude, Codex};

    let fixture = tempfile::tempdir().unwrap();
    let dir = fixture.path();
    let home = dir.join("home");
    let project = home.join("src/my-app");
    let alt_repo = home.join("src").join("ops");
    std::fs::create_dir_all(project.join(".git")).unwrap();
    std::fs::create_dir_all(&alt_repo).unwrap();

    let guide = include_str!("../../../docs/programmable-routing.md").replace("\r\n", "\n");
    let example = |fence: &str, key: &str| {
        let mut blocks = guide
            .split(fence)
            .skip(1)
            .map(|rest| rest.split_once("```").expect("closed routing example").0)
            .filter(|block| block.contains(key));
        let body = blocks.next().expect("routing guide example");
        assert!(blocks.next().is_none(), "ambiguous routing example {key}");
        body
    };
    let config = home.join(".config/vapor");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("routing.toml"),
        example("```toml\n", "set_provider = "),
    )
    .unwrap();

    let plugins_dir = dir.join("plugins");
    let plugin_dir = plugins_dir.join("smart-router");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let mut reply: serde_json::Value =
        serde_json::from_str(example("```json\n", r#""window_label":"#)).unwrap();
    reply["session_label"] = "ops".into();
    reply["cwd"] = serde_json::json!(alt_repo);
    std::fs::write(plugin_dir.join("reply.json"), reply.to_string()).unwrap();
    let script_path = plugin_dir.join("route.sh");
    vapor_test_support::write_executable(
        &script_path,
        "#!/bin/sh\ncat > request.json && exec cat reply.json\n",
        0o755,
    );

    std::fs::write(
        plugin_dir.join("plugin.toml"),
        format!(
            r#"
name = "smart-router"
mode = "hook"
capabilities = ["route_dispatch"]
command = ["/bin/sh", "{}"]
timeout_secs = 5
"#,
            script_path.display()
        ),
    )
    .unwrap();

    let registry = PluginRegistry::load_from_dir(&plugins_dir);
    let mock_rex = Arc::new(MockRexClient::new());
    let state = DaemonState::new(RoutingPolicy::default(), None, None)
        .with_home_dir(home.clone())
        .with_plugins(registry)
        .with_rex_client(mock_rex.clone());
    let mut events = state.subscribe();
    let (addr, handle) = spawn_test_server(state).await;

    // Verify GET /v1/routing reports active route_dispatch plugin.
    let (status, body) = http_request(addr, "GET", "/v1/routing", None).await;
    assert_eq!(status, 200);
    let routing_status: RoutingStatus = serde_json::from_str(&body).expect("parse routing status");
    assert_eq!(
        routing_status.route_dispatch_plugin.as_deref(),
        Some("smart-router")
    );

    let dispatch = async |provider| {
        let req = DispatchRequest {
            host_id: None,
            prompt: "Review the migration".into(),
            project: Some("my-app".into()),
            cwd: None,
            provider,
        };
        let request = serde_json::to_string(&req).unwrap();
        let (status, body) = http_request(addr, "POST", "/v1/dispatch", Some(&request)).await;
        assert_eq!(status, 200, "{body}");
        let resp: DispatchResponse = serde_json::from_str(&body).expect("parse dispatch");
        let input: serde_json::Value =
            serde_json::from_slice(&std::fs::read(plugin_dir.join("request.json")).unwrap())
                .unwrap();
        (input, resp.task)
    };
    let pinned = dispatch(Some(Claude)).await;
    let unpinned = dispatch(None).await;
    std::fs::write(config.join("routing.toml"), "").unwrap();
    let (input, hook_only) = dispatch(None).await;
    assert_eq!(input["provider"], Claude.as_str());
    assert_eq!(hook_only.provider, Antigravity);
    assert_eq!(hook_only.facets["vapor.initial_provider"], true);
    assert!(!hook_only.facets.contains_key("vapor.routing"));

    handle.abort();
    // Dispatch starts a name helper after publishing the session. The channel
    // closes when the server and its background work drop their daemon handles.
    tokio::time::timeout(Duration::from_secs(10), async {
        while events.recv().await.is_ok() {}
    })
    .await
    .expect("routing fixture did not shut down");

    // spec[ref routing.plugin.bounded] An explicit provider wins over both
    // the rule and the hook. Their placement choices apply in either case.
    for ((input, task), hook_input, launched, window) in [
        (pinned, Claude, Claude, "release"),
        (unpinned, Codex, Antigravity, "release-2"),
    ] {
        assert_eq!(input["default_plan"]["window_label"], "database");
        assert_eq!(input["provider"], hook_input.as_str());
        assert_eq!(task.provider, launched);
        assert_eq!(task.facets["vapor.initial_provider"], true);
        assert!(!task.facets.contains_key("vapor.routing"));
        assert_eq!(task.title, "ship");
        assert_eq!(task.cwd, alt_repo.to_string_lossy());
        assert_eq!(task.headline, format!("Launching in ops/{window}"));
    }

    let sessions = mock_rex.list_sessions().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].label, "ops");
    assert_eq!(sessions[0].windows[0].label.as_deref(), Some("release"));
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "after the timed run: runs plugin processes (see long_run)"]
async fn failing_route_dispatch_plugin_fails_open_to_default_plan() {
    #[cfg(target_os = "macos")]
    let _slot = NATIVE_FIXTURES.acquire().await.unwrap();

    // 1. Failing (non-zero exit) plugin fails open to deterministic default_plan.
    let dir = unique_temp_dir("routing-plugin-failopen");
    let home = dir.join("home");
    let vapor_repo = home.join("src").join("vapor");
    std::fs::create_dir_all(vapor_repo.join(".git")).unwrap();

    let plugins_dir = dir.join("plugins");
    let plugin_dir = plugins_dir.join("broken-router");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let script_path = plugin_dir.join("fail.sh");
    vapor_test_support::write_executable(
        &script_path,
        "#!/bin/sh\necho 'boom' >&2\nexit 1\n",
        0o755,
    );

    std::fs::write(
        plugin_dir.join("plugin.toml"),
        format!(
            r#"
name = "broken-router"
mode = "hook"
capabilities = ["route_dispatch"]
command = ["/bin/sh", "{}"]
timeout_secs = 5
"#,
            script_path.display()
        ),
    )
    .unwrap();

    let mock_rex = Arc::new(MockRexClient::new());
    let state = DaemonState::new(RoutingPolicy::default(), None, None)
        .with_home_dir(home.clone())
        .with_plugins(PluginRegistry::load_from_dir(&plugins_dir))
        .with_rex_client(mock_rex.clone());
    let (addr, handle) = spawn_test_server(state).await;

    let req = DispatchRequest {
        host_id: None,
        prompt: "@vapor fix ci lint errors".to_string(),
        project: None,
        cwd: None,
        provider: Some(ProviderKind::Claude),
    };
    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/dispatch",
        Some(&serde_json::to_string(&req).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let resp: DispatchResponse = serde_json::from_str(&body).expect("parse dispatch");
    assert_eq!(resp.task.project, "vapor");
    assert_eq!(resp.task.title, "fix-ci-lint");
    assert_eq!(resp.task.provider, ProviderKind::Claude);
    assert_eq!(resp.task.headline, "Launching in vapor/ci");
    handle.abort();

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
mod routing_hook {
    use super::*;

    pub(super) fn load(dir: &std::path::Path, capability: &str, output: &str) -> PluginRegistry {
        let plugin = dir.join("router");
        std::fs::create_dir_all(&plugin).unwrap();
        // Launch the system shell under the production deadline. Starting a freshly
        // written executable can take longer than the routing timeout on macOS.
        std::fs::write(plugin.join("calls"), []).unwrap();
        let reply = r#"cat >/dev/null && printf '%s\n' "$1" && printf . >>calls"#;
        let manifest = serde_json::json!({
            "name":"router", "mode":"hook",
            "command":["/bin/sh", "-c", reply, "router", output],
            "capabilities":[capability], "timeout_secs":2,
        });
        std::fs::write(plugin.join("plugin.json"), manifest.to_string()).unwrap();
        PluginRegistry::load_from_dir(dir)
    }

    // A missing or timed-out hook can select the same default as a rejected suggestion.
    pub(super) fn assert_result(state: &DaemonState, calls: usize, error: Option<&str>) {
        let hook = state
            .plugins()
            .list_info()
            .into_iter()
            .find(|p| p.name == "router")
            .expect("missing routing hook");
        assert!(hook.last_run_secs.is_some(), "routing hook did not run");
        assert_eq!(hook.last_error.as_deref(), error);
        // The last status alone cannot tell us whether a second request ran.
        let log = std::path::Path::new(&hook.manifest_path).with_file_name("calls");
        assert_eq!(std::fs::read_to_string(log).unwrap(), ".".repeat(calls));
    }
}

// spec[verify routing.plugin.bounded]
#[cfg(unix)]
#[tokio::test]
#[ignore = "after the timed run: runs plugin processes (see long_run)"]
async fn select_account_hook_prefers_ready_accounts_and_fails_open_for_ineligible_suggestions() {
    #[cfg(target_os = "macos")]
    let _slot = NATIVE_FIXTURES.acquire().await.unwrap();
    let dir = unique_temp_dir("select-account");
    let registry = routing_hook::load(&dir, "select_account", r#"{"account_id":"preferred"}"#);
    let state = DaemonState::new(RoutingPolicy::default(), None, None).with_plugins(registry);
    state
        .upsert_account(make_account("fallback", ProviderKind::Claude))
        .await
        .unwrap();
    state
        .upsert_account(make_account("preferred", ProviderKind::Claude))
        .await
        .unwrap();
    let (addr, handle) = spawn_test_server(state.clone()).await;
    let mut req = AcquireLeaseRequest {
        session_id: SessionId("one".into()),
        host_id: HostId("local".into()),
        provider: ProviderKind::Claude,
        tier: ModelTier::Standard,
        exclude_accounts: vec![],
        allow_model_fallback: false,
        allow_cross_provider: false,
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
    let selected: Option<Lease> = serde_json::from_str(&body).unwrap();
    routing_hook::assert_result(&state, 1, None);
    assert_eq!(selected.unwrap().account_id.0, "preferred");
    req.session_id = SessionId("two".into());
    req.exclude_accounts = vec![AccountId("preferred".into())];
    let (status, body) = http_request(
        addr,
        "POST",
        "/v1/leases/acquire",
        Some(&serde_json::to_string(&req).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let selected: Option<Lease> = serde_json::from_str(&body).unwrap();
    routing_hook::assert_result(&state, 2, None);
    assert_eq!(selected.unwrap().account_id.0, "fallback");
    assert_eq!(state.snapshot().await.leases.len(), 2);
    let (_, body) = http_request(addr, "GET", "/v1/routing", None).await;
    let status: RoutingStatus = serde_json::from_str(&body).unwrap();
    assert_eq!(status.select_account_plugin.as_deref(), Some("router"));
    handle.abort();
    let _ = handle.await;
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "after the timed run: runs plugin processes (see long_run)"]
async fn invalid_routing_paths_and_plugin_json_fail_open_without_losing_the_rule_cap() {
    #[cfg(target_os = "macos")]
    let _slot = NATIVE_FIXTURES.acquire().await.unwrap();
    let dir = unique_temp_dir("invalid-routing");
    let home = dir.join("home");
    let config = home.join(".config/vapor");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("routing.json"), r#"{"rules":[{"set_cwd":"/this/path/must/not/exist","set_window":"ci","max_panes_per_window":1}]}"#).unwrap();
    let registry = routing_hook::load(
        &dir.join("plugins"),
        "route_dispatch",
        r#"{"window_label":"ci","cwd":"/this/path/must/not/exist"}"#,
    );
    let mock = Arc::new(MockRexClient::new());
    let state = DaemonState::new(RoutingPolicy::default(), None, None)
        .with_home_dir(home.clone())
        .with_plugins(registry)
        .with_rex_client(mock.clone());
    let req = DispatchRequest {
        host_id: None,
        prompt: "build".into(),
        project: None,
        cwd: None,
        provider: None,
    };
    let first = state.dispatch_task(req.clone()).await.unwrap();
    routing_hook::assert_result(&state, 1, None);
    let second = state.dispatch_task(req.clone()).await.unwrap();
    routing_hook::assert_result(&state, 2, None);
    assert_eq!(first.task.cwd, home.to_string_lossy());
    assert_eq!(second.task.cwd, home.to_string_lossy());
    assert!(
        mock.list_sessions().unwrap()[0]
            .windows
            .iter()
            .all(|w| w.block_ids.len() == 1)
    );
    let malformed =
        routing_hook::load(&dir.join("malformed"), "route_dispatch", "this is not JSON");
    let state = state.with_plugins(malformed);
    let third = state.dispatch_task(req).await.unwrap();
    routing_hook::assert_result(
        &state,
        1,
        Some("plugin 'router' returned invalid action response"),
    );
    assert_eq!(third.task.provider, ProviderKind::Claude);
    assert_eq!(third.task.cwd, home.to_string_lossy());
    std::fs::write(config.join("routing.toml"), "invalid TOML").unwrap();
    let (_, parsed) = vapord::state::load_routing_config(&home);
    assert_eq!(parsed, vapor_core::RoutingConfig::default());
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "after the timed run: runs plugin processes (see long_run)"]
async fn route_plugin_composition_preserves_bucket_intent_after_source_spill() {
    #[cfg(target_os = "macos")]
    let _slot = NATIVE_FIXTURES.acquire().await.unwrap();
    for (index, output, bucket, cap_override) in [
        (0, r#"{"session_label":"ops"}"#, "ci", false),
        (1, r#"{"project":"ops"}"#, "ci", false),
        (2, r#"{"max_panes_per_window":5}"#, "ci", true),
        (3, r#"{"session_label":"ops"}"#, "ci-2", false),
    ] {
        let dir = unique_temp_dir(&format!("routing-compose-{index}"));
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        if bucket == "ci-2" {
            let config = home.join(".config/vapor");
            std::fs::create_dir_all(&config).unwrap();
            std::fs::write(config.join("routing.toml"), "[buckets]\nci-2 = ['build']\n").unwrap();
        }
        let mock = Arc::new(MockRexClient::new());
        mock.inner.lock().unwrap().sessions = vec![
            RexSessionInfo {
                id: "source".into(),
                label: "vapor".into(),
                cwd: None,
                windows: vec![RexWindowInfo {
                    slots: Vec::new(),
                    id: "source-window".into(),
                    label: Some(bucket.into()),
                    // A full group at the default of four panes.
                    block_ids: vec!["a".into(), "b".into(), "e".into(), "f".into()],
                }],
            },
            RexSessionInfo {
                id: "target".into(),
                label: "ops".into(),
                cwd: None,
                windows: vec![RexWindowInfo {
                    slots: Vec::new(),
                    id: "target-window".into(),
                    label: Some(bucket.into()),
                    block_ids: vec!["c".into()],
                }],
            },
        ];
        let state = DaemonState::new(RoutingPolicy::default(), None, None)
            .with_home_dir(home)
            .with_rex_client(mock.clone())
            .with_plugins(routing_hook::load(
                &dir.join("plugins"),
                "route_dispatch",
                output,
            ));
        let response = state
            .dispatch_task(DispatchRequest {
                host_id: None,
                prompt: "build".into(),
                project: Some("vapor".into()),
                cwd: None,
                provider: None,
            })
            .await
            .unwrap();
        routing_hook::assert_result(&state, 1, None);
        let expected = if cap_override {
            "source-window"
        } else {
            "target-window"
        };
        assert_eq!(
            response.task.facets["vapor.routing"]["work_class"],
            "routine"
        );
        assert_eq!(
            response.task.rex_window.as_deref(),
            Some(expected),
            "hook case {index}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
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
async fn relay_rpc_dispatches_through_real_daemon_routes_and_rejects_other_hosts() {
    let home = unique_temp_dir("relay-dispatch");
    std::fs::create_dir_all(home.join("src/relay-project/.git")).unwrap();
    let rex = Arc::new(MockRexClient::new());
    let state = DaemonState::new(RoutingPolicy::default(), None, None)
        .with_home_dir(home.to_path_buf())
        .with_host_id(HostId("linked-host".to_string()))
        .with_rex_client(rex.clone());
    let app = vapord::http::router(state.clone());
    let (status, body) = vapord::relay::execute_rpc(
        &app,
        "POST",
        "/v1/dispatch",
        Some(serde_json::json!({
            "prompt":"@relay-project run tests", "provider":"claude", "host_id":"linked-host"
        })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let response: DispatchResponse = serde_json::from_value(body).unwrap();
    assert_eq!(
        response.task.host_id,
        Some(HostId("linked-host".to_string()))
    );
    assert_eq!(response.task.project, "relay-project");
    assert_eq!(rex.list_sessions().unwrap().len(), 1);
    let (status, _) = vapord::relay::execute_rpc(
        &app,
        "POST",
        "/v1/dispatch",
        Some(serde_json::json!({
            "prompt":"run tests", "host_id":"different-host"
        })),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(state.list_tasks().len(), 1);
    let _ = std::fs::remove_dir_all(home);
}

// spec[test forum.human.starts-session]
#[tokio::test]
async fn confirmed_forum_start_uses_the_post_reference_and_checks_final_route_before_spawn() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let home = tempfile::tempdir().unwrap();
    let cwd = home.path().join("src/demo");
    std::fs::create_dir_all(cwd.join(".git")).unwrap();
    let rex = Arc::new(MockRexClient::new());
    let state = DaemonState::new(RoutingPolicy::default(), None, None)
        .with_home_dir(home.path().into())
        .with_rex_client(rex.clone());
    let (thread, post) = state
        .vapor_store()
        .unwrap()
        .forum_post(
            "demo",
            None,
            "Subject",
            "sample author",
            "Only in the Forum",
            10,
        )
        .unwrap();
    let app = vapord::http::router_with_auth(state.clone(), Some("fixture-person".into()));
    let body = serde_json::json!({"thread_id": thread.id, "host_id":state.host_id().0, "project":"demo", "cwd":cwd});
    let make_request = || {
        Request::builder()
            .method("POST")
            .uri(format!("/v1/forum/posts/{}/dispatch", post.id))
            .header("Content-Type", "application/json")
            .header("Authorization", "Bearer fixture-person")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let config = home.path().join(".config/vapor");
    std::fs::create_dir_all(&config).unwrap();
    let routing = config.join("routing.json");
    std::fs::write(
        &routing,
        serde_json::json!({"rules":[{"set_cwd":home.path()}]}).to_string(),
    )
    .unwrap();
    assert_eq!(
        app.clone().oneshot(make_request()).await.unwrap().status(),
        409
    );
    assert!(rex.list_sessions().unwrap().is_empty());
    assert!(state.list_tasks().is_empty());
    std::fs::write(routing, "{}").unwrap();
    let response = app.oneshot(make_request()).await.unwrap();
    assert_eq!(response.status(), 200);
    let receipt: DispatchResponse = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 32768)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        receipt.task.prompt,
        format!(
            "The person asked for this in Forum: run `vapor forum show post/{}`",
            post.id
        )
    );
    assert_eq!(receipt.task.cwd, cwd.to_str().unwrap());
    assert_eq!(receipt.task.project, "demo");
    assert_eq!(rex.list_sessions().unwrap().len(), 1);
}

// spec[verify files.agents.scoped-access]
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
    // Dispatch may publish its first icon just before or after either read.
    // Require the failure on disk immediately, including the unchanged title.
    let db = state.vapor_store().unwrap();
    let mut saved = db.get_task(&task.id).unwrap().unwrap();
    if saved != failed {
        let mut expected = failed.clone();
        expected.facets.remove("session-art");
        let mut with_icon = expected.clone();
        with_icon
            .facets
            .insert("session-art".into(), first_icon(&task));
        assert!(failed == expected || failed == with_icon);
        assert!(saved == expected || saved == with_icon, "{saved:?}");
        // commit_art publishes before its SQLite write. The first icon must
        // reach both stores. Never force persistence from the test.
        tokio::time::timeout(Duration::from_secs(5), async {
            while saved != with_icon {
                tokio::task::yield_now().await;
                saved = db.get_task(&task.id).unwrap().unwrap();
                assert!(saved == expected || saved == with_icon, "{saved:?}");
            }
        })
        .await
        .expect("the failed launch icon did not reach disk");
        assert_eq!(state.get_task(&task.id).unwrap(), saved);
    }
    assert_eq!(failed.prompt, task.prompt);
    assert_eq!(state.get_task(&live.id).unwrap().state, TaskState::Working);
    server.abort();
    let _ = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("the test server did not stop");
}

fn first_icon(task: &TaskRecord) -> serde_json::Value {
    let icon = vapor_app_core::generate_procedural_icon_png(&task.id, None, 128).unwrap();
    serde_json::json!({
        "generator": "procedural",
        "icon_sha256": icon.sha256,
        "fallback_glyph": icon.fallback_glyph,
        "accent_hex": icon.accent_hex,
    })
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
async fn a_group_fills_as_a_grid_of_four_then_the_next_group_opens() {
    let mock = Arc::new(MockRexClient::new());
    let (_dir, state) = state_with_project("grid", &mock);

    let mut tasks = Vec::new();
    for n in 1..=5 {
        let resp = state
            .dispatch_task(dispatch_req(&format!("tidy module number {n}")))
            .await
            .unwrap();
        tasks.push(resp.task);
    }
    {
        let st = mock.inner.lock().unwrap();
        // 2nd right of the 1st, 3rd below the 1st, 4th below the 2nd.
        assert_eq!(
            st.splits,
            vec![
                ("rex-blk-1".to_string(), SplitDirection::Right),
                ("rex-blk-1".to_string(), SplitDirection::Below),
                ("rex-blk-2".to_string(), SplitDirection::Below),
            ]
        );
        let windows = &st.sessions[0].windows;
        assert_eq!(windows.len(), 2, "the fifth task opens the next group");
        assert_eq!(windows[0].label.as_deref(), Some("main"));
        assert_eq!(windows[1].label.as_deref(), Some("main-2"));
        let quarters: Vec<_> = windows[0]
            .slots
            .iter()
            .map(|s| (s.x, s.y, s.w, s.h))
            .collect();
        assert_eq!(
            quarters,
            vec![
                (0, 0, 500, 500),
                (0, 500, 500, 500),
                (500, 0, 500, 500),
                (500, 500, 500, 500)
            ]
        );
    }
    assert_eq!(tasks[3].rex_window, tasks[0].rex_window);
    assert_ne!(tasks[4].rex_window, tasks[0].rex_window);

    // A pane in the first group closes: the next task fills that group again instead of
    // going to the second.
    mock.close_block("rex-sess-1", "rex-blk-3").unwrap();
    let refill = state
        .dispatch_task(dispatch_req("tidy module number 6"))
        .await
        .unwrap();
    assert_eq!(refill.task.rex_window, tasks[0].rex_window);
}

fn add_panel(mock: &MockRexClient) -> &'static str {
    let panel = "block:12345678-1234-1234-1234-123456789abc";
    mock.inner.lock().unwrap().sessions.push(RexSessionInfo {
        id: "station".into(),
        label: "mixed".into(),
        cwd: None,
        windows: vec![RexWindowInfo {
            id: "terminal".into(),
            label: Some("side".into()),
            block_ids: vec![panel.into()],
            slots: vec![full_window_slot(panel)],
        }],
    });
    panel
}

#[tokio::test]
async fn terminal_dispatch_keeps_the_panel_and_verifies_both_owners_before_reuse() {
    let mock = Arc::new(MockRexClient::new());
    let (_dir, state) = state_with_project("panel", &mock);
    let panel = add_panel(&mock);
    let (addr, server) = spawn_test_server(state.clone()).await;
    let launch = |prompt: &'static str| async move {
        let path = format!("/v1/dispatch?beside={panel}");
        let payload = serde_json::to_string(&dispatch_req(prompt)).unwrap();
        let (status, body) = http_request(addr, "POST", &path, Some(&payload)).await;
        assert_eq!(status, 200, "{body}");
        serde_json::from_str::<DispatchResponse>(&body)
            .unwrap()
            .task
    };
    let (status, raw) = http_request(addr, "GET", "/v1/snapshot", None).await;
    assert_eq!(status, 200);
    let local: vapor_proto::PoolSnapshot = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        local.metadata.get("rex-panel").map(String::as_str),
        Some("1")
    );
    assert!(!state.snapshot().await.metadata.contains_key("rex-panel"));
    let first = launch("fix ci").await;
    assert_eq!(first.project, "vapor");
    assert_eq!(first.rex_session, "station");
    assert_eq!(first.rex_window.as_deref(), Some("terminal"));
    attach(&state, &first, "done").await;
    end_session(&state, "done");
    assert_eq!(state.get_task(&first.id).unwrap().state, TaskState::Exited);
    for _ in 0..16 {
        let task = launch("review ui").await;
        assert_eq!(task.rex_window, first.rex_window);
        assert!(mock.inner.lock().unwrap().closed.is_empty());
    }
    // An ended wrapper does not prove that the program in its pane stopped.
    let overflow = launch("fix lint").await;
    assert_eq!(overflow.rex_session, first.rex_session);
    assert_ne!(overflow.rex_window, first.rex_window);
    let second = launch("check documentation").await;
    assert_eq!(second.rex_window, overflow.rex_window);
    assert!(mock.inner.lock().unwrap().closed.is_empty());
    let ended = first.rex_block.clone().unwrap();
    mock.inner.lock().unwrap().exited.push(ended.clone());
    // A missing ID, a repeated block, or a different tab does not prove
    // that a split took place, even when Rex returned a success status.
    for (block, tab) in [
        (None, "terminal"),
        (Some(&*ended), "terminal"),
        (Some(panel), "terminal"),
        (Some("block:new"), "elsewhere"),
    ] {
        mock.inner.lock().unwrap().unexpected_split = Some(RexSpawnResult {
            session_id: "station".into(),
            window_id: Some(tab.into()),
            block_id: block.map(str::to_owned),
        });
        let path = format!("/v1/dispatch?beside={panel}");
        let payload = serde_json::to_string(&dispatch_req("bad receipt")).unwrap();
        let (status, body) = http_request(addr, "POST", &path, Some(&payload)).await;
        assert!(status >= 500, "{status}: {body}");
        let records = state.list_tasks();
        let failed: Vec<_> = records
            .iter()
            .filter(|r| r.prompt.contains("bad receipt"))
            .collect();
        assert!(!failed.is_empty());
        assert!(
            failed
                .iter()
                .all(|r| r.rex_block.is_none() && r.state == TaskState::Failed)
        );
        assert!(mock.inner.lock().unwrap().closed.is_empty());
    }
    let replacement = launch("check changes").await;
    assert_eq!(replacement.rex_window, first.rex_window);
    assert_ne!(replacement.rex_block, first.rex_block);
    {
        let st = mock.inner.lock().unwrap();
        assert_eq!(st.closed, [ended]);
        assert_eq!(st.sessions.len(), 1);
        let window = &st.sessions[0].windows[0];
        assert_eq!(window.block_ids.len(), 18);
        assert!(window.block_ids.iter().any(|id| id == panel));
    }

    // Prefer free space in the confirmed overflow tab. Once both tabs are
    // full, an exited session in the overflow tab can give up its own place.
    attach(&state, &overflow, "finished-overflow").await;
    end_session(&state, "finished-overflow");
    let spare = overflow.rex_block.clone().unwrap();
    mock.inner.lock().unwrap().exited.push(spare.clone());
    for _ in 0..16 {
        let task = launch("check tests").await;
        assert_eq!(task.rex_window, overflow.rex_window);
        assert_eq!(mock.inner.lock().unwrap().closed.len(), 1);
    }
    let next = launch("review the last change").await;
    assert_eq!(next.rex_window, overflow.rex_window);
    assert_ne!(next.rex_block, overflow.rex_block);
    {
        let st = mock.inner.lock().unwrap();
        assert_eq!(st.closed.len(), 2);
        assert_eq!(st.closed.last(), Some(&spare));
        assert_eq!(st.sessions[0].windows.len(), 2);
        for window in &st.sessions[0].windows {
            assert_eq!(window.block_ids.len(), 18);
        }
    }

    // A manual split can put the first tab over the limit. An exited pane
    // there must not hide a usable one in the full overflow tab.
    attach(&state, &replacement, "finished-main").await;
    end_session(&state, "finished-main");
    attach(&state, &next, "finished-spare").await;
    end_session(&state, "finished-spare");
    let main_block = replacement.rex_block.unwrap();
    let spare_block = next.rex_block.unwrap();
    {
        let mut st = mock.inner.lock().unwrap();
        st.exited.extend([main_block.clone(), spare_block.clone()]);
        st.process_checks.clear();
    }
    mock.split_block(
        "station",
        "terminal",
        panel,
        SplitDirection::Right,
        "",
        "shell",
        "",
        ProviderKind::Codex,
    )
    .unwrap();
    let latest = launch("check after a manual split").await;
    assert_eq!(latest.rex_window, overflow.rex_window);
    {
        let st = mock.inner.lock().unwrap();
        assert!(!st.process_checks.contains(&main_block));
        assert_eq!(st.closed.last(), Some(&spare_block));
        assert_eq!(st.sessions[0].windows.len(), 2);
        assert_eq!(st.sessions[0].windows[0].block_ids.len(), 19);
    }
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn terminal_dispatch_respects_explicit_windows_and_stale_focus_does_nothing() {
    let mock = Arc::new(MockRexClient::new());
    let (dir, state) = state_with_project("panel-rule", &mock);
    let panel = add_panel(&mock);
    std::fs::create_dir_all(dir.join("home/.config/vapor")).unwrap();
    std::fs::write(
        dir.join("home/.config/vapor/routing.toml"),
        "max_panes_per_window = 1\n",
    )
    .unwrap();
    let (addr, server) = spawn_test_server(state.clone()).await;
    let path = format!("/v1/dispatch?beside={panel}");
    let payload = serde_json::to_string(&dispatch_req("review")).unwrap();
    let (status, _) = http_request(
        addr,
        "POST",
        "/v1/dispatch?beside=block:a&beside=b",
        Some(&payload),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(mock.inner.lock().unwrap().sessions.len(), 1);
    let (status, body) = http_request(addr, "POST", &path, Some(&payload)).await;
    assert_eq!(status, 200, "{body}");
    let second = serde_json::from_str::<DispatchResponse>(&body)
        .unwrap()
        .task;
    assert_ne!(second.rex_window.as_deref(), Some("terminal"));
    let stale = format!("/v1/tasks/{}/focus-pane?block=block%3Aold", second.id);
    let (status, _) = http_request(addr, "POST", &stale, None).await;
    assert_eq!(status, 409);
    let target = format!(
        "/v1/tasks/{}/focus-pane?block={}",
        second.id,
        second.rex_block.as_ref().unwrap()
    );
    let (status, _) = http_request(addr, "POST", &format!("{target}&wrapper=stale"), None).await;
    assert_eq!(status, 409);
    assert!(mock.inner.lock().unwrap().focus_calls.is_empty());
    let (status, body) = http_request(addr, "POST", &target, None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(mock.inner.lock().unwrap().focus_calls.len(), 1);
    let unscoped = format!("/v1/tasks/{}/focus-pane", second.id);
    for invalid in [unscoped, format!("{target}&block=other")] {
        assert_eq!(http_request(addr, "POST", &invalid, None).await.0, 400);
    }
    let competing = claim_existing_pane(&state, second.rex_block.as_deref().unwrap());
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
            .find(|w| Some(&w.id) == second.rex_window.as_ref())
            .unwrap();
        window.block_ids = vec!["block:somebody-else".into()];
        window.slots.clear();
    }
    let (status, body) = http_request(addr, "POST", &target, None).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(mock.inner.lock().unwrap().focus_calls.len(), 2);
    let (status, _) = http_request(
        addr,
        "POST",
        &format!("/v1/tasks/{}/focus", second.id),
        None,
    )
    .await;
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
async fn terminal_dispatch_leaves_a_pane_claimed_while_rex_was_splitting() {
    let mock = Arc::new(MockRexClient::new());
    let (dir, state) = state_with_project("split-ownership", &mock);
    std::fs::create_dir_all(dir.join("home/.config/vapor")).unwrap();
    std::fs::write(
        dir.join("home/.config/vapor/routing.toml"),
        "max_panes_per_window = 1
",
    )
    .unwrap();
    let old = state.dispatch_task(dispatch_req("one")).await.unwrap().task;
    attach(&state, &old, "previous").await;
    end_session(&state, "previous");
    let block = old.rex_block.unwrap();
    let (started, begun) = tokio::sync::oneshot::channel();
    let (released, finish) = std::sync::mpsc::channel();
    {
        let mut rex = mock.inner.lock().unwrap();
        rex.exited.push(block.clone());
        rex.split_receipt = Some((started, finish));
    }
    let pending = {
        let state = state.clone();
        tokio::spawn(async move { state.dispatch_task(dispatch_req("two")).await })
    };
    begun.await.unwrap();
    let adoption = state
        .adopt_session(claim_existing_pane(&state, &block))
        .await;
    released.send(()).unwrap();
    adoption.unwrap();
    assert!(pending.await.unwrap().is_ok());
    assert!(mock.inner.lock().unwrap().closed.is_empty());
}

#[tokio::test]
async fn a_finished_task_keeps_its_pane_if_the_split_fails_or_the_command_restarts() {
    let mock = Arc::new(MockRexClient::new());
    let (dir, state) = state_with_project("restart", &mock);
    std::fs::create_dir_all(dir.join("home/.config/vapor")).unwrap();
    std::fs::write(
        dir.join("home/.config/vapor/routing.toml"),
        "max_panes_per_window = 1\n",
    )
    .unwrap();
    let first = state
        .dispatch_task(dispatch_req("tidy one"))
        .await
        .unwrap()
        .task;
    attach(&state, &first, "ended").await;
    end_session(&state, "ended");
    let pane = first.rex_block.unwrap();
    {
        let mut st = mock.inner.lock().unwrap();
        st.exited.push(pane.clone());
        st.reject_split = true;
    }
    assert!(state.dispatch_task(dispatch_req("tidy two")).await.is_err());
    {
        let mut st = mock.inner.lock().unwrap();
        assert!(st.closed.is_empty());
        st.reject_split = false;
        st.restart_anchor_on_split = true;
    }
    let fresh = state
        .dispatch_task(dispatch_req("tidy three"))
        .await
        .unwrap()
        .task;
    assert_eq!(fresh.rex_window, first.rex_window);
    let st = mock.inner.lock().unwrap();
    assert!(st.exited.is_empty());
    assert_eq!(st.splits.last().unwrap().0, pane);
    assert!(st.closed.is_empty());
}

#[tokio::test]
async fn a_finished_task_gives_up_its_pane_before_another_group_opens() {
    let mock = Arc::new(MockRexClient::new());
    let (dir, state) = state_with_project("reuse", &mock);
    std::fs::create_dir_all(dir.join("home/.config/vapor")).unwrap();
    std::fs::write(
        dir.join("home/.config/vapor/routing.toml"),
        "max_panes_per_window = 2\n",
    )
    .unwrap();

    let first = state
        .dispatch_task(dispatch_req("tidy one"))
        .await
        .unwrap()
        .task;
    let second = state
        .dispatch_task(dispatch_req("tidy two"))
        .await
        .unwrap()
        .task;
    assert_eq!(
        second.rex_window, first.rex_window,
        "two panes fill the group"
    );

    // The first task's client quits; its pane stays open, showing what it printed.
    attach(&state, &first, "sess-one").await;
    end_session(&state, "sess-one");
    assert_eq!(state.get_task(&first.id).unwrap().state, TaskState::Exited);

    // Rex still runs something in that pane (not yet reported as ended): leave it alone.
    let third = state
        .dispatch_task(dispatch_req("tidy three"))
        .await
        .unwrap()
        .task;
    assert_ne!(third.rex_window, first.rex_window);
    assert!(mock.inner.lock().unwrap().closed.is_empty());
    let fourth = state
        .dispatch_task(dispatch_req("tidy four"))
        .await
        .unwrap()
        .task;
    assert_eq!(fourth.rex_window, third.rex_window);

    // Both groups are full and Rex says the first pane's program ended: the next task takes
    // its place, and the finished pane is closed.
    mock.inner.lock().unwrap().exited.push("rex-blk-1".into());
    let fifth = state
        .dispatch_task(dispatch_req("tidy five"))
        .await
        .unwrap()
        .task;
    assert_eq!(fifth.rex_window, first.rex_window);
    let st = mock.inner.lock().unwrap();
    assert_eq!(st.closed, vec!["rex-blk-1".to_string()]);
    assert_eq!(st.sessions[0].windows.len(), 2, "no third group was opened");
    assert_eq!(st.sessions[0].windows[0].block_ids.len(), 2);
    drop(st);
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "after the timed run: runs in a copy of this binary laid out as installed (see long_run)"]
async fn dispatch_persists_model_title_and_content_addressed_icon() {
    if ran_in_installed_copy().await {
        return;
    }
    #[cfg(target_os = "macos")]
    let _slot = NATIVE_FIXTURES.acquire().await.unwrap();
    use axum::{Json, Router, routing::post};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let root = std::path::Path::new("/tmp").join(format!("vapor-name-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(root.clone());
    let socket_dir = root.join(".local/state/vapor");
    std::fs::create_dir_all(&socket_dir).unwrap();
    std::fs::create_dir_all(root.join("src/vapor/.git")).unwrap();
    let icon_requests = Arc::new(AtomicUsize::new(0));
    let count = icon_requests.clone();
    let app = Router::new()
        .route(
            "/v1/ml/complete",
            post(|Json(req): Json<serde_json::Value>| async move {
                assert_eq!(req["prompt"], "repair the parser");
                Json(serde_json::json!({"text":"Parser repair","model_id":"local-fixture"}))
            }),
        )
        .route(
            "/v1/ml/icon",
            post(move || async move {
                count.fetch_add(1, Ordering::SeqCst);
                axum::http::StatusCode::GONE
            }),
        );
    let socket = tokio::net::UnixListener::bind(socket_dir.join("ml.sock")).unwrap();
    let service = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let state = DaemonState::new(RoutingPolicy::default(), None, None)
        .with_home_dir(root.clone())
        .with_rex_client(Arc::new(MockRexClient::new()));
    let mut events = state.subscribe();
    let task = state
        .dispatch_task(dispatch_req("repair the parser"))
        .await
        .unwrap()
        .task;
    let image = vapor_app_core::generate_procedural_icon_png(&task.id, None, 128).unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let current = state.get_task(&task.id).unwrap();
            if current.title == "Parser repair"
                && current
                    .facets
                    .get("session-art")
                    .is_some_and(|f| f["icon_sha256"] == image.sha256)
            {
                break;
            }
            events.recv().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| {
        let current = state.get_task(&task.id).unwrap();
        panic!(
            "live session receives its title and procedural avatar: the title is {:?} and the art {:?}",
            current.title,
            current.facets.get("session-art")
        )
    });
    let blob = state
        .vapor_store()
        .unwrap()
        .get_blob(&image.sha256)
        .unwrap()
        .unwrap();
    assert_eq!(blob.data, image.png_bytes);
    // Older clients may explicitly ask for PNG bytes using the former model route.
    // Its renderer uses only the seed and size, even if an old ML service is present.
    let (addr, server) = spawn_test_server(state.clone()).await;
    let req = serde_json::json!({
        "seed_key": task.id, "size_px": 100, "prompt": "ignored title", "provider_slot": 4,
    });
    let (status, body) = http_request(addr, "POST", "/v1/ml/icon", Some(&req.to_string())).await;
    assert_eq!(status, 200, "{body}");
    let legacy: serde_json::Value = serde_json::from_str(&body).unwrap();
    let expected = vapor_app_core::generate_procedural_icon_png(&task.id, None, 100).unwrap();
    assert_eq!(legacy["sha256"], expected.sha256);
    assert_eq!(legacy["width"], 100);
    assert_eq!(legacy["height"], 100);
    assert_eq!(
        state
            .vapor_store()
            .unwrap()
            .get_blob(&expected.sha256)
            .unwrap()
            .unwrap()
            .data,
        expected.png_bytes
    );
    let req = serde_json::json!({"seed_text": task.id, "accent_hex": "#112233"});
    let (status, body) = http_request(addr, "POST", "/v1/ml/icon", Some(&req.to_string())).await;
    assert_eq!(status, 200, "{body}");
    let reply: vapor_proto::MlIconResponse = serde_json::from_str(&body).unwrap();
    let expected =
        vapor_app_core::generate_procedural_icon_png(&task.id, Some("#112233"), 128).unwrap();
    assert_eq!(reply.sha256, expected.sha256);
    assert_eq!(reply.accent_hex, "#112233");
    assert_eq!(reply.fallback_glyph, expected.fallback_glyph);
    assert_eq!(reply.model_id, "vapor.avatar.v1");
    use tower::ServiceExt as _;
    let request = axum::http::Request::get(format!("/v1/blobs/{}", reply.sha256))
        .body(axum::body::Body::empty())
        .unwrap();
    let blob = vapord::http::router(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(blob.status(), axum::http::StatusCode::OK);
    assert_eq!(blob.headers()["content-type"], "image/png");
    assert_eq!(
        axum::body::to_bytes(blob.into_body(), 128 * 1024)
            .await
            .unwrap()
            .as_ref(),
        expected.png_bytes
    );
    server.abort();
    assert_eq!(icon_requests.load(Ordering::SeqCst), 0);
    service.abort();
}

// spec[verify session.title.automatic]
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

/// Writes a plugin folder: a manifest and an executable `run.sh` with `body`.
#[cfg(unix)]
fn write_plugin(plugins: &std::path::Path, name: &str, manifest_extra: &str, body: &str) {
    let dir = plugins.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("run.sh");
    vapor_test_support::write_executable(&script, format!("#!/bin/sh\n{body}\n"), 0o755);
    std::fs::write(
        dir.join("plugin.toml"),
        format!(
            "name = \"{name}\"\ncommand = [\"/bin/sh\", \"run.sh\"]\ntimeout_secs = 5\n{manifest_extra}\n"
        ),
    )
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "after the timed run: runs plugin processes (see long_run)"]
async fn a_name_task_plugin_can_rename_but_a_failed_hook_preserves_the_last_good_name() {
    #[cfg(target_os = "macos")]
    let _slot = NATIVE_FIXTURES.acquire().await.unwrap();
    let mock = Arc::new(MockRexClient::new());
    let (dir, state) = state_with_project("name-plugin", &mock);
    let plugins = dir.join("plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    let state = state.with_plugins(PluginRegistry::load_from_dir(&plugins));
    state.plugins().set_daemon_url("http://127.0.0.1:7845");
    state.set_auto_rename_interval_for_test(Duration::ZERO);
    let (addr, handle) = spawn_test_server(state.clone()).await;

    let listed = state.list_plugins();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].builtin && listed[0].enabled);

    // A plugin that answers in plain text, run from its own folder with the task's fields
    // in its environment.
    write_plugin(
        &plugins,
        "my-namer",
        "capabilities = [\"name_task\"]",
        r#"cat >/dev/null
printf '%s|%s|%s|%s|%s|%s\n' "$PWD" "$VAPOR_PLUGIN_DIR" "$VAPOR_EVENT" "$VAPOR_DAEMON_URL" "$VAPOR_TASK_ID" "$VAPOR_TASK_STATE" > seen.txt
[ -n "$VAPOR_TERMINAL_TITLE" ] && echo "namer: $VAPOR_TERMINAL_TITLE""#,
    );
    // The folder changed, so the daemon picks the plugin up by itself; reload makes it now.
    let (status, body) = http_request(addr, "POST", "/v1/plugins/reload", None).await;
    assert_eq!(status, 200);
    let reloaded: Vec<PluginInfo> = serde_json::from_str(&body).unwrap();
    assert_eq!(
        reloaded
            .iter()
            .map(|p| (p.name.as_str(), p.enabled))
            .collect::<Vec<_>>(),
        vec![("builtin:session-namer", false), ("my-namer", true)],
        "the built-in steps aside for a plugin that names tasks"
    );

    let task = state
        .dispatch_task(dispatch_req("fix the router lint"))
        .await
        .unwrap()
        .task;
    attach(&state, &task, "sess-plugin").await;
    report_title(&state, "sess-plugin", "Router lint");
    wait_for_title(&state, &task.id, "namer: Router lint").await;

    let plugin_dir = std::fs::canonicalize(plugins.join("my-namer")).unwrap();
    let seen = std::fs::read_to_string(plugin_dir.join("seen.txt")).unwrap();
    let fields: Vec<&str> = seen.trim().split('|').collect();
    assert_eq!(std::fs::canonicalize(fields[0]).unwrap(), plugin_dir, "cwd");
    assert_eq!(std::fs::canonicalize(fields[1]).unwrap(), plugin_dir);
    assert_eq!(
        fields[2..5],
        ["name_task", "http://127.0.0.1:7845", task.id.as_str()]
    );
    let ran = state
        .list_plugins()
        .into_iter()
        .find(|p| p.name == "my-namer")
        .unwrap();
    assert!(ran.last_run_secs.is_some());
    assert_eq!(ran.last_error, None);

    // The plugin is edited to answer JSON; `{}` keeps the current name.
    write_plugin(
        &plugins,
        "my-namer",
        "capabilities = [\"name_task\"]",
        r#"cat >/dev/null
case "$VAPOR_TERMINAL_TITLE" in
  keep*) echo '{}'; : > asked-to-keep ;;
  *) printf '{"title": "json: %s"}\n' "$VAPOR_TERMINAL_TITLE" ;;
esac"#,
    );
    report_title(&state, "sess-plugin", "Second topic");
    wait_for_title(&state, &task.id, "json: Second topic").await;
    let mut updates = state.subscribe();
    report_title(&state, "sess-plugin", "keep this one");
    let asked = plugins.join("my-namer").join("asked-to-keep");
    for _ in 0..400 {
        if asked.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(asked.exists(), "the plugin was asked about the new title");
    assert_eq!(
        state.get_task(&task.id).unwrap().title,
        "json: Second topic"
    );

    // A failed explicit hook must not hand an established name back to the terminal.
    write_plugin(
        &plugins,
        "my-namer",
        "capabilities = [\"name_task\"]",
        "cat >/dev/null\nexit 3",
    );
    report_title(&state, "sess-plugin", "Third topic");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if state.list_plugins().iter().any(|plugin| {
                plugin.name == "my-namer"
                    && plugin
                        .last_error
                        .as_deref()
                        .is_some_and(|e| e.contains("exited with"))
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("no recorded failure for the naming hook");
    assert_eq!(
        state.get_task(&task.id).unwrap().title,
        "json: Second topic"
    );
    while let Ok(event) = updates.try_recv() {
        if let PoolEvent::TaskUpdated(updated) = event {
            assert_eq!(updated.title, "json: Second topic");
        }
    }

    // On an opted-in host both inputs to a real hook and its independently authored
    // reply are checked. The missing data folder and test feature select memory.
    state.set_local_token("naming-fixture".into());
    state.set_connections(true);
    let marker = "synthetic-naming-canary";
    let body = serde_json::json!({
        "name":"forge","kind":"bearer","hosts":["api.example.com"],
        "about":"","extra_headers":[],
        "value_b64":base64::Engine::encode(&base64::engine::general_purpose::STANDARD, marker)
    });
    let request = axum::http::Request::post("/v2/connections/add")
        .header("authorization", "Bearer naming-fixture")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let response = tower::ServiceExt::oneshot(vapord::http::router(state.clone()), request)
        .await
        .unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    write_plugin(
        &plugins,
        "my-namer",
        "capabilities = [\"name_task\"]",
        r#"cat > request.json
printf '%s' "$VAPOR_TERMINAL_TITLE" > environment.txt
printf '%s' 'independent synthetic-naming-canary answer'"#,
    );
    report_title(&state, "sess-plugin", &format!("inspect {marker}"));
    wait_for_title(&state, &task.id, "independent [connection forge] answer").await;
    let seen = std::fs::read_to_string(plugin_dir.join("request.json")).unwrap();
    assert!(!seen.contains(marker));
    let request: serde_json::Value = serde_json::from_str(&seen).unwrap();
    assert_eq!(
        request["signals"]["terminal_title"],
        "inspect [connection forge]"
    );
    assert_eq!(
        std::fs::read_to_string(plugin_dir.join("environment.txt")).unwrap(),
        "inspect [connection forge]"
    );

    assert_eq!(
        seen.trim_end(),
        serde_json::to_string(&request).unwrap(),
        "the hook receives exactly the checked JSON field order"
    );
    let prefix = "x".repeat(65);
    let encoded = marker
        .bytes()
        .map(|b| format!("\\u{:04x}", b))
        .collect::<String>();
    let reply = format!(r#"{{"title":"{prefix}{encoded}"}}"#);
    write_plugin(
        &plugins,
        "my-namer",
        "capabilities = [\"name_task\"]",
        &format!("cat >/dev/null\nprintf '%s' '{reply}'"),
    );
    report_title(&state, "sess-plugin", "Another naming signal");
    let visible = vapor_core::tidy_title(&format!("{prefix}[connection forge]")).unwrap();
    wait_for_title(&state, &task.id, &visible).await;

    // Removing the plugin's folder hands naming back to the built-in.
    std::fs::remove_dir_all(plugins.join("my-namer")).unwrap();
    let after = state.reload_plugins();
    assert_eq!(after.len(), 1);
    assert!(after[0].builtin && after[0].enabled);

    handle.abort();
    let _ = handle.await;
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "after the timed run: runs plugin processes (see long_run)"]
async fn task_lifecycle_plugins_hear_each_transition_with_flat_task_fields() {
    #[cfg(target_os = "macos")]
    let _slot = NATIVE_FIXTURES.acquire().await.unwrap();
    let mock = Arc::new(MockRexClient::new());
    let (dir, state) = state_with_project("lifecycle-plugin", &mock);
    let plugins = dir.join("plugins");
    write_plugin(
        &plugins,
        "journal",
        "events = [\"task_lifecycle\"]",
        r#"read -r payload
printf '%s\n' "$payload" >> payloads.jsonl
printf '%s %s %s\n' "$VAPOR_TRANSITION" "$VAPOR_TASK_STATE" "$VAPOR_TASK_TITLE" >> journal.txt"#,
    );
    let state = state.with_plugins(PluginRegistry::load_from_dir(&plugins));
    state.set_auto_rename_interval_for_test(Duration::ZERO);

    let task = state
        .dispatch_task(dispatch_req("fix-router-lint"))
        .await
        .unwrap()
        .task;
    // Keep the initial slug and prompt identical. The creation namer may
    // run on either side of attach. Only the terminal changes this title.
    assert_eq!(task.title, task.prompt);
    attach(&state, &task, "sess-life").await;
    report_title(&state, "sess-life", "Router lint");
    wait_for_title(&state, &task.id, "Router lint").await;
    state.emit_event(PoolEvent::SessionStatus {
        session_id: SessionId("sess-life".into()),
        activity: SessionActivity::NeedsYou,
        attention: Some(TaskAttention {
            kind: AttentionKind::Permission,
            message: "Allow Bash: cargo test".into(),
            since_secs: DaemonState::now_secs(),
        }),
        detail: None,
    });
    state.emit_event(PoolEvent::SessionStatus {
        session_id: SessionId("sess-life".into()),
        activity: SessionActivity::Idle,
        attention: None,
        detail: None,
    });
    end_session(&state, "sess-life");

    let journal_path = plugins.join("journal").join("journal.txt");
    let want = [
        "created launching fix-router-lint",
        "state_changed working fix-router-lint",
        "renamed working Router lint",
        "state_changed waiting Router lint",
        "needs_you waiting Router lint",
        "state_changed idle Router lint",
        "idle idle Router lint",
        "state_changed exited Router lint",
        "exited exited Router lint",
    ];
    let mut lines = Vec::new();
    for _ in 0..300 {
        lines = std::fs::read_to_string(&journal_path)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect::<Vec<_>>();
        if lines.len() >= want.len() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Hooks run one at a time per plugin but are started in no particular order.
    let mut got = lines.clone();
    got.sort();
    let mut expected: Vec<String> = want.iter().map(ToString::to_string).collect();
    expected.sort();
    assert_eq!(got, expected, "journal: {lines:#?}");

    let payloads = std::fs::read_to_string(plugins.join("journal").join("payloads.jsonl")).unwrap();
    let renamed: serde_json::Value = payloads
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|payload| payload["transition"] == "renamed")
        .expect("a renamed payload");
    assert_eq!(renamed["event"], "task_lifecycle");
    assert_eq!(renamed["task"]["id"], task.id.as_str());
    assert_eq!(renamed["task"]["title"], "Router lint");
    assert_eq!(renamed["previous_title"], "fix-router-lint");
    assert_eq!(renamed["terminal_title"], "Router lint");
}

#[cfg(unix)]
#[tokio::test]
async fn reuse_checks_are_scoped_to_target_group_and_work_after_plugin_redirect() {
    #[cfg(target_os = "macos")]
    let _slot = NATIVE_FIXTURES.acquire().await.unwrap();
    let mock = Arc::new(MockRexClient::new());
    let (dir, state) = state_with_project("target-proj", &mock);
    std::fs::create_dir_all(dir.join("home/src/other-proj/.git")).unwrap();
    std::fs::create_dir_all(dir.join("home/.config/vapor")).unwrap();
    std::fs::write(
        dir.join("home/.config/vapor/routing.toml"),
        "max_panes_per_window = 2\n",
    )
    .unwrap();
    let plugins = dir.join("plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    let state = state.with_plugins(PluginRegistry::load_from_dir(&plugins));

    // Create 10 exited panes in an unrelated project session ("other-proj"), exceeding MAX_REUSE_CHECKS (8).
    for i in 1..=10 {
        let mut req = dispatch_req(&format!("unrelated work {i}"));
        req.project = Some("other-proj".to_string());
        let t = state.dispatch_task(req).await.unwrap().task;
        attach(&state, &t, &format!("other-sess-{i}")).await;
        end_session(&state, &format!("other-sess-{i}"));
        if let Some(ref blk) = t.rex_block {
            mock.inner.lock().unwrap().exited.push(blk.clone());
        }
    }

    // Fill target-proj's `ci` bucket (2 panes) and mark its first pane exited.
    let ci_one = state
        .dispatch_task(dispatch_req("run ci build one"))
        .await
        .unwrap()
        .task;
    let ci_two = state
        .dispatch_task(dispatch_req("run ci build two"))
        .await
        .unwrap()
        .task;
    assert_eq!(ci_one.rex_window, ci_two.rex_window);
    attach(&state, &ci_one, "ci-sess-1").await;
    end_session(&state, "ci-sess-1");
    mock.inner
        .lock()
        .unwrap()
        .exited
        .push(ci_one.rex_block.clone().unwrap());

    // Add 1 pane in `main` so a non-CI prompt defaults to SplitBlock in `main`, then have a
    // route_dispatch plugin redirect it to `ci` (which is full, with an exited pane).
    let _main_one = state
        .dispatch_task(dispatch_req("draft notes"))
        .await
        .unwrap()
        .task;
    write_plugin(
        &plugins,
        "redirect-ci",
        "capabilities = [\"route_dispatch\"]",
        "cat >/dev/null\necho '{\"window_label\":\"ci\"}'",
    );
    state.reload_plugins();

    let redirected = state
        .dispatch_task(dispatch_req("draft second note"))
        .await
        .unwrap()
        .task;
    assert_eq!(
        redirected.rex_window, ci_one.rex_window,
        "plugin redirect into full `ci` window must reuse its exited pane even with 10 exited panes in other-proj"
    );
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "after the timed run: runs plugin processes (see long_run)"]
async fn slow_naming_cannot_overwrite_a_newer_terminal_topic() {
    #[cfg(target_os = "macos")]
    let _slot = NATIVE_FIXTURES.acquire().await.unwrap();
    let mock = Arc::new(MockRexClient::new());
    let (dir, state) = state_with_project("name-race", &mock);
    let plugins = dir.join("plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    let state = state.with_plugins(PluginRegistry::load_from_dir(&plugins));

    let plugin = plugins.join("slow-namer");
    std::fs::create_dir(&plugin).unwrap();
    std::fs::write(
        plugin.join("plugin.toml"),
        r#"
name = "slow-namer"
command = ["/bin/sh", "run.sh"]
capabilities = ["name_task"]
max_concurrency = 2
"#,
    )
    .unwrap();
    std::fs::write(
        plugin.join("run.sh"),
        r#"
cat >/dev/null
if [ "$VAPOR_TERMINAL_TITLE" = "Slow topic" ]; then
    touch started
    while [ ! -f release ]; do sleep 0.01; done
    echo 'Stale auto name'
    touch finished
elif [ "$VAPOR_TERMINAL_TITLE" = "Release blocker" ]; then
    echo 'Release blocker'
else
    echo 'Initial auto name'
fi
"#,
    )
    .unwrap();
    state.reload_plugins();

    let task = state
        .dispatch_task(dispatch_req("investigate naming race"))
        .await
        .unwrap()
        .task;
    tokio::time::timeout(Duration::from_secs(8), async {
        while !state
            .get_task(&task.id)
            .is_some_and(|t| t.title == "Initial auto name")
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("creation naming must complete before the terminal report");
    state.set_auto_rename_interval_for_test(Duration::ZERO);
    attach(&state, &task, "slow-topic").await;
    report_title(&state, "slow-topic", "Slow topic");
    tokio::time::timeout(Duration::from_secs(8), async {
        while !plugin.join("started").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the slow evaluation must be running");
    report_title(&state, "slow-topic", "Release blocker");
    wait_for_title(&state, &task.id, "Release blocker").await;
    std::fs::write(plugin.join("release"), "").unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        while !plugin.join("finished").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the old evaluation must finish");
    assert_eq!(state.get_task(&task.id).unwrap().title, "Release blocker");
}

#[tokio::test]
async fn entity_facets_routes_project_account_and_immutable_forum_posts() {
    let home = unique_temp_dir("entity-facets");
    std::fs::create_dir_all(home.join("src/work/.git")).unwrap();
    let state = DaemonState::new(RoutingPolicy::default(), None, None)
        .with_home_dir(home.to_path_buf())
        .with_host_id(HostId("facet-host".into()))
        .with_rex_client(Arc::new(MockRexClient::new()));
    let mut account = make_account("test-account", ProviderKind::Codex);
    account.config_dir = Some("/private/account/config".into());
    // Older wire records can be enrolled and read without a facet map.
    let legacy_account = serde_json::to_string(&account).unwrap();
    assert!(!legacy_account.contains("facets"));
    state
        .upsert_account(serde_json::from_str(&legacy_account).unwrap())
        .await
        .unwrap();
    let db = state.vapor_store().unwrap();
    let (_, post) = db
        .forum_post("work", None, "Title", "synthetic", "original", 1)
        .unwrap();
    let legacy_post:vapor_proto::ForumPost=serde_json::from_value(serde_json::json!({
        "id":"old", "thread_id":"t", "project":"work", "author":"a","body":"legacy","created_at_secs":1
    })).unwrap();
    assert!(legacy_post.facets.is_empty());
    let legacy_project: ProjectInfo = serde_json::from_value(serde_json::json!({
        "name":"work","path":"/src/work","active_rex_session":false
    }))
    .unwrap();
    assert!(legacy_project.facets.is_empty() && legacy_project.facet_id.is_empty());
    let project = state.list_projects().await.remove(0);
    let (addr, server) = spawn_test_server(state.clone()).await;
    let url = |kind: &str, id: &str| format!("/v1/facets/{kind}/{id}?namespace=example%2Fcolor");
    for (kind, id) in [
        ("project", project.facet_id.as_str()),
        ("forum_post", post.id.as_str()),
        ("account", "test-account"),
    ] {
        let uri = url(kind, id);
        assert_eq!(
            http_request(addr, "PATCH", &uri, Some(r#"{"value":"purple"}"#))
                .await
                .0,
            204
        );
        let (status, body) = http_request(addr, "GET", &uri, None).await;
        assert_eq!(status, 200);
        assert_eq!(body, "\"purple\"");
        assert_eq!(
            http_request(addr, "GET", &uri.replace("color", "unrelated"), None)
                .await
                .0,
            404
        );
        assert_eq!(
            http_request(
                addr,
                "PATCH",
                &uri,
                Some(r#"{"value":"blue","namespace":"neighbor"}"#)
            )
            .await
            .0,
            422
        );
    }
    assert_eq!(
        state.snapshot().await.accounts[0].facets["example/color"],
        "purple"
    );
    assert_eq!(
        state.list_projects().await[0].facets["example/color"],
        "purple"
    );
    let visible = db.forum_snapshot("work").unwrap().posts.remove(0);
    assert_eq!(visible.facets["example/color"], "purple");
    assert_eq!(visible.body, "original");
    assert!(
        !serde_json::to_string(&db.pending_outbox_ops(10).unwrap())
            .unwrap()
            .contains("/private/account/config")
    );
    assert_eq!(
        http_request(
            addr,
            "PATCH",
            &url("account", "test-account"),
            Some(r#"{"value":{"credentials":"private"}}"#)
        )
        .await
        .0,
        400
    );
    assert_eq!(
        http_request(
            addr,
            "PATCH",
            &(url("account", "test-account") + "&host_id=wrong"),
            Some(r#"{"value":null}"#)
        )
        .await
        .0,
        404
    );
    assert_eq!(
        http_request(
            addr,
            "PATCH",
            &url("account", "test-account"),
            Some(r#"{"value":null}"#)
        )
        .await
        .0,
        204
    );
    assert!(state.snapshot().await.accounts[0].facets.is_empty());
    server.abort();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn history_is_scoped_to_the_addressed_host_and_rejects_partial_cursors() {
    let dir = unique_temp_dir("history-http");
    let state = DaemonState::new(RoutingPolicy::default(), Some(dir.join("pool.json")), None);
    let (addr, server) = spawn_test_server(state).await;
    let (status, body) = http_request(addr, "GET", "/v1/history/tasks?q=old&limit=1", None).await;
    assert_eq!(status, 200, "{body}");
    let page: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(page["tasks"], serde_json::json!([]));
    assert!(page["next_cursor"].is_null());
    for query in [
        "limit=51",
        "before_id=without-clock",
        "before_updated_at=99",
        "limit=1&limit=2",
        "unexpected=1",
    ] {
        assert_eq!(
            http_request(addr, "GET", &format!("/v1/history/tasks?{query}"), None)
                .await
                .0,
            400,
            "{query}"
        );
    }
    assert_eq!(
        http_request(
            addr,
            "GET",
            "/v1/history/tasks?host_id=some-other-host",
            None
        )
        .await
        .0,
        404
    );
    server.abort();
    let _ = server.await;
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
    // spec[ref writing.send.once-per-request]
    // spec[ref session.title.automatic]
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
            // Dispatch can finish the original icon while the lookup is pending.
            // Allow only that first publication, computed from the original id.
            // Every other field, including any earlier icon, must be unchanged.
            let current = state.get_task(&original.id).unwrap();
            let mut expected = retained;
            if !expected.facets.contains_key("session-art")
                && current.facets.contains_key("session-art")
            {
                expected
                    .facets
                    .insert("session-art".into(), first_icon(&original));
            }
            assert_eq!(current, expected);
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

// spec[ref session.title.automatic]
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
    let (dir, state) = state_with_project("resume-lost", &Arc::new(MockRexClient::new()));
    // A rule that would move or switch any session mentioning "Resume" cannot move one.
    let config = dir.join("home").join(".config").join("vapor");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("routing.toml"),
        "[[rules]]\nprompt_contains = [\"Resume\"]\nset_provider = \"codex\"\nset_cwd = \"/tmp\"\n",
    )
    .unwrap();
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

/// With `routing.scoped` on, the daemon seeds the global definition from the files and
/// places every dispatch where the daemon with the switch off places it, records which
/// settings it read, follows an edited file with a new version, and announces the
/// switch in `/v2/meta`. Off, it records nothing new and announces nothing.
#[tokio::test]
async fn routing_scoped_places_dispatches_as_the_files_do_and_records_what_it_read() {
    use vapor_store::definitions::GLOBAL_OWNER;

    let dir = unique_temp_dir("routing-scoped");
    let home = dir.join("home");
    for project in ["vapor", "billing"] {
        std::fs::create_dir_all(home.join("src").join(project).join(".git")).unwrap();
    }
    let config = home.join(".config").join("vapor");
    std::fs::create_dir_all(&config).unwrap();
    let routing = config.join("routing.toml");
    std::fs::write(
        &routing,
        "max_panes_per_window = 2\n[buckets]\nops = [\"deploy\", \"helm\"]\n\
         [[rules]]\nproject = \"billing\"\nprompt_contains = [\"migration\"]\n\
         set_window = \"db\"\nset_pane = \"migrate\"\nset_provider = \"codex\"\n",
    )
    .unwrap();
    std::fs::write(
        config.join("mission-routing.json"),
        r#"{"version":1,"taste":["opus"],"complex":["sol","opus"],"routine":["neon"]}"#,
    )
    .unwrap();
    std::fs::write(config.join("approvals.json"), r#"{"mode":"review"}"#).unwrap();

    let daemon = |on: bool| {
        let state = DaemonState::new(RoutingPolicy::default(), None, None)
            .with_home_dir(home.clone())
            .with_plugins(PluginRegistry::default())
            .with_rex_client(Arc::new(MockRexClient::new()));
        state.set_routing_scoped(on);
        state
    };
    let (off, on) = (daemon(false), daemon(true));
    let prompts = [
        "@billing run the migration",
        "deploy the helm chart",
        "@vapor fix the flaky test",
        "@billing write the release notes",
        "helm upgrade",
        "@billing migration rollback",
        "deploy again",
        "@vapor investigate the race",
    ];
    let place = |t: &vapor_proto::TaskRecord| {
        (
            t.provider,
            t.project.clone(),
            t.cwd.clone(),
            t.rex_session.clone(),
            t.rex_window.clone(),
            t.rex_block.clone(),
            t.title.clone(),
            t.facets.get("vapor.routing").cloned(),
            t.facets.get("vapor.initial_provider").cloned(),
        )
    };
    let dispatch_both = |prompt: &'static str| {
        let (off, on) = (off.clone(), on.clone());
        async move {
            let req = || DispatchRequest {
                host_id: None,
                prompt: prompt.into(),
                project: None,
                cwd: None,
                provider: None,
            };
            let a = off.dispatch_task(req()).await.unwrap().task;
            let b = on.dispatch_task(req()).await.unwrap().task;
            (a, b)
        }
    };
    let mut global = None;
    for prompt in prompts {
        let (a, b) = dispatch_both(prompt).await;
        assert_eq!(place(&a), place(&b), "{prompt}");
        assert!(!a.facets.contains_key("vapor.settings"), "{prompt}");
        let record = &b.facets["vapor.settings"];
        let mut expected = serde_json::json!({
            "/placement/buckets": "global",
            "/placement/default_provider": "default",
            "/placement/max_panes_per_window": "global",
            "/placement/rules": "global",
        });
        // The billing migration rule pins Codex. All other prompts in this
        // corpus use the classifier and need the version's family orders.
        if prompt.contains("migration") {
            assert_eq!(b.facets["vapor.initial_provider"], true);
        } else {
            assert!(!b.facets.contains_key("vapor.initial_provider"));
            expected["/route/class_orders"] = serde_json::json!("global");
        }
        assert_eq!(record["set_by"], expected, "{prompt}");
        global = Some(record["config"]["global"].as_str().unwrap().to_owned());
    }
    let db = on.vapor_store().unwrap();
    let head = db.definition_head(GLOBAL_OWNER).unwrap().unwrap();
    assert_eq!((head.revision, head.cause.as_str()), (1, "convert"));
    assert_eq!(Some(head.hash.clone()), global);
    let document: serde_json::Value = serde_json::from_slice(&head.body).unwrap();
    assert_eq!(document["settings"]["approvals"]["mode"], "review");
    assert_eq!(
        document["settings"]["route"]["class_orders"]["complex"],
        serde_json::json!(["sol", "opus"])
    );
    assert!(
        off.vapor_store()
            .unwrap()
            .definition_head(GLOBAL_OWNER)
            .unwrap()
            .is_none()
    );

    // An edited file is carried as the next version and both daemons follow it.
    std::fs::write(&routing, "default_provider = \"antigravity\"\n").unwrap();
    let (a, b) = dispatch_both("@vapor polish the docs").await;
    assert_eq!(place(&a), place(&b));
    assert_eq!(b.provider, ProviderKind::Antigravity);
    let head = db.definition_head(GLOBAL_OWNER).unwrap().unwrap();
    assert_eq!(head.revision, 2);
    assert_eq!(b.facets["vapor.settings"]["config"]["global"], head.hash);
    assert_eq!(
        b.facets["vapor.settings"]["set_by"]["/placement/rules"],
        "default"
    );

    // The record is stored with the session record.
    let stored = db.list_tasks().unwrap();
    assert!(
        stored
            .iter()
            .any(|t| t.id == b.id && t.facets.contains_key("vapor.settings"))
    );

    // A file the seeding refuses is read as it always was: here a preferences file
    // today's model route cannot use.
    std::fs::write(config.join("mission-routing.json"), "{ not json").unwrap();
    let (a, b) = dispatch_both("deploy the docs").await;
    assert_eq!(place(&a), place(&b));
    assert!(!b.facets.contains_key("vapor.settings"));
    assert_eq!(
        db.definition_head(GLOBAL_OWNER).unwrap().unwrap().revision,
        2
    );

    for (state, listed) in [(off, false), (on, true)] {
        let (addr, server) = spawn_test_server(state).await;
        let (status, body) = http_request(addr, "GET", "/v2/meta", None).await;
        assert_eq!(status, 200, "{body}");
        let meta: serde_json::Value = serde_json::from_str(&body).unwrap();
        let names: Vec<&str> = meta["features"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["name"].as_str().unwrap())
            .collect();
        assert_eq!(names.contains(&"routing.scoped"), listed, "{names:?}");
        // While the switch is on, the fallback is shown by file, without its contents.
        assert_eq!(
            meta.get("routingScopedFallback").and_then(|v| v.as_str()),
            listed.then_some("mission-routing.json cannot be read"),
            "{meta}"
        );
        server.abort();
        let _ = server.await;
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
