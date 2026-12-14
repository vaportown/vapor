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

const MAX_HEADER_BYTES: usize = 16 * 1024;

fn validate_path(path: &str) -> io::Result<()> {
    if !path.starts_with('/')
        || path
            .bytes()
            .any(|b| b <= b' ' || b == 0x7f || b == b'\r' || b == b'\n')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid HTTP request path",
        ));
    }
    Ok(())
}

/// Sends `POST <path>` with `Content-Type: application/json` and `body` to the local Unix
/// domain socket at `socket`, returning `(http_status, response_body)` capped at
/// `max_bytes`.
pub fn post_json(
    socket: &Path,
    path: &str,
    body: &[u8],
    timeout: Duration,
    max_bytes: usize,
) -> io::Result<(u16, Vec<u8>)> {
    post_json_while(socket, path, body, timeout, max_bytes, || true)
}

/// Like [`post_json`], with a check that the caller needs the reply.
pub fn post_json_while(
    socket: &Path,
    path: &str,
    body: &[u8],
    timeout: Duration,
    max_bytes: usize,
    current: impl Fn() -> bool,
) -> io::Result<(u16, Vec<u8>)> {
    post_json_with_body_if(socket, path, body, timeout, max_bytes, current, |_| true)
}

/// Like [`post_json_while`], but read a response body only for selected statuses.
/// For other statuses, return the status and an empty buffer as soon as the
/// complete header passes the usual checks.
#[cfg(unix)]
pub fn post_json_with_body_if(
    socket: &Path,
    path: &str,
    body: &[u8],
    timeout: Duration,
    max_bytes: usize,
    current: impl Fn() -> bool,
    read_body: impl Fn(u16) -> bool,
) -> io::Result<(u16, Vec<u8>)> {
    use socket2::{Domain, SockAddr, Socket, Type};
    use std::io::{Read as _, Write as _};
    use std::time::Instant;

    validate_path(path)?;
    let deadline = Instant::now() + timeout;
    let remaining_or_timeout = || -> io::Result<Duration> {
        if !current() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "HTTP request timed out",
            ))
        } else {
            Ok(rem.min(Duration::from_millis(50)))
        }
    };

    // Keep one absolute deadline across short waits. A stalled service
    // cannot hold an abandoned request until its full timeout.
    let retry = |e: &io::Error| {
        matches!(
            e.kind(),
            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        )
    };
    remaining_or_timeout()?;
    // A full accept queue can block connect before the first I/O timeout.
    // The next local endpoint or harness can answer a busy service.
    let mut stream = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    stream.set_nonblocking(true)?;
    stream.connect(&SockAddr::unix(socket)?)?;
    stream.set_nonblocking(false)?;
    let header = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    for mut bytes in [header.as_bytes(), body] {
        while !bytes.is_empty() {
            stream.set_write_timeout(Some(remaining_or_timeout()?))?;
            match stream.write(bytes) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => bytes = &bytes[n..],
                Err(e) if retry(&e) => continue,
                Err(e) => return Err(e),
            }
        }
    }

    read_response(max_bytes, read_body, |buf| {
        loop {
            stream.set_read_timeout(Some(remaining_or_timeout()?))?;
            match stream.read(buf) {
                Err(e) if retry(&e) => continue,
                result => return result,
            }
        }
    })
}

#[cfg(any(unix, test))]
fn read_response(
    max_bytes: usize,
    read_body: impl Fn(u16) -> bool,
    mut receive: impl FnMut(&mut [u8]) -> io::Result<usize>,
) -> io::Result<(u16, Vec<u8>)> {
    let mut raw = Vec::new();
    let mut parsed_head: Option<ParsedHead> = None;
    let mut buf = [0u8; 4096];
    let max_wire = max_bytes
        .saturating_add(MAX_HEADER_BYTES)
        .saturating_add(4096);

    loop {
        if let Some(head) = parsed_head {
            let body_raw = &raw[head.body_offset..];
            if head.chunked {
                if let Some(decoded) = try_decode_chunked(body_raw, max_bytes)? {
                    return Ok((head.status, decoded));
                }
            } else if let Some(cl) = head.content_length {
                if body_raw.len() >= cl {
                    return Ok((head.status, body_raw[..cl].to_vec()));
                }
            } else if body_raw.len() > max_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "HTTP response exceeds size limit",
                ));
            }
        } else if let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = parse_http_head(&raw[..sep], sep + 4, max_bytes)?;
            if !read_body(head.status) {
                return Ok((head.status, Vec::new()));
            }
            parsed_head = Some(head);
            continue;
        } else if raw.len() > MAX_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP response header exceeds size limit",
            ));
        }

        if raw.len() > max_wire {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP response exceeds size limit",
            ));
        }

        let n = receive(&mut buf)?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
    }

    parse_http_response(&raw, max_bytes)
}

#[cfg(not(unix))]
pub fn post_json_with_body_if(
    _socket: &Path,
    path: &str,
    _body: &[u8],
    _timeout: Duration,
    _max_bytes: usize,
    _current: impl Fn() -> bool,
    _read_body: impl Fn(u16) -> bool,
) -> io::Result<(u16, Vec<u8>)> {
    validate_path(path)?;
    Err(crate::unsupported("local Unix socket HTTP"))
}

#[derive(Clone, Copy)]
struct ParsedHead {
    status: u16,
    chunked: bool,
    content_length: Option<usize>,
    body_offset: usize,
}

fn parse_http_head(
    head_bytes: &[u8],
    body_offset: usize,
    max_bytes: usize,
) -> io::Result<ParsedHead> {
    let head = std::str::from_utf8(head_bytes)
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
                let parsed = value.trim().parse::<usize>().map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "malformed Content-Length")
                })?;
                if let Some(prev) = content_length
                    && prev != parsed
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "conflicting Content-Length headers",
                    ));
                }
                content_length = Some(parsed);
            }
        }
    }
    if !chunked && content_length.is_some_and(|cl| cl > max_bytes) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "HTTP response exceeds size limit",
        ));
    }
    Ok(ParsedHead {
        status,
        chunked,
        content_length,
        body_offset,
    })
}

fn parse_http_response(raw: &[u8], max_bytes: usize) -> io::Result<(u16, Vec<u8>)> {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed HTTP response"))?;
    let head = parse_http_head(&raw[..sep], sep + 4, max_bytes)?;
    let body_raw = &raw[head.body_offset..];
    let body = if head.chunked {
        try_decode_chunked(body_raw, max_bytes)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete chunked HTTP response",
            )
        })?
    } else if let Some(cl) = head.content_length {
        if body_raw.len() < cl {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated HTTP response body",
            ));
        }
        body_raw[..cl].to_vec()
    } else {
        if body_raw.len() > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP response exceeds size limit",
            ));
        }
        body_raw.to_vec()
    };
    Ok((head.status, body))
}

/// Decodes a chunked HTTP/1.1 body incrementally.
///
/// - `Ok(Some(bytes))`: complete chunked body (terminated by `0\r\n` + trailer end).
/// - `Ok(None)`: well-formed prefix, waiting for more bytes.
/// - `Err(_)`: malformed chunk framing or decoded body exceeded `max_bytes`.
fn try_decode_chunked(mut input: &[u8], max_bytes: usize) -> io::Result<Option<Vec<u8>>> {
    let mut out = Vec::new();
    loop {
        let Some(crlf) = input.windows(2).position(|w| w == b"\r\n") else {
            return Ok(None);
        };
        let size_str = std::str::from_utf8(&input[..crlf])
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk header"))?
            .split(';')
            .next()
            .unwrap_or_default()
            .trim();
        if size_str.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "empty chunk size",
            ));
        }
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk size"))?;
        input = &input[crlf + 2..];
        if size == 0 {
            // Final CRLF (or trailers ending in `\r\n\r\n`).
            if input.starts_with(b"\r\n") || input.windows(4).any(|w| w == b"\r\n\r\n") {
                return Ok(Some(out));
            }
            return Ok(None);
        }
        if out.len().saturating_add(size) > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "chunked HTTP response exceeds size limit",
            ));
        }
        if input.len() < size + 2 {
            return Ok(None);
        }
        if &input[size..size + 2] != b"\r\n" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "missing CRLF after HTTP chunk",
            ));
        }
        out.extend_from_slice(&input[..size]);
        input = &input[size + 2..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_request_paths() {
        assert!(validate_path("/v1/ml/decide").is_ok());
        for bad in [
            "",
            "v1/ml/decide",
            "/v1/ml\r\nInjected: 1",
            "/v1/ml\nInjected: 1",
            "/v1/ml decide",
        ] {
            assert_eq!(
                validate_path(bad).unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
                "{bad:?}"
            );
        }
    }

    #[test]
    fn parses_fixed_and_chunked_http_responses_and_rejects_truncation_or_overflow() {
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

        // Malformed Content-Length rejected.
        assert_eq!(
            parse_http_response(b"HTTP/1.1 200 OK\r\nContent-Length: nope\r\n\r\nhi", 1024)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );

        // Content-Length exceeding max_bytes rejected.
        assert_eq!(
            parse_http_response(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nhi", 16)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );

        // Truncated fixed-length body rejected.
        assert_eq!(
            parse_http_response(b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\nshort", 1024)
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );

        // Incomplete chunked stream (missing terminating 0\r\n\r\n) rejected.
        assert_eq!(
            parse_http_response(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{\"a\":\r\n",
                1024,
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::UnexpectedEof
        );

        // Oversized chunked stream rejected.
        assert_eq!(
            parse_http_response(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n12345\r\n5\r\n67890\r\n0\r\n\r\n",
                8,
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::InvalidData
        );
    }

    // spec[verify approval-request.reread]
    #[cfg(unix)]
    #[test]
    fn retired_review_closes_the_pending_request_on_a_silent_socket() {
        use std::io::Read as _;
        use std::os::unix::net::UnixListener;
        let path = std::env::temp_dir().join(format!("vapor-cancel-{}.sock", std::process::id()));
        let listener = UnixListener::bind(&path).unwrap();
        let connection = std::cell::RefCell::new(None);
        listener.set_nonblocking(true).unwrap();
        let cancelled = post_json_while(
            &path,
            "/fixture",
            b"{}",
            Duration::from_secs(1),
            4096,
            || false,
        );
        assert_eq!(cancelled.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );

        let sent = std::cell::Cell::new(false);
        let current = || {
            let mut client = connection.borrow_mut();
            if client.is_none() {
                let Ok((stream, _)) = listener.accept() else {
                    return true;
                };
                stream.set_nonblocking(true).unwrap();
                *client = Some(stream);
            }
            let mut buf = [0; 512];
            if let Some(stream) = client.as_mut()
                && let Ok(n) = stream.read(&mut buf)
                && buf[..n].last() == Some(&b'}')
            {
                sent.set(true);
            }
            !sent.get()
        };
        let result = post_json_while(
            &path,
            "/fixture",
            b"{}",
            Duration::from_secs(1),
            4096,
            current,
        );
        std::fs::remove_file(path).unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(sent.get());
        assert_eq!(connection.into_inner().unwrap().read(&mut [0]).unwrap(), 0);
    }

    // spec[verify approval-request.judge.unavailable]
    #[test]
    fn a_local_review_does_not_wait_for_an_unusable_body() {
        for (status, headers) in [
            (503, "Content-Length: 20\r\n"),
            (404, "Connection: keep-alive\r\n"),
            (429, "Transfer-Encoding: chunked\r\n"),
            (204, ""),
        ] {
            let head = format!("HTTP/1.1 {status} Status\r\n{headers}\r\n");
            // Deliver one byte per read. Fail if the client asks for a body.
            let mut bytes = head.bytes();
            let result = read_response(
                4096,
                |s| s == 200,
                |buf| {
                    buf[0] = bytes.next().expect("read past the header");
                    Ok(1)
                },
            );
            assert_eq!(result.unwrap(), (status, Vec::new()));
            assert_eq!(bytes.next(), None);
        }
    }

    #[test]
    fn selected_bodies_must_finish_and_unfiltered_calls_keep_error_bodies() {
        use std::io::Read as _;
        let read =
            |mut input: &[u8], all| read_response(4096, |s| all || s == 200, |buf| input.read(buf));
        let error = b"HTTP/1.1 503 Busy\r\nContent-Length: 4\r\n\r\nbusy";
        assert_eq!(read(error, true).unwrap(), (503, b"busy".to_vec()));
        assert_eq!(read(error, false).unwrap(), (503, Vec::new()));
        let ok = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ntrue";
        assert_eq!(read(ok, false).unwrap(), (200, b"true".to_vec()));
        assert_eq!(
            read(&ok[..ok.len() - 1], false).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert!(read(b"HTTP/1.1 503 Busy\r\nContent-Length: bad\r\n\r\n", false).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn post_json_returns_immediately_on_keep_alive_unix_socket() {
        use std::io::{Read as _, Write as _};
        use std::os::unix::net::UnixListener;
        use std::sync::mpsc;
        use std::time::Instant;

        let dir = std::env::temp_dir().join(format!(
            "vapor-os-uhttp-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("ml.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            if let Ok((mut conn, _)) = listener.accept() {
                let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 1024];
                let n = conn.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                assert!(req.starts_with("POST /v1/ml/decide HTTP/1.1\r\n"));
                let resp = b"{\"selected\":\"approve\"}";
                // Keep-alive: do NOT close the socket until the client finishes.
                let wire = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                    resp.len()
                );
                let _ = conn.write_all(wire.as_bytes());
                let _ = conn.write_all(resp);
                let _ = conn.flush();
                let _ = done_rx.recv_timeout(Duration::from_secs(3));
            }
        });
        let started = Instant::now();
        let result = post_json(
            &sock,
            "/v1/ml/decide",
            br#"{"task_kind":"approval"}"#,
            Duration::from_secs(3),
            4096,
        );
        let elapsed = started.elapsed();
        let _ = done_tx.send(());
        let (status, body) = result.unwrap();
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(status, 200);
        assert_eq!(body, br#"{"selected":"approve"}"#);
        assert!(
            elapsed < Duration::from_secs(1),
            "keep-alive response should not wait for timeout: {elapsed:?}"
        );
    }
}
