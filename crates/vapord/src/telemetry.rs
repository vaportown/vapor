// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! vapord's side of usage telemetry: the daemon records `session_started`,
//! `rotation_performed`, its daily activity, and its panics, and it is the one process
//! that sends. Every [`FLUSH_INTERVAL`] it rereads the consent file, asks vapor.town's
//! `/t/config` once a day, and posts the spool to `/t/batch`; a failed post drops what
//! it took. Nothing is sent while telemetry is off or the first-run notice is unshown.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::http::Uri;
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::watch;
use vapor_proto::{PoolEvent, ProviderKind};
use vapor_telemetry::{self as telemetry, App, Event, Harness, Off, Recorder, State};

/// How long after start the first send waits.
const FIRST_FLUSH: Duration = Duration::from_secs(60);
/// How often the spool is sent.
const FLUSH_INTERVAL: Duration = Duration::from_secs(15 * 60);
/// The most time one request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// How many session and rotation keys are remembered to count each once.
const SEEN_LIMIT: usize = 4096;

/// Sets up the recorder and the panic hook. Call once, before serving.
pub(crate) fn init() {
    if telemetry::init(App::Daemon).is_some() {
        telemetry::install_panic_hook(|| {});
    }
}

fn harness(provider: ProviderKind) -> Harness {
    match provider {
        ProviderKind::Claude => Harness::Claude,
        ProviderKind::Codex => Harness::Codex,
        ProviderKind::Antigravity => Harness::Agy,
    }
}

static SEEN: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// Whether `key` is new. Wrappers repeat their reports, so each session start and each
/// rotation is counted once.
fn first_time(key: String) -> bool {
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(HashSet::new);
    if seen.len() >= SEEN_LIMIT {
        seen.clear();
    }
    seen.insert(key)
}

/// The telemetry event a pool event stands for, with the key that makes it count once.
/// The key stays in this process; only the harness name is recorded.
fn event_for(event: &PoolEvent) -> Option<(String, Event)> {
    match event {
        PoolEvent::SessionStarted {
            session_id,
            provider,
            ..
        } => Some((
            format!("start:{}", session_id.0),
            Event::SessionStarted(harness(*provider)),
        )),
        PoolEvent::HandoffCommitted(receipt) => Some((
            format!("swap:{}:{}", receipt.session_id.0, receipt.swap_epoch.0),
            Event::RotationPerformed(harness(receipt.to_provider)),
        )),
        _ => None,
    }
}

/// Records `session_started` and `rotation_performed` from the daemon's pool events.
pub(crate) fn note_pool_event(event: &PoolEvent) {
    let Some(recorder) = telemetry::global() else {
        return;
    };
    if let Some((key, event)) = event_for(event)
        && first_time(key)
    {
        recorder.record(event);
    }
}

/// vapor.town rejected the device token `token`: while `cloud.json` still holds it,
/// telemetry forgets the user id, so events stop arriving under a revoked device or a
/// deleted account.
pub(crate) fn device_rejected(token: &str) {
    if let Some(recorder) = telemetry::global() {
        recorder.device_rejected(token);
    }
}

/// vapor.town accepted the device token `token`: an earlier rejection of it was
/// transient.
pub(crate) fn device_accepted(token: &str) {
    if let Some(recorder) = telemetry::global() {
        recorder.device_accepted(token);
    }
}

/// Starts the sender, unless an override or debug mode turned sending off for this
/// process.
pub(crate) fn spawn_flusher(
    mut shutdown: watch::Receiver<bool>,
) -> Option<tokio::task::JoinHandle<()>> {
    let recorder = telemetry::global()?;
    // Debug mode prints events and sends nothing, so it starts no sender at all.
    if recorder.debug() || matches!(recorder.state(), State::Off(Off::Override(_))) {
        return None;
    }
    Some(crate::spawn_background(async move {
        let base = telemetry::base_url();
        let mut delay = FIRST_FLUSH;
        loop {
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                _ = shutdown.changed() => break,
            }
            delay = FLUSH_INTERVAL;
            flush_once(recorder, &base).await;
        }
    }))
}

/// One send: daily activity, the `/t/config` answer when due, then the spool.
pub(crate) async fn flush_once(recorder: &Recorder, base: &str) {
    recorder.refresh();
    recorder.daily_active();
    if recorder.remote_config_due()
        && let Ok((200, body)) = request(base, "GET", "/t/config", Vec::new()).await
    {
        recorder.store_remote_config(&body);
    }
    for body in recorder.take_batches() {
        if !matches!(
            request(base, "POST", "/t/batch", body).await,
            Ok((200..=299, _))
        ) {
            break;
        }
    }
}

async fn request(
    base: &str,
    method: &str,
    path: &str,
    body: Vec<u8>,
) -> Result<(u16, Bytes), String> {
    tokio::time::timeout(REQUEST_TIMEOUT, exchange(base, method, path, body))
        .await
        .map_err(|_| "telemetry request timed out".to_string())?
}

async fn exchange(
    base: &str,
    method: &str,
    path: &str,
    body: Vec<u8>,
) -> Result<(u16, Bytes), String> {
    let uri: Uri = base.parse().map_err(|_| "invalid telemetry URL")?;
    let authority = uri.authority().ok_or("telemetry URL needs a host")?;
    if authority.as_str().contains('@') || uri.query().is_some() || uri.path() != "/" {
        return Err("telemetry URL must name only a server".into());
    }
    send(connect(&uri).await?, authority.as_str(), method, path, body).await
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// Connects to the server in `uri` over TLS. Plain HTTP reaches only this machine.
async fn connect(uri: &Uri) -> Result<Box<dyn Stream>, String> {
    let host = uri.host().unwrap_or_default().trim_matches(['[', ']']);
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    let (tls, port) = match uri.scheme_str() {
        Some("https") => (true, 443),
        Some("http") if loopback => (false, 80),
        _ => return Err("telemetry requires TLS outside this machine".into()),
    };
    let socket = TcpStream::connect((host, uri.port_u16().unwrap_or(port)))
        .await
        .map_err(|e| e.to_string())?;
    if tls {
        let trusted = vapor_tls::client_config().map_err(|e| e.to_string())?;
        secure(socket, host, trusted).await
    } else {
        Ok(Box::new(socket))
    }
}

async fn secure(
    socket: TcpStream,
    host: &str,
    trusted: Arc<rustls::ClientConfig>,
) -> Result<Box<dyn Stream>, String> {
    let name = ServerName::try_from(host.to_owned()).map_err(|e| e.to_string())?;
    let stream = tokio_rustls::TlsConnector::from(trusted)
        .connect(name, socket)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Box::new(stream))
}

async fn send(
    io: Box<dyn Stream>,
    authority: &str,
    method: &str,
    path: &str,
    body: Vec<u8>,
) -> Result<(u16, Bytes), String> {
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(io))
        .await
        .map_err(|e| e.to_string())?;
    crate::spawn_background(async move {
        let _ = connection.await;
    });
    let request = hyper::Request::builder()
        .method(method)
        .uri(path)
        .header("host", authority)
        .header("content-type", "application/json")
        .header("user-agent", concat!("vapord/", env!("CARGO_PKG_VERSION")))
        .header("connection", "close")
        .body(Full::new(Bytes::from(body)))
        .map_err(|e| e.to_string())?;
    let response = sender
        .send_request(request)
        .await
        .map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    let body = Limited::new(response.into_body(), 64 * 1024)
        .collect()
        .await
        .map_err(|e| e.to_string())?
        .to_bytes();
    Ok((status, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use vapor_proto::{AccountId, HandoffReceipt, SessionId, SwapEpoch};
    use vapor_telemetry::{Context, Paths};

    fn temp(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "vapord-telemetry-{label}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn recorder(dir: &Path) -> Recorder {
        let context = Context {
            app: App::Daemon,
            app_version: "0.7.9",
            build: "local",
            channel: "stable",
            os: "linux",
            os_version: "6.8".into(),
            arch: "x86_64",
            install_method: "script",
        };
        let paths = Paths {
            consent: dir.join("config/telemetry.json"),
            state_dir: dir.join("state"),
            cloud: dir.join("config/cloud.json"),
        };
        Recorder::new(context, paths, Vec::new(), false)
    }

    #[test]
    fn session_starts_and_rotations_map_to_harness_names_only() {
        let started = PoolEvent::SessionStarted {
            session_id: SessionId("sess-1".into()),
            account_id: AccountId("claude:work".into()),
            provider: ProviderKind::Antigravity,
            cwd: "/Users/me/secret-project".into(),
            started_at_secs: 1,
        };
        let (key, event) = event_for(&started).unwrap();
        assert_eq!(event, Event::SessionStarted(Harness::Agy));
        assert!(first_time(key.clone()));
        assert!(!first_time(key));
        let swapped = PoolEvent::HandoffCommitted(HandoffReceipt {
            session_id: SessionId("sess-1".into()),
            swap_epoch: SwapEpoch(2),
            from_account: AccountId("codex:a".into()),
            to_account: AccountId("claude:b".into()),
            to_provider: ProviderKind::Claude,
            committed_at_secs: 2,
            reason: None,
        });
        assert_eq!(
            event_for(&swapped).unwrap().1,
            Event::RotationPerformed(Harness::Claude)
        );
    }

    type Seen = Arc<Mutex<Vec<(String, String)>>>;

    /// Answers one request: `/t/config` answers `config`, and every body is recorded.
    async fn answer(mut sock: impl Stream, config: &str, log: &Seen) {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let n = sock.read(&mut chunk).await.unwrap_or(0);
            buf.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&buf).to_string();
            if let Some(end) = text.find("\r\n\r\n") {
                let len = text[..end]
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if buf.len() >= end + 4 + len || n == 0 {
                    break;
                }
            } else if n == 0 {
                break;
            }
        }
        let text = String::from_utf8_lossy(&buf).to_string();
        let line = text.lines().next().unwrap_or_default().to_string();
        let body = text
            .split("\r\n\r\n")
            .nth(1)
            .unwrap_or_default()
            .to_string();
        let reply = if line.starts_with("GET /t/config") {
            config
        } else {
            r#"{"status":1}"#
        };
        log.lock().unwrap().push((line, body));
        let resp = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
            reply.len()
        );
        let _ = sock.write_all(resp.as_bytes()).await;
        let _ = sock.flush().await;
    }

    async fn serve(config: &'static str) -> (String, Seen) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Seen::default();
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                answer(sock, config, &log).await;
            }
        });
        (base, seen)
    }

    /// The daemon opens TLS itself, with no helper program, and sends nothing to a server
    /// whose certificate it doesn't trust.
    #[tokio::test]
    async fn a_batch_goes_over_tls_to_a_trusted_server_only() {
        let provider = || Arc::new(vapor_tls::crypto_provider());
        let leaf = include_bytes!("../../vapor-tls/tests/fixtures/turn-test-leaf.der");
        let key = include_bytes!("../../vapor-tls/tests/fixtures/turn-test-leaf.key.der");
        let server = rustls::ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.to_vec().into()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(key.to_vec().into()),
            )
            .unwrap();
        let mut roots = rustls::RootCertStore::empty();
        let ca = include_bytes!("../../vapor-tls/tests/fixtures/turn-test-ca.der");
        roots.add(ca.to_vec().into()).unwrap();
        let trusting = rustls::ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Seen::default();
        let log = seen.clone();
        tokio::spawn(async move {
            let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
            while let Ok((sock, _)) = listener.accept().await {
                if let Ok(sock) = acceptor.accept(sock).await {
                    answer(sock, "", &log).await;
                }
            }
        });

        let socket = TcpStream::connect(addr).await.unwrap();
        let release = vapor_tls::client_config().unwrap();
        assert!(secure(socket, "turn.test", release).await.is_err());

        let socket = TcpStream::connect(addr).await.unwrap();
        let io = secure(socket, "turn.test", Arc::new(trusting))
            .await
            .unwrap();
        let reply = send(io, "turn.test", "POST", "/t/batch", b"events".to_vec()).await;
        assert_eq!(reply.unwrap().0, 200);
        assert_eq!(
            *seen.lock().unwrap(),
            [("POST /t/batch HTTP/1.1".to_owned(), "events".to_owned())]
        );
    }

    #[tokio::test]
    async fn plain_http_and_anything_but_a_server_name_are_refused_before_connecting() {
        for base in [
            "http://telemetry.example",
            "ftp://127.0.0.1",
            "https://person:word@127.0.0.1:1",
            "https://127.0.0.1:1/elsewhere",
        ] {
            let refused = exchange(base, "POST", "/t/batch", Vec::new()).await;
            assert!(refused.unwrap_err().starts_with("telemetry"), "{base}");
        }
    }

    #[tokio::test]
    async fn sends_the_spool_after_the_notice_and_honours_the_kill_switch() {
        let dir = temp("flush");
        let r = recorder(&dir);
        let (base, seen) = serve(r#"{"enabled":true,"sampleRate":1.0,"minVersion":{}}"#).await;

        // Before the notice: nothing is sent.
        flush_once(&r, &base).await;
        assert!(seen.lock().unwrap().is_empty());

        r.mark_notice_shown().unwrap();
        r.record(Event::SessionStarted(Harness::Codex));
        flush_once(&r, &base).await;
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests[0].0, "GET /t/config HTTP/1.1");
        assert_eq!(requests[1].0, "POST /t/batch HTTP/1.1");
        let batch: serde_json::Value = serde_json::from_str(&requests[1].1).unwrap();
        let names: Vec<_> = batch["batch"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["event"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            names,
            ["install_first_run", "session_started", "app_daily_active"]
        );
        assert!(r.take_batches().is_empty());

        let dir2 = temp("kill");
        let r2 = recorder(&dir2);
        let (base2, seen2) = serve(r#"{"enabled":false,"sampleRate":1.0}"#).await;
        r2.mark_notice_shown().unwrap();
        r2.record(Event::SessionStarted(Harness::Claude));
        flush_once(&r2, &base2).await;
        let requests = seen2.lock().unwrap().clone();
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert_eq!(r2.state(), State::Off(Off::KillSwitch));
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(dir2);
    }
}
