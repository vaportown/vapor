// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Serial POSTs to one pinned origin. A connection belongs to one client.
//! No redirects, proxy discovery, automatic retries, or unbounded buffering.

use super::super::sync::{MAX_BODY, PULL, PUSH};
use super::{Error, MAX_BYTES, PREFIX, Reader, RelayHttp, Reply, Result, decode, generation};
use http_body_util::{BodyExt, Full};
use hyper::{
    Request, Uri,
    body::Bytes,
    header::{
        AUTHORIZATION, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HOST, HeaderMap, HeaderValue,
    },
};
use hyper_util::rt::TokioIo;
use std::{
    sync::{Arc, OnceLock, mpsc},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    runtime::Runtime,
    sync::Semaphore,
    time::Instant,
};
use vapor_store::VaporStore;
use zeroize::Zeroizing;

const CAP: usize = 8 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_ACTIVE: usize = 12;
static RETAINED: Semaphore = Semaphore::const_new(MAX_ACTIVE);

#[derive(Clone)]
struct Endpoint {
    host: String,
    port: u16,
    authority: String,
    tls: bool,
}

impl Endpoint {
    fn parse(origin: &str) -> Result<Self> {
        if origin.len() > 512 || !origin.is_ascii() || origin.contains(['@', '?', '#', '\\', '%']) {
            return Err(Error::Invalid);
        }
        let uri: Uri = origin.parse().map_err(|_| Error::Invalid)?;
        if uri.scheme_str() != Some("https") || uri.path() != "/" {
            return Err(Error::Denied);
        }
        let authority = uri.authority().ok_or(Error::Invalid)?.as_str();
        let host = uri.host().ok_or(Error::Invalid)?;
        let suffix = authority.strip_prefix(host).ok_or(Error::Invalid)?;
        let port = if suffix.is_empty() {
            443
        } else {
            let text = suffix.strip_prefix(':').ok_or(Error::Invalid)?;
            let n = text.parse::<u16>().map_err(|_| Error::Invalid)?;
            if n == 0 || n.to_string() != text {
                return Err(Error::Invalid);
            }
            n
        };
        let host = host.trim_matches(['[', ']']);
        rustls::pki_types::ServerName::try_from(host).map_err(|_| Error::Invalid)?;
        Ok(Self {
            host: host.into(),
            port,
            authority: authority.into(),
            tls: true,
        })
    }

    async fn connect(&self) -> Result<Connection> {
        let socket = TcpStream::connect((self.host.as_str(), self.port))
            .await
            .map_err(|_| Error::Transport)?;
        if !self.tls {
            #[cfg(test)]
            if self.host == "127.0.0.1" {
                return handshake(socket, &RETAINED).await;
            }
            return Err(Error::Denied);
        }
        static TLS: OnceLock<Option<Arc<rustls::ClientConfig>>> = OnceLock::new();
        let config = TLS
            .get_or_init(|| vapor_tls::client_config().ok())
            .as_ref()
            .ok_or(Error::Transport)?;
        let name = rustls::pki_types::ServerName::try_from(self.host.clone())
            .map_err(|_| Error::Invalid)?;
        let stream = tokio_rustls::TlsConnector::from(config.clone())
            .connect(name, socket)
            .await
            .map_err(|_| Error::Transport)?;
        handshake(stream, &RETAINED).await
    }

    async fn send(
        &self,
        idle: Option<Connection>,
        request: Request<Full<Bytes>>,
        max_reply: usize,
    ) -> Result<(Reply, Option<Connection>)> {
        // Only reconnect before handing the request to Hyper. After that the
        // peer may have committed it. The sync protocol owns reconciliation.
        let mut connection = if let Some(mut prior) = idle
            && prior.available(Instant::now())
            && prior.sender.ready().await.is_ok()
        {
            prior
        } else {
            self.connect().await?
        };
        let reply = exchange(&mut connection.sender, request, max_reply).await?;
        let retain = (200..300).contains(&reply.status) && connection.available(Instant::now());
        Ok((reply, retain.then_some(connection)))
    }
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>> {
    let mut values = headers.get_all(name).iter();
    let first = values
        .next()
        .map(|v| v.to_str().map_err(|_| Error::Invalid))
        .transpose()?;
    if values.next().is_some() {
        return Err(Error::Invalid);
    }
    Ok(first)
}

struct Driver<T>(tokio::task::JoinHandle<T>);
impl<T> Drop for Driver<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

type Sender = hyper::client::conn::http1::SendRequest<Full<Bytes>>;

struct Connection {
    sender: Sender,
    _driver: Driver<()>,
    reuse_until: Option<Instant>,
}

impl Connection {
    fn available(&self, now: Instant) -> bool {
        self.reuse_until.is_some_and(|deadline| now < deadline) && !self.sender.is_closed()
    }
}

async fn handshake<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    stream: S,
    retained: &'static Semaphore,
) -> Result<Connection> {
    let (sender, connection) = hyper::client::conn::http1::Builder::new()
        .max_headers(64)
        .max_buf_size(32 * 1024)
        .handshake(TokioIo::new(stream))
        .await
        .map_err(|_| Error::Transport)?;
    // Limit retained sockets separately from active requests. At capacity,
    // use a one-shot connection. The driver releases its slot even if the
    // client stays idle. Allow a full request timeout after the last start.
    let slot = retained.try_acquire().ok();
    let deadline = Instant::now() + TIMEOUT;
    let reuse_until = slot.is_some().then_some(deadline);
    let driver = Driver(tokio::spawn(async move {
        let _slot = slot;
        let _ = tokio::time::timeout_at(deadline + TIMEOUT, connection).await;
    }));
    Ok(Connection {
        sender,
        _driver: driver,
        reuse_until,
    })
}

async fn exchange(
    sender: &mut Sender,
    request: Request<Full<Bytes>>,
    limit: usize,
) -> Result<Reply> {
    let binary = request.uri().path() == "/api/relay/v2/sealed/files/get";
    let response = sender
        .send_request(request)
        .await
        .map_err(|_| Error::Transport)?;
    let status = response.status();
    if status.is_redirection() {
        return Err(Error::Denied);
    }
    let cap = if status.is_success() {
        limit
    } else {
        limit.min(4096)
    };
    let h = response.headers();
    if h.contains_key(CONTENT_ENCODING)
        || h.get(CONTENT_LENGTH).is_some_and(|n| {
            n.to_str()
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .is_none_or(|n| n > cap as u64)
        })
    {
        return Err(Error::Limit);
    }
    if status.is_success() && status.as_u16() != 204 {
        let mime = header(h, CONTENT_TYPE.as_str())?
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("");
        if mime
            != if binary {
                "application/octet-stream"
            } else {
                "application/json"
            }
        {
            return Err(Error::Invalid);
        }
    }
    let mut refs = Vec::new();
    if let Some(raw) = header(h, "x-vapor-refs")?.filter(|s| !s.is_empty()) {
        if !binary || raw.len() > 64 * 65 - 1 {
            return Err(Error::Invalid);
        }
        for text in raw.split(',') {
            decode::<32>(text)?;
            refs.push(text.to_owned());
        }
    }
    let incarnation = header(h, "x-vapor-generation")?.map(str::to_owned);
    if let Some(value) = &incarnation {
        if !binary {
            return Err(Error::Invalid);
        }
        generation(value)?;
    }
    let mut data = Vec::new();
    let mut body = response.into_body();
    while let Some(frame) = body.frame().await {
        let chunk = frame
            .map_err(|_| Error::Transport)?
            .into_data()
            .map_err(|_| Error::Invalid)?;
        if chunk.len() > cap - data.len() {
            return Err(Error::Limit);
        }
        data.extend_from_slice(&chunk);
    }
    Ok(Reply {
        status: status.as_u16(),
        body: data,
        refs,
        generation: incarnation,
    })
}

/// Build from one already-paired device's credential and matching HTTPS
/// origin. Run blocking operations on a worker thread outside the UI.
pub struct AuthenticatedHttp<'a> {
    db: &'a VaporStore,
    reader: &'a Reader<'a>,
    origin: String,
    account: String,
    endpoint: Endpoint,
    idle: Option<Connection>,
    bearer: Zeroizing<String>,
    author: String,
    group: String,
    head: String,
}

impl<'a> AuthenticatedHttp<'a> {
    pub fn new(
        db: &'a VaporStore,
        origin: &str,
        account: &str,
        credential: &str,
        reader: &'a Reader<'a>,
    ) -> Result<Self> {
        let endpoint = Endpoint::parse(origin)?;
        if !reader.legacy_ended() || !db.sealed_origin_matches(reader, origin, account) {
            return Err(Error::Denied);
        }
        let token = credential.strip_prefix("vpt_").ok_or(Error::Denied)?;
        if token.len() != 64
            || !token
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Error::Denied);
        }
        Ok(Self {
            db,
            reader,
            origin: origin.to_owned(),
            account: account.to_owned(),
            endpoint,
            idle: None,
            bearer: Zeroizing::new(format!("Bearer {credential}")),
            author: reader.author(),
            group: reader.group_id(),
            head: reader.head(),
        })
    }

    #[cfg(test)]
    pub(super) fn fixture(
        db: &'a VaporStore,
        port: u16,
        credential: &str,
        reader: &'a Reader<'a>,
    ) -> Result<Self> {
        Self::new(
            db,
            &format!("https://127.0.0.1:{port}"),
            "fixture",
            credential,
            reader,
        )?
        .test_loopback(port)
    }

    #[cfg(test)]
    pub(super) fn test_loopback(mut self, port: u16) -> Result<Self> {
        if self.origin != format!("https://127.0.0.1:{port}") || self.account != "fixture" {
            return Err(Error::Denied);
        }
        self.endpoint.tls = false;
        Ok(self)
    }

    fn bound(&self) -> Result<()> {
        if !self
            .db
            .sealed_origin_matches(self.reader, &self.origin, &self.account)
        {
            return Err(Error::Denied);
        }
        Ok(())
    }

    fn send(
        &mut self,
        path: &str,
        body: &[u8],
        max_reply: usize,
        block: Option<(&str, &str)>,
    ) -> Result<Reply> {
        let idle = self.idle.take();
        self.bound()?;
        let action = path
            .strip_prefix("/api/relay/v2/sealed/")
            .ok_or(Error::Denied)?;
        if action.len() > 128
            || action.split('/').any(|part| {
                part.is_empty()
                    || !part
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            })
        {
            return Err(Error::Denied);
        }
        let cap = if action == "items" || action.starts_with("items/") {
            if !matches!(path, PULL | PUSH) || block.is_some() {
                return Err(Error::Denied);
            }
            MAX_BODY
        } else {
            CAP
        };
        if body.len() > cap || max_reply > cap || max_reply == 0 {
            return Err(Error::Limit);
        }
        static SLOTS: Semaphore = Semaphore::const_new(MAX_ACTIVE);
        static RUNTIME: OnceLock<Option<Runtime>> = OnceLock::new();
        let _permit = SLOTS.try_acquire().map_err(|_| Error::Limit)?;
        let runtime = RUNTIME
            .get_or_init(|| {
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .thread_name("vapor-sealed")
                    .enable_all()
                    .build()
                    .ok()
            })
            .as_ref()
            .ok_or(Error::Transport)?;
        let mut authorization = HeaderValue::from_str(&self.bearer).map_err(|_| Error::Denied)?;
        authorization.set_sensitive(true);
        let mut request = Request::post(path)
            .header(HOST, self.endpoint.authority.as_str())
            .header(AUTHORIZATION, authorization)
            .header("X-Vapor-Author", self.author.as_str())
            .header("X-Vapor-Group", self.group.as_str())
            .header("X-Vapor-Head", self.head.as_str())
            .header("Accept-Encoding", "identity");
        if let Some((transfer, hash)) = block {
            request = request
                .header(CONTENT_TYPE, "application/octet-stream")
                .header("X-Vapor-Transfer", transfer)
                .header("X-Vapor-Digest", hash);
        } else {
            request = request.header(CONTENT_TYPE, "application/json");
        }
        let request = request
            .body(Full::new(Bytes::copy_from_slice(body)))
            .map_err(|_| Error::Invalid)?;
        let endpoint = self.endpoint.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let _guard = Driver(runtime.spawn(async move {
            let result = tokio::time::timeout(TIMEOUT, endpoint.send(idle, request, max_reply))
                .await
                .unwrap_or(Err(Error::Transport));
            let _ = tx.send(result);
        }));
        let reply = rx
            .recv_timeout(TIMEOUT + Duration::from_secs(1))
            .map_err(|_| Error::Transport)?;
        self.bound()?;
        let (reply, idle) = reply?;
        self.idle = idle;
        Ok(reply)
    }
}

impl RelayHttp for AuthenticatedHttp<'_> {
    fn check_binding(&self, db: &VaporStore, reader: &Reader<'_>) -> Result<()> {
        self.bound()?;
        if self.author != reader.author()
            || self.group != reader.group_id()
            || self.head != reader.head()
            || !db.sealed_origin_matches(reader, &self.origin, &self.account)
        {
            return Err(Error::Denied);
        }
        Ok(())
    }

    fn post(&mut self, path: &str, body: &[u8], max_reply: usize) -> Result<Reply> {
        self.send(path, body, max_reply, None)
    }
    fn put_block(&mut self, transfer: &str, hash: &str, ciphertext: &[u8]) -> Result<Reply> {
        decode::<32>(transfer)?;
        decode::<32>(hash)?;
        if !(28..=MAX_BYTES).contains(&ciphertext.len()) {
            return Err(Error::Limit);
        }
        self.send(
            &format!("{PREFIX}put"),
            ciphertext,
            4096,
            Some((transfer, hash)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_store::sealed::fixture;

    #[tokio::test]
    async fn refuses_redirects_and_oversized_or_ambiguous_framing() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for (raw, expected) in [
            (
                "302 Found\r\nLocation: https://other.invalid/\r\nContent-Length: 0\r\n\r\n",
                Error::Denied,
            ),
            (
                "200 OK\r\nContent-Type: application/json\r\nContent-Length: 9\r\n\r\n",
                Error::Limit,
            ),
            (
                "200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n9\r\n123456789\r\n0\r\n\r\n",
                Error::Limit,
            ),
            (
                "200 OK\r\nContent-Type: application/json\r\nX-Vapor-Refs: a\r\nX-Vapor-Refs: b\r\nContent-Length: 0\r\n\r\n",
                Error::Invalid,
            ),
        ] {
            let (client, mut server) = tokio::io::duplex(4096);
            let request = Request::post("/api/relay/v2/sealed/fixture")
                .body(Full::new(Bytes::new()))
                .unwrap();
            let reply = async move {
                let n = server.read(&mut [0u8; 4096]).await.unwrap();
                assert_ne!(n, 0);
                server
                    .write_all(format!("HTTP/1.1 {raw}").as_bytes())
                    .await
                    .unwrap();
            };
            let mut connection = handshake(client, &RETAINED).await.unwrap();
            let (actual, ()) = tokio::join!(exchange(&mut connection.sender, request, 8), reply);
            assert_eq!(actual.err(), Some(expected));
        }
    }

    #[tokio::test]
    async fn reuse_is_bounded_and_a_closed_driver_frees_its_slot() {
        static LIMIT: Semaphore = Semaphore::const_new(1);
        let (a, peer) = tokio::io::duplex(1024);
        let (b, _second_peer) = tokio::io::duplex(1024);
        let mut first = handshake(a, &LIMIT).await.unwrap();
        let deadline = first.reuse_until.unwrap();
        assert!(first.available(deadline - TIMEOUT));
        assert!(!first.available(deadline));
        let single_use = handshake(b, &LIMIT).await.unwrap();
        assert!(single_use.reuse_until.is_none());
        drop(peer);
        (&mut first._driver.0).await.unwrap();
        assert!(!first.available(deadline - TIMEOUT));
        assert_eq!(LIMIT.available_permits(), 1);
    }

    #[test]
    fn reuses_a_completed_exchange_but_never_replays_a_partial_one() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut sockets = Vec::new();
            for (id, socket) in listener.incoming().enumerate() {
                let mut input = BufReader::new(socket.unwrap());
                // Each fixture POST has an empty body.
                while input.skip_until(b'\n').unwrap() > 0 {
                    while input.skip_until(b'\n').unwrap() > 2 {}
                    sockets.push(id);
                    let status = if sockets.len() == 5 {
                        "429 Busy"
                    } else {
                        "200 OK"
                    };
                    let close = if sockets.len() == 2 {
                        "Connection: close\r\n"
                    } else {
                        ""
                    };
                    let body = if sockets.len() == 4 { "{" } else { "{}" };
                    write!(
                        input.get_mut(),
                        "HTTP/1.1 {status}\r\n{close}Content-Type: application/json\r\nContent-Length: 2\r\n\r\n{body}"
                    )
                    .unwrap();
                    match sockets.len() {
                        2 | 4 => break,
                        6 => return sockets,
                        _ => {}
                    }
                }
            }
            unreachable!()
        });
        let (chain, keys, _) = fixture::cutover_pair();
        let reader = Reader::new(&chain, &keys).unwrap();
        let db = VaporStore::open_in_memory("fixture").unwrap();
        db.bind_sync_account(&format!("https://127.0.0.1:{port}"), "fixture")
            .unwrap();
        db.pin_sealed_head(&reader, None).unwrap();
        let mut client =
            AuthenticatedHttp::fixture(&db, port, &format!("vpt_{}", "0".repeat(64)), &reader)
                .unwrap();
        let mut post = || client.post("/api/relay/v2/sealed/files/missing", &[], 8);
        assert_eq!(post().unwrap().body, b"{}");
        assert_eq!(post().unwrap().body, b"{}");
        assert_eq!(post().unwrap().body, b"{}");
        assert!(matches!(post(), Err(Error::Transport)));
        assert_eq!(post().unwrap().status, 429);
        assert_eq!(post().unwrap().body, b"{}");
        assert_eq!(server.join().unwrap(), [0, 0, 1, 1, 2, 3]);
    }

    #[test]
    fn a_file_request_must_use_the_pinned_member_and_account() {
        use super::super::FilesHttp;
        use vapor_files::sealed::{Anchor, Epoch};
        let (chain, keys, peer) = fixture::cutover_pair();
        let reader = Reader::new(&chain, &keys).unwrap();
        let other = Reader::new(&chain, &peer).unwrap();
        let db = VaporStore::open_in_memory("fixture").unwrap();
        db.bind_sync_account("https://127.0.0.1:1", "fixture")
            .unwrap();
        db.pin_sealed_head(&reader, None).unwrap();
        let mut client =
            AuthenticatedHttp::fixture(&db, 1, &format!("vpt_{}", "0".repeat(64)), &reader)
                .unwrap();
        let (group, epoch) = reader.group_and_epoch();
        let anchor = Anchor {
            epoch: Epoch { group, epoch },
            root: [1; 32],
            transfer: [2; 32],
        };
        assert!(matches!(
            FilesHttp::new(&mut client, &anchor, &other, &db),
            Err(Error::Denied)
        ));
        for (origin, account) in [
            ("https://127.0.0.1:1", "other"),
            ("https://fixture.invalid", "fixture"),
        ] {
            let foreign = VaporStore::open_in_memory("other").unwrap();
            foreign.bind_sync_account(origin, account).unwrap();
            foreign.pin_sealed_head(&reader, None).unwrap();
            assert!(matches!(
                FilesHttp::new(&mut client, &anchor, &reader, &foreign),
                Err(Error::Denied)
            ));
        }
        assert!(FilesHttp::new(&mut client, &anchor, &reader, &db).is_ok());
    }

    #[test]
    fn native_port_refuses_unbound_hosts_paths_and_credentials() {
        let (chain, keys, _) = fixture::cutover_pair();
        let reader = Reader::new(&chain, &keys).unwrap();
        let fixture = format!("vpt_{}", "0".repeat(64));
        let db = VaporStore::open_in_memory("fixture").unwrap();
        let valid = "https://127.0.0.1:1";
        assert!(AuthenticatedHttp::new(&db, valid, "fixture", &fixture, &reader).is_err());
        db.bind_sync_account(valid, "fixture").unwrap();
        db.pin_sealed_head(&reader, None).unwrap();
        for origin in [
            "http://127.0.0.1",
            "http://fixture.invalid",
            "https://other@fixture.invalid",
            "https://fixture.invalid/path",
            "https://fixture.invalid/?q",
            "https://fixture.invalid:65536",
            "https://fixture.invalid:0",
            "https://fixture.invalid:abc",
            "https://fixture.invalid:",
        ] {
            assert!(Endpoint::parse(origin).is_err());
        }
        assert!(
            AuthenticatedHttp::new(&db, "https://fixture.invalid", "fixture", &fixture, &reader)
                .is_err()
        );
        assert!(AuthenticatedHttp::new(&db, valid, "other", &fixture, &reader).is_err());
        assert!(AuthenticatedHttp::new(&db, valid, "fixture", "wrong", &reader).is_err());
        let mut client = AuthenticatedHttp::fixture(&db, 1, &fixture, &reader).unwrap();
        for path in [
            "/v1/other",
            "/api/relay/v2/sealed/items",
            "/api/relay/v2/sealed/items/other",
            "/api/relay/v2/sealed/items/pull/more",
            "/api/relay/v2/sealed/../other",
            "/api/relay/v2/sealed/host?a",
            "/api/relay/v2/sealed/%2fsecret",
            "https://other.invalid/api/relay/v2/sealed/get",
        ] {
            assert!(matches!(client.post(path, b"{}", 10), Err(Error::Denied)));
        }
        for path in [PULL, PUSH] {
            assert_eq!(
                client.post(path, b"{}", MAX_BODY + 1).err(),
                Some(Error::Limit)
            );
            assert_eq!(
                client.post(path, &vec![0; MAX_BODY + 1], 1).err(),
                Some(Error::Limit)
            );
        }
        let next = vapor_store::sealed::Writer::new(&chain, &keys)
            .unwrap()
            .rotate(
                vapor_store::sealed::fixture::clock(4),
                vapor_device::ServedAt(4),
            )
            .unwrap();
        db.pin_sealed_head(&Reader::new(&next, &keys).unwrap(), Some(&reader.head()))
            .unwrap();
        assert!(matches!(
            client.post("/api/relay/v2/sealed/files/missing", b"{}", 1024),
            Err(Error::Denied)
        ));
    }
}
