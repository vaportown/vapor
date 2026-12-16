// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Opt-in account-scoped SQLite replication. Every HTTP exchange is bounded and
//! the outbox is acknowledged only after the relay confirms the batch committed.
use axum::body::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
#[cfg(test)]
use vapor_proto::SyncPushRequest;
use vapor_store::VaporStore;
use vapor_store::replication::exchange_reviewed as cycle;
#[cfg(test)]
use vapord::DaemonState;
#[cfg(test)]
use vapord::relay::RelayConfig;
use vapord::sync::{DEVICE_MISMATCH, Job};

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

pub(super) struct Transport {
    uri: hyper::Uri,
    tls: Arc<rustls::ClientConfig>,
    token: String,
}
impl Transport {
    pub(super) fn new(origin: &str, token: &str) -> Result<Self, String> {
        let uri: hyper::Uri = origin
            .trim_end_matches('/')
            .parse()
            .map_err(|_| "invalid relay origin")?;
        let host = uri.host().ok_or("missing relay host")?;
        if uri.path() != "/" && !uri.path().is_empty()
            || uri.query().is_some()
            || uri.authority().is_some_and(|a| a.as_str().contains('@'))
        {
            return Err("expected a relay origin".into());
        }
        if uri.scheme_str() != Some("https")
            && !(uri.scheme_str() == Some("http")
                && host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback()))
        {
            return Err("sync requires HTTPS or loopback HTTP".into());
        }
        vapord::relay::install_tls_provider();
        let tls = vapor_tls::client_config().map_err(|e| e.to_string())?;
        Ok(Self {
            uri,
            tls,
            token: token.into(),
        })
    }
    pub(super) async fn call(
        &self,
        method: &str,
        path: &str,
        body: Bytes,
        mime: &str,
    ) -> Result<Bytes, String> {
        tokio::time::timeout(Duration::from_secs(20), async {
            let host = self
                .uri
                .host()
                .ok_or("missing host")?
                .trim_matches(['[', ']']);
            let secure = self.uri.scheme_str() == Some("https");
            let stream = tokio::net::TcpStream::connect((
                host,
                self.uri.port_u16().unwrap_or(if secure { 443 } else { 80 }),
            ))
            .await
            .map_err(|e| e.to_string())?;
            let stream: Box<dyn Stream> = if secure {
                let name = rustls::pki_types::ServerName::try_from(host.to_owned())
                    .map_err(|e| e.to_string())?;
                Box::new(
                    tokio_rustls::TlsConnector::from(self.tls.clone())
                        .connect(name, stream)
                        .await
                        .map_err(|e| e.to_string())?,
                )
            } else {
                Box::new(stream)
            };
            let (mut send, conn) = http1::handshake(TokioIo::new(stream))
                .await
                .map_err(|e| e.to_string())?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            let mut builder = hyper::Request::builder().method(method).uri(path).header(
                "host",
                self.uri
                    .authority()
                    .ok_or("missing relay authority")?
                    .as_str(),
            );
            if !self.token.is_empty() {
                builder = builder.header("authorization", format!("Bearer {}", self.token));
            }
            let req = builder
                .header("connection", "close")
                .header("content-type", mime)
                .body(Full::new(body))
                .map_err(|_| "invalid sync request")?;
            let resp = send.send_request(req).await.map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                let status = resp.status().as_u16();
                let delay = resp
                    .headers()
                    .get(hyper::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                    .filter(|_| matches!(status, 429 | 503));
                let body = if matches!(status, 400 | 409 | 413 | 422) {
                    Limited::new(resp.into_body(), 4096)
                        .collect()
                        .await
                        .map(|b| b.to_bytes())
                        .unwrap_or_default()
                } else {
                    Bytes::new()
                };
                let mut failure = vapor_proto::sync_http_error(status, &body);
                if let Some(seconds) = delay {
                    failure.push_str(&format!(" retryAfter={}", seconds.clamp(1, 3600)));
                }
                return Err(failure);
            }
            Limited::new(resp.into_body(), 8 * 1024 * 1024)
                .collect()
                .await
                .map(|c| c.to_bytes())
                .map_err(|_| "sync response exceeded limit".into())
        })
        .await
        .map_err(|_| "relay sync timeout")?
    }
}

#[derive(Deserialize)]
struct Identity {
    device: Id,
    user: Id,
}
#[derive(Deserialize)]
struct Id {
    id: String,
}
impl vapor_store::replication::ReplicaTransport for Transport {
    async fn call(
        &self,
        method: &str,
        path: &str,
        body: Vec<u8>,
        mime: &str,
    ) -> Result<Vec<u8>, String> {
        Transport::call(self, method, path, body.into(), mime)
            .await
            .map(|bytes| bytes.to_vec())
    }
}

/// Ask the relay which device and account the token names.
async fn identity(client: &Transport) -> Result<Bytes, String> {
    client
        .call(
            "GET",
            "/api/device/current",
            Bytes::new(),
            "application/json",
        )
        .await
}

// A previously returned device ID is only a consistency check. Bind the
// freshly authenticated destination before touching any outbound data.
fn bind(
    client: &Transport,
    db: &VaporStore,
    raw: &[u8],
    expected: Option<&str>,
) -> Result<String, String> {
    let identity: Identity = serde_json::from_slice(raw).map_err(|_| "invalid relay identity")?;
    let valid =
        |id: &str| !id.trim().is_empty() && id.len() <= 256 && !id.chars().any(char::is_control);
    if !valid(&identity.user.id)
        || !valid(&identity.device.id)
        || expected.is_some_and(|id| id != identity.device.id)
    {
        return Err(DEVICE_MISMATCH.into());
    }
    db.bind_sync_account(&client.uri.to_string(), &identity.user.id)?;
    Ok(identity.device.id)
}

#[cfg(test)]
async fn verified_device(
    client: &Transport,
    db: &VaporStore,
    expected: Option<&str>,
) -> Result<String, String> {
    bind(client, db, &identity(client).await?, expected)
}

/// A relay that did not answer, or answered with a server error or a limit,
/// has said nothing about the identity. Any other client error is a refusal.
fn unreachable(error: &str) -> bool {
    error
        .strip_prefix("relay returned HTTP ")
        .and_then(|rest| rest.get(..3)?.parse::<u16>().ok())
        .is_none_or(|status| status >= 500 || matches!(status, 408 | 429))
}

/// One cycle for the daemon. Each cycle asks the relay which device and
/// account the token names, and approved rows are sent only in a cycle that
/// got an answer and bound it. A pull reads with the token alone, so a device
/// verified earlier in the daemon's run goes on pulling while the relay cannot
/// answer. The rows that waited are reported as a push the relay did not take.
async fn exchange(
    client: &Transport,
    db: &VaporStore,
    job: &Job,
) -> Result<vapord::sync::Reply, String> {
    let cached = job.device.as_deref();
    let (device, outage) = match identity(client).await {
        Ok(raw) => (bind(client, db, &raw, cached)?, None),
        Err(error) => match cached.filter(|_| unreachable(&error)) {
            Some(device) => (device.to_owned(), Some(error)),
            None => return Err(error),
        },
    };
    let verified = outage.is_none();
    let mut page = cycle(client, db, &device, job.pull, job.push && verified).await?;
    // An unreadable grant counts as rows that waited, so the daemon asks again.
    if job.push && !verified && db.has_approved_ops().unwrap_or(true) {
        page.write_error = outage;
    }
    Ok(page)
}

pub fn execute(input: &[u8]) -> Result<(), String> {
    let job: Job = serde_json::from_slice(input).map_err(|_| "invalid sync job")?;
    let io = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let result = io.block_on(async {
        let client = Transport::new(&job.origin, &job.token)?;
        let db = VaporStore::open(&job.path, &job.host)?;
        #[cfg(unix)]
        if let Some(dir) = std::env::var_os("VAPOR_LOCAL_PLUGIN_DIR") {
            // Invalid drafts remain editable. A source error must not block unrelated sync.
            super::ejected::publish(&db, &job.path, std::path::Path::new(&dir));
        }
        exchange(&client, &db, &job).await
    });
    serde_json::to_writer(std::io::stdout().lock(), &result).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        routing::{get, post},
    };
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    fn test_config(url: String) -> RelayConfig {
        RelayConfig {
            relay_url: url,
            token: "synthetic".into(),
            host_id: "fixture".into(),
            host_name: "fixture".into(),
        }
    }

    #[tokio::test]
    async fn cached_device_cannot_redirect_a_reviewed_upload() {
        let db = VaporStore::open_in_memory("fixture").unwrap();
        let change = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let version = change.clone();
        let routes = Router::new().route(
            "/api/device/current",
            get(move || {
                let v = version.load(Ordering::SeqCst);
                async move {
                    let (user, device) = match v {
                        0 => ("owner", "one"),
                        1 => ("other", "one"),
                        2 => ("owner", "two"),
                        3 => ("owner", ""),
                        _ => ("owner\n", "one"),
                    };
                    Json(json!({"device":{"id": device},"user":{"id":user}}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let client = Transport::new(&origin, "synthetic").unwrap();
        let id = verified_device(&client, &db, None).await.unwrap();
        let reviewed = db.sync_upload_preview().unwrap();
        assert_eq!(reviewed.account.as_deref(), Some("owner"));
        for v in 1..=4 {
            change.store(v, Ordering::SeqCst);
            assert!(verified_device(&client, &db, Some(&id)).await.is_err());
            assert_eq!(reviewed, db.sync_upload_preview().unwrap());
        }
        server.abort();
    }

    #[tokio::test]
    async fn an_unreachable_identity_check_holds_the_push_and_lets_a_cached_device_pull() {
        let db = VaporStore::open_in_memory("fixture").unwrap();
        // 0 answers, 503 and 401 refuse, and 2 names another device.
        let identity = Arc::new(AtomicUsize::new(0));
        let (checks, pushes) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let pulls = Arc::new(AtomicUsize::new(0));
        let (answer, checked, pushed) = (identity.clone(), checks.clone(), pushes.clone());
        let pulled = pulls.clone();
        let routes = Router::new()
            .route(
                "/api/device/current",
                get(move || {
                    checked.fetch_add(1, Ordering::SeqCst);
                    let reply = match answer.load(Ordering::SeqCst) {
                        0 => Ok(Json(json!({"device":{"id":"one"},"user":{"id":"owner"}}))),
                        2 => Ok(Json(json!({"device":{"id":"two"},"user":{"id":"owner"}}))),
                        status => Err(axum::http::StatusCode::from_u16(status as u16).unwrap()),
                    };
                    async move { reply }
                }),
            )
            .route(
                "/api/relay/v1/sync/push",
                post(move |Json(req): Json<SyncPushRequest>| {
                    pushed.fetch_add(1, Ordering::SeqCst);
                    async move { Json(json!({"accepted":req.ops.len(),"serverSeq":0})) }
                }),
            )
            .route(
                "/api/relay/v1/sync/pull",
                get(move || {
                    pulled.fetch_add(1, Ordering::SeqCst);
                    async { Json(json!({"headSeq":0,"watermarkSeq":0,"changes":[]})) }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let client = Transport::new(&origin, "synthetic").unwrap();
        let mut job = Job {
            origin,
            token: "synthetic".into(),
            host: "fixture".into(),
            path: "unused.db".into(),
            device: None,
            pull: true,
            push: true,
        };
        let approve = || {
            db.forum_post("project", None, "Discussion", "test", "synthetic", 1)
                .unwrap();
            let view = db.sync_upload_preview().unwrap();
            let forum = [vapor_store::replication::UploadKind::Forum];
            db.set_sync_uploads(&view.revision, &forum, &[]).unwrap();
        };

        // The first cycle has no device to fall back on.
        identity.store(503, Ordering::SeqCst);
        assert!(exchange(&client, &db, &job).await.is_err());
        identity.store(0, Ordering::SeqCst);
        job.device = Some(exchange(&client, &db, &job).await.unwrap().device);
        assert_eq!(job.device.as_deref(), Some("one"));

        // A cached device pulls through an outage. With nothing approved to
        // send, the outage is not a push problem.
        let asked = checks.load(Ordering::SeqCst);
        identity.store(503, Ordering::SeqCst);
        let page = exchange(&client, &db, &job).await.unwrap();
        assert_eq!(page.device, "one");
        assert_eq!(page.write_error, None);
        assert_eq!(checks.load(Ordering::SeqCst), asked + 1);
        assert_eq!(pulls.load(Ordering::SeqCst), 2);

        // Approved rows wait for the check. The pull does not.
        approve();
        let page = exchange(&client, &db, &job).await.unwrap();
        assert_eq!(page.device, "one");
        assert!(page.write_error.unwrap().contains("HTTP 503"));
        assert_eq!(checks.load(Ordering::SeqCst), asked + 2);
        assert_eq!(pulls.load(Ordering::SeqCst), 3);
        assert_eq!(pushes.load(Ordering::SeqCst), 0);
        assert!(db.has_approved_ops().unwrap());

        // A refusal or another device is not an outage: nothing moves.
        for refusal in [401, 2] {
            identity.store(refusal, Ordering::SeqCst);
            assert!(exchange(&client, &db, &job).await.is_err());
        }
        assert_eq!(pulls.load(Ordering::SeqCst), 3);
        assert_eq!(pushes.load(Ordering::SeqCst), 0);

        identity.store(0, Ordering::SeqCst);
        let page = exchange(&client, &db, &job).await.unwrap();
        assert_eq!(page.write_error, None);
        assert_eq!(pushes.load(Ordering::SeqCst), 1);
        assert!(!db.has_approved_ops().unwrap());
        server.abort();
    }

    #[tokio::test]
    async fn quota_retry_and_sequenced_pull_preserve_pending_local_edits() {
        let state = DaemonState::new(Default::default(), None, None);
        let db = state.vapor_store().unwrap();
        let quota = Arc::new(AtomicBool::new(true));
        let q = quota.clone();
        let routes = Router::new()
            .route("/api/relay/v1/sync/push",post(move |headers:axum::http::HeaderMap, Json(req):Json<SyncPushRequest>| {
                let reject=q.swap(false,Ordering::SeqCst);
                async move {
                    assert_eq!(headers["authorization"],"Bearer synthetic");
                    assert_eq!(req.device_id,"device-1");
                    assert_eq!(req.ops.len(),2);
                    Json(json!({"accepted":if reject {0} else {2},"serverSeq":4,"rejectedQuota":reject}))
                }
            }))
            .route("/api/relay/v1/sync/pull",get(||async {
                Json(json!({"headSeq":4,"watermarkSeq":0,"changes":[{"namespace":"core","table":"core_tasks","pk":"foreign","op":"upsert","serverSeq":4,
                    "hlc":"18000000000000000-0000000000000002","fence":0,"colHlcs":{},"envelope":{
                    "id":"foreign","prompt":"test","project":"test","title":"Remote session","state":"working","cwd":"/tmp","rex_session":"other",
                    "provider":"codex","headline":"remote","created_at_secs":1,"updated_at_secs":2,"pid":42,"host_id":"another-machine"}}]}))
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let client = Transport::new(&test_config(origin.clone()).relay_url, "synthetic").unwrap();
        db.bind_sync_account(&origin, "owner").unwrap();
        assert!(db.bind_sync_account(&origin, "other").is_err());
        db.forum_post(
            "project",
            None,
            "Discussion",
            "test",
            "synthetic fixture",
            1,
        )
        .unwrap();
        // Pulls may proceed while the person is reviewing the queue.
        // Neither a previous account pin nor --sync grants an upload.
        let initial = cycle(&client, &db, "device-1", true, true).await.unwrap();
        assert!(!initial.changes.is_empty());
        assert!(quota.load(Ordering::SeqCst));
        assert_eq!(db.outbox_len().unwrap(), 2);
        let view = db.sync_upload_preview().unwrap();
        db.set_sync_uploads(
            &view.revision,
            &[vapor_store::replication::UploadKind::Forum],
            &[],
        )
        .unwrap();
        let page = cycle(&client, &db, "device-1", true, true).await.unwrap();
        assert!(page.write_error.as_deref().unwrap().contains("quota"));
        assert_eq!(db.outbox_len().unwrap(), 2);
        state.merge_remote_tasks(&db, &page.changes).unwrap();
        assert_eq!(db.sync_watermark_seq().unwrap(), 4);
        let retried = cycle(&client, &db, "device-1", false, true).await.unwrap();
        assert!(retried.write_error.is_none());
        assert_eq!(db.outbox_len().unwrap(), 0);
        assert_eq!(db.sync_watermark_seq().unwrap(), 4);
        let task = state.get_task("foreign").unwrap();
        assert_eq!(task.pid, None);
        assert_eq!(task.title, "Remote session");
        assert!(state.focus_task("foreign").await.is_err());
        assert_eq!(Value::from(task.host_id.unwrap().0), "another-machine");
        server.abort();
    }
}
