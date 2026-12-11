// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::io::{self, Read, Seek};
use std::path::Path;
use std::time::Duration;

use futures_util::stream;
use http_body_util::{BodyExt, Empty, Limited, StreamBody, combinators::UnsyncBoxBody};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::client::conn::http1;
use hyper::{Method, Request};
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;
use vapor_os::secrets::Zeroizing;

use crate::client::{self, DaemonEndpoint};

const NO_PROGRESS: Duration = Duration::from_secs(60);
const JSON_CAP: usize = 8 << 20;
type Body = UnsyncBoxBody<Bytes, io::Error>;

pub(super) struct Client {
    endpoint: DaemonEndpoint,
    token: Zeroizing<String>,
}

pub(super) struct Upload {
    file: std::fs::File,
    bytes: u64,
}

impl Upload {
    pub(super) async fn prepare(path: &Path) -> Result<Self, String> {
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || -> io::Result<Self> {
            let source = vapor_files::open_for_import(&path, vapor_files::DEFAULT_MAX_BYTES)?;
            let bytes = source.byte_len();
            // A changed source must fail before any server can commit the import.
            let mut file = tempfile::tempfile()?;
            source.write_to(&mut file)?;
            file.rewind()?;
            Ok(Self { file, bytes })
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
    }

    fn body(self) -> Body {
        let chunks = stream::try_unfold(self.file, |mut file| async move {
            tokio::task::spawn_blocking(move || {
                let mut buf = vec![0; 64 * 1024];
                let n = file.read(&mut buf)?;
                buf.truncate(n);
                Ok::<_, io::Error>((n > 0).then(|| (Frame::data(Bytes::from(buf)), file)))
            })
            .await
            .map_err(io::Error::other)?
        });
        StreamBody::new(chunks).boxed_unsync()
    }
}

impl Client {
    pub(super) fn from_env() -> Result<Self, String> {
        let url = std::env::var(client::DAEMON_URL_ENV)
            .unwrap_or_else(|_| client::DEFAULT_DAEMON_URL.into());
        let endpoint = DaemonEndpoint::parse(&url)?;
        if !endpoint.is_local() || matches!(endpoint, DaemonEndpoint::Tcp { tls: true, .. }) {
            return Err(
                "Run file commands on their host over its Unix socket or local HTTP endpoint."
                    .into(),
            );
        }
        Ok(Self {
            endpoint,
            token: Zeroizing::new(client::local_actor_token(None)?),
        })
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        upload: Option<Upload>,
    ) -> Result<Incoming, String> {
        let io = TokioIo::new(client::local_stream(&self.endpoint).await?);
        let (mut send, connection) = http1::handshake(io).await.map_err(|e| e.to_string())?;
        tokio::spawn(connection);
        let mut auth =
            hyper::header::HeaderValue::from_str(&format!("Bearer {}", self.token.as_str()))
                .map_err(|_| "Invalid local credential.")?;
        auth.set_sensitive(true);
        let expected = if upload.is_some() {
            hyper::StatusCode::CREATED
        } else {
            hyper::StatusCode::OK
        };
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("Host", self.endpoint.host_header())
            .header("Authorization", auth);
        let body = match upload {
            Some(upload) => {
                request = request
                    .header("Content-Type", "application/octet-stream")
                    .header("Content-Length", upload.bytes);
                upload.body()
            }
            None => {
                request = request.header("Content-Type", "application/json");
                Empty::<Bytes>::new()
                    .map_err(|never| match never {})
                    .boxed_unsync()
            }
        };
        let req = request.body(body).map_err(|e| e.to_string())?;
        // Large imports can take several minutes while the daemon screens and hashes the file.
        let response = tokio::time::timeout(Duration::from_secs(600), send.send_request(req))
            .await
            .map_err(|_| "The file request timed out.")?
            .map_err(|e| e.to_string())?;
        let status = response.status();
        if status == expected {
            return Ok(response.into_body());
        }
        if status.is_success() {
            return Err(format!("Expected HTTP {expected}, received {status}."));
        }
        let bytes = bounded(response.into_body(), 16 * 1024).await?;
        let err = serde_json::from_slice::<serde_json::Value>(&bytes).ok();
        let message = err
            .as_ref()
            .and_then(|v| v.get("error"))
            .and_then(|v| v.as_str())
            .filter(|v| !v.chars().any(char::is_control))
            .unwrap_or("Local file request failed");
        Err(format!("{message} (HTTP {status})"))
    }

    pub(super) async fn json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        upload: Option<Upload>,
    ) -> Result<T, String> {
        let body = self.request(method, path, upload).await?;
        serde_json::from_slice(&bounded(body, JSON_CAP).await?)
            .map_err(|e| format!("Invalid file response: {e}"))
    }

    pub(super) async fn copy(
        &self,
        id: &vapor_files::FileId,
        out: &mut impl std::io::Write,
    ) -> Result<(u64, String), String> {
        use sha2::{Digest, Sha256};
        let mut body = self
            .request(Method::GET, &format!("/v2/files/{id}"), None)
            .await?;
        let mut n = 0u64;
        let mut digest = Sha256::new();
        while let Some(frame) = tokio::time::timeout(NO_PROGRESS, body.frame())
            .await
            .map_err(|_| "The file download stopped responding.")?
        {
            if let Ok(chunk) = frame.map_err(|e| e.to_string())?.into_data() {
                n += chunk.len() as u64;
                if n > vapor_files::DEFAULT_MAX_BYTES {
                    return Err("File response exceeds the size limit.".into());
                }
                digest.update(&chunk);
                out.write_all(&chunk).map_err(|e| e.to_string())?;
            }
        }
        out.flush().map_err(|e| e.to_string())?;
        Ok((n, format!("{:x}", digest.finalize())))
    }
}

async fn bounded(body: Incoming, limit: usize) -> Result<Bytes, String> {
    let bytes = tokio::time::timeout(NO_PROGRESS, Limited::new(body, limit).collect())
        .await
        .map_err(|_| "The file request stopped responding.")?
        .map_err(|e| e.to_string())?;
    Ok(bytes.to_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn a_partial_response_cannot_succeed_as_a_whole_file_download() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
                .await
                .expect("transport test server accept timed out")
                .unwrap();
            let mut input = [0; 1024];
            assert!(stream.read(&mut input).await.unwrap() > 0);
            stream.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 1\r\nContent-Range: bytes 0-0/3\r\nConnection: close\r\n\r\na").await.unwrap();
        });
        let client = Client {
            endpoint: DaemonEndpoint::parse(&format!("http://{addr}")).unwrap(),
            token: Zeroizing::new("fixture".to_owned()),
        };
        let id = vapor_files::FileId::from_digest(&[0; 32], &[1; 32]);
        let mut out = Vec::new();
        assert!(
            client
                .copy(&id, &mut out)
                .await
                .unwrap_err()
                .contains("206")
        );
        assert!(out.is_empty());
        tokio::time::timeout(Duration::from_secs(10), server)
            .await
            .expect("transport test server timed out")
            .unwrap();
    }
}
