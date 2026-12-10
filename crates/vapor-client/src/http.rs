// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::Error;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::timeout;

/// An explicit local daemon address. TCP endpoints must be literal loopback IPs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint(Address);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Address {
    Tcp(SocketAddr),
    Unix(PathBuf),
}

impl FromStr for Endpoint {
    type Err = Error;

    fn from_str(raw: &str) -> Result<Self, Error> {
        if let Some(path) = raw.strip_prefix("unix://") {
            let path = PathBuf::from(path);
            if !raw.bytes().any(|b| b.is_ascii_control()) {
                return Self::unix(&path);
            }
            return Err(Error::Endpoint);
        }
        let addr: SocketAddr = raw
            .strip_prefix("http://")
            .and_then(|s| s.parse().ok())
            .ok_or(Error::Endpoint)?;
        Self::tcp(addr)
    }
}

pub(crate) trait Socket: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Socket for T {}

pub(crate) struct Connection {
    stream: BufReader<Box<dyn Socket>>,
    host: String,
}

const MAX_HEADERS: usize = 16 * 1024;
// Pages request at most 32 events, each with up to 16 KiB of data.
const MAX_BODY: usize = 2 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(35);

pub(crate) type Opening<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Connection, Error>> + Send + 'a>>;

pub(crate) trait Transport: Send + Sync {
    fn open(&self) -> Opening<'_>;
}

impl Transport for Endpoint {
    fn open(&self) -> Opening<'_> {
        Box::pin(self.connect_socket())
    }
}

impl Endpoint {
    pub(crate) fn unix(path: &std::path::Path) -> Result<Self, Error> {
        if path.is_absolute() {
            Ok(Self(Address::Unix(path.to_owned())))
        } else {
            Err(Error::Endpoint)
        }
    }

    pub(crate) fn tcp(addr: SocketAddr) -> Result<Self, Error> {
        if addr.ip().is_loopback() && addr.port() != 0 {
            Ok(Self(Address::Tcp(addr)))
        } else {
            Err(Error::Endpoint)
        }
    }

    async fn connect_socket(&self) -> Result<Connection, Error> {
        let (stream, host): (Box<dyn Socket>, String) = match &self.0 {
            Address::Tcp(addr) => (
                Box::new(timeout(Duration::from_secs(5), TcpStream::connect(addr)).await??),
                addr.to_string(),
            ),
            Address::Unix(path) => (
                Box::new(
                    timeout(
                        Duration::from_secs(5),
                        tokio::net::UnixStream::connect(path),
                    )
                    .await??,
                ),
                "localhost".into(),
            ),
        };
        Ok(Connection::new(stream, host))
    }
}

impl Connection {
    pub(crate) fn new(stream: Box<dyn Socket>, host: String) -> Self {
        Self {
            stream: BufReader::new(stream),
            host,
        }
    }
    pub(crate) async fn get<T: serde::de::DeserializeOwned>(
        &mut self,
        path: &str,
    ) -> Result<T, Error> {
        let bytes = timeout(TIMEOUT, self.request(path)).await??;
        serde_json::from_slice(&bytes).map_err(|_| Error::Protocol("invalid JSON response"))
    }

    async fn line(&mut self, remaining: &mut usize) -> Result<String, Error> {
        let mut bytes = Vec::new();
        let n = (&mut self.stream)
            .take(*remaining as u64)
            .read_until(b'\n', &mut bytes)
            .await?;
        if n == 0 && *remaining > 0 {
            return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
        }
        *remaining -= n;
        let text = bytes
            .strip_suffix(b"\r\n")
            .and_then(|b| std::str::from_utf8(b).ok());
        text.map(str::to_owned)
            .ok_or(Error::Protocol("invalid or oversized HTTP headers"))
    }

    async fn request(&mut self, path: &str) -> Result<Vec<u8>, Error> {
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {}\r\nAccept: application/json\r\n\r\n",
            self.host
        );
        self.stream.get_mut().write_all(request.as_bytes()).await?;
        self.stream.get_mut().flush().await?;
        let mut remaining = MAX_HEADERS;
        let status_line = self.line(&mut remaining).await?;
        let mut status = status_line.split_ascii_whitespace();
        if !matches!(status.next(), Some("HTTP/1.0" | "HTTP/1.1")) {
            return Err(Error::Protocol("invalid HTTP version"));
        }
        let code: u16 = status
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or(Error::Protocol("invalid HTTP status"))?;
        if code != 200 {
            return Err(Error::Status(code));
        }
        let mut length = None;
        let mut chunked = false;
        loop {
            let line = self.line(&mut remaining).await?;
            if line.is_empty() {
                break;
            }
            let (name, value) = line
                .split_once(':')
                .ok_or(Error::Protocol("invalid HTTP header"))?;
            if name.eq_ignore_ascii_case("content-length") {
                let n: usize = value
                    .trim()
                    .parse()
                    .map_err(|_| Error::Protocol("invalid content length"))?;
                if n > MAX_BODY || length.replace(n).is_some() {
                    return Err(Error::Protocol("oversized or duplicate content length"));
                }
            } else if name.eq_ignore_ascii_case("transfer-encoding") {
                if chunked || !value.trim().eq_ignore_ascii_case("chunked") {
                    return Err(Error::Protocol("unsupported transfer encoding"));
                }
                chunked = true;
            }
        }
        match (length, chunked) {
            (Some(n), false) => {
                let mut body = vec![0; n];
                self.stream.read_exact(&mut body).await?;
                Ok(body)
            }
            (None, true) => self.chunks().await,
            _ => Err(Error::Protocol("missing or ambiguous response framing")),
        }
    }

    async fn chunks(&mut self) -> Result<Vec<u8>, Error> {
        let mut body = Vec::new();
        let mut remaining = MAX_HEADERS;
        loop {
            let line = self.line(&mut remaining).await?;
            let size = line.split(';').next().unwrap_or("");
            let n = usize::from_str_radix(size, 16)
                .map_err(|_| Error::Protocol("invalid chunk length"))?;
            if n == 0 {
                while !self.line(&mut remaining).await?.is_empty() {}
                return Ok(body);
            }
            if n > MAX_BODY - body.len() {
                return Err(Error::Protocol("oversized chunked body"));
            }
            let start = body.len();
            body.resize(start + n, 0);
            self.stream.read_exact(&mut body[start..]).await?;
            if !self.line(&mut remaining).await?.is_empty() {
                return Err(Error::Protocol("missing chunk terminator"));
            }
        }
    }
}
