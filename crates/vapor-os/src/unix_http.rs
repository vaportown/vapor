// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Synchronous HTTP/1.1 JSON `POST` over a local Unix domain socket.
//!
//! Keeps `#[cfg(unix)]` socket plumbing inside `vapor-os` so callers such as
//! `vapor-providers` can talk to `~/.local/state/vapor/ml.sock` without adding platform
//! conditionals or async runtime dependencies.

use std::io;
use std::path::Path;
use std::time::Duration;

/// Sends `POST <path>` with `Content-Type: application/json` and `body` to the local Unix
/// domain socket at `socket`, returning `(http_status, response_body)` capped at
/// `max_bytes`.
#[cfg(unix)]
pub fn post_json(
    socket: &Path,
    path: &str,
    body: &[u8],
    timeout: Duration,
    max_bytes: usize,
) -> io::Result<(u16, Vec<u8>)> {
    use std::io::{Read as _, Write as _};
    use std::os::unix::net::UnixStream;

    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;

    let header = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()?;

    let limit = max_bytes.saturating_add(16 * 1024);
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let take = n.min(limit.saturating_sub(raw.len()));
                raw.extend_from_slice(&buf[..take]);
                if raw.len() >= limit {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    parse_http_response(&raw, max_bytes)
}

#[cfg(not(unix))]
pub fn post_json(
    _socket: &Path,
    _path: &str,
    _body: &[u8],
    _timeout: Duration,
    _max_bytes: usize,
) -> io::Result<(u16, Vec<u8>)> {
    Err(crate::unsupported("local Unix socket HTTP"))
}

fn parse_http_response(raw: &[u8], max_bytes: usize) -> io::Result<(u16, Vec<u8>)> {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed HTTP response"))?;
    let head = std::str::from_utf8(&raw[..sep])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 HTTP header"))?;
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing HTTP status"))?;

    let mut chunked = false;
    let mut content_length: Option<usize> = None;
    for line in head.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            } else if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse::<usize>().ok();
            }
        }
    }
    let body_raw = &raw[sep + 4..];
    let body = if chunked {
        decode_chunked(body_raw, max_bytes)?
    } else {
        let len = content_length
            .map_or(body_raw.len(), |n| n.min(body_raw.len()))
            .min(max_bytes);
        body_raw[..len].to_vec()
    };
    Ok((status, body))
}

fn decode_chunked(mut input: &[u8], max_bytes: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(crlf) = input.windows(2).position(|w| w == b"\r\n") {
        let size_str = std::str::from_utf8(&input[..crlf])
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk header"))?
            .split(';')
            .next()
            .unwrap_or_default()
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk size"))?;
        input = &input[crlf + 2..];
        if size == 0 {
            break;
        }
        if input.len() < size {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated HTTP chunk",
            ));
        }
        let take = size.min(max_bytes.saturating_sub(out.len()));
        out.extend_from_slice(&input[..take]);
        input = &input[size..];
        if let Some(rest) = input.strip_prefix(b"\r\n") {
            input = rest;
        }
        if out.len() >= max_bytes {
            break;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fixed_and_chunked_http_responses() {
        let (status, body) = parse_http_response(
            b"HTTP/1.1 200 OK\r\nContent-Length: 13\r\n\r\n{\"ok\":true}!!",
            1024,
        )
        .unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, b"{\"ok\":true}!!");

        let (status, body) = parse_http_response(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{\"a\":\r\n2\r\n1}\r\n0\r\n\r\n",
            1024,
        )
        .unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, b"{\"a\":1}");
    }

    #[cfg(unix)]
    #[test]
    fn post_json_round_trips_over_unix_socket() {
        use std::io::{Read as _, Write as _};
        use std::os::unix::net::UnixListener;

        let dir = std::env::temp_dir().join(format!("vapor-os-uhttp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("ml.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            if let Ok((mut conn, _)) = listener.accept() {
                let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 1024];
                let n = conn.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                assert!(req.starts_with("POST /v1/ml/decide HTTP/1.1\r\n"));
                let resp = b"{\"selected\":\"approve\"}";
                let wire = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp.len()
                );
                let _ = conn.write_all(wire.as_bytes());
                let _ = conn.write_all(resp);
            }
        });
        let (status, body) = post_json(
            &sock,
            "/v1/ml/decide",
            br#"{"task_kind":"approval"}"#,
            Duration::from_secs(2),
            4096,
        )
        .unwrap();
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(status, 200);
        assert_eq!(body, br#"{"selected":"approve"}"#);
    }
}
