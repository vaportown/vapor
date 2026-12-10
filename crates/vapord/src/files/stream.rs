// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use axum::body::{Body, BodyDataStream, Bytes};
use futures_util::StreamExt;
use std::io::{self, Read, Seek, SeekFrom};
use std::time::Duration;

/// Read HTTP frames from the blocking file worker. It requests another frame
/// only when the file writer has consumed the previous one.
pub(super) struct Upload {
    stream: BodyDataStream,
    frame: Bytes,
    received: u64,
    declared: Option<u64>,
    cap: u64,
}
impl Upload {
    pub(super) fn new(body: Body, declared: Option<u64>, cap: u64) -> Self {
        Self {
            stream: body.into_data_stream(),
            frame: Bytes::new(),
            received: 0,
            declared,
            cap,
        }
    }
}
impl Read for Upload {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.frame.is_empty() {
            let next = tokio::runtime::Handle::current()
                .block_on(async {
                    tokio::time::timeout(Duration::from_secs(30), async {
                        while let Some(frame) = self.stream.next().await {
                            let frame = frame.map_err(io::Error::other)?;
                            if !frame.is_empty() {
                                return Ok(Some(frame));
                            }
                        }
                        Ok::<_, io::Error>(None)
                    })
                    .await
                })
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "file upload stalled"))??;
            let Some(frame) = next else {
                if self.declared.is_some_and(|n| n != self.received) {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "incomplete file stream",
                    ));
                }
                return Ok(0);
            };
            self.received = self.received.saturating_add(frame.len() as u64);
            if self.received > self.cap {
                return Err(io::Error::new(
                    io::ErrorKind::FileTooLarge,
                    super::size::TooLarge {
                        size: self.received,
                        cap: self.cap,
                        lower_bound: self.declared.is_none(),
                    },
                ));
            }
            if self.declared.is_some_and(|n| n < self.received) {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "body exceeds declared size",
                ));
            }
            self.frame = frame;
        }
        let n = buf.len().min(self.frame.len());
        buf[..n].copy_from_slice(&self.frame.split_to(n));
        Ok(n)
    }
}

pub(super) fn slice(range: Option<&str>, len: u64) -> Option<(u64, u64)> {
    let Some(range) = range else {
        return Some((0, len));
    };
    if len == 0 {
        return None;
    }
    let (start, end) = range.strip_prefix("bytes=")?.split_once('-')?;
    let uint = |s: &str| {
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<u64>().ok())
            .flatten()
    };
    if start.is_empty() {
        let size = uint(end)?.min(len);
        return (size > 0).then_some((len - size, size));
    }
    let start = uint(start)?;
    let end = if end.is_empty() {
        len - 1
    } else {
        uint(end)?.min(len - 1)
    };
    (start <= end).then(|| (start, end - start + 1))
}

pub(super) fn body(mut file: std::fs::File, start: u64, len: u64) -> io::Result<Body> {
    file.seek(SeekFrom::Start(start))?;
    let stream =
        futures_util::stream::try_unfold((file, len), |(mut file, remaining)| async move {
            if remaining == 0 {
                return Ok::<_, io::Error>(None);
            }
            let (file, chunk) = crate::blocking::run(move || {
                let mut chunk = vec![0; remaining.min(64 * 1024) as usize];
                file.read_exact(&mut chunk)?;
                Ok::<_, io::Error>((file, chunk))
            })
            .await
            .map_err(io::Error::other)??;
            let left = remaining - chunk.len() as u64;
            Ok(Some((Bytes::from(chunk), (file, left))))
        });
    Ok(Body::from_stream(stream))
}
