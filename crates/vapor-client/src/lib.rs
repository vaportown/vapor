// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Unpublished local, tokenless event-log reader for Linux and macOS daemons.

#![forbid(unsafe_code)]

mod http;

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

pub use http::Endpoint;
pub use vapor_vocab::Event;

const LIMIT: usize = 32;

/// Persist this value only after consuming the corresponding delivery.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub host: String,
    pub log: String,
    pub seq: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Log {
    pub id: String,
    pub head: u64,
    pub lost: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
struct Feature {
    name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
struct Protocol {
    min: u32,
    max: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Metadata {
    pub host: String,
    pub version: Option<String>,
    pub log: Log,
    features: Vec<Feature>,
    #[serde(rename = "daemonProtocol")]
    protocol: Option<Protocol>,
}

impl Metadata {
    fn check(&self) -> Result<(), Error> {
        if self.host.is_empty() || self.log.id.is_empty() {
            return Err(Error::Protocol("missing event-log identity"));
        }
        if !self.features.iter().any(|feature| feature.name == "events") {
            return Err(Error::Protocol("daemon does not serve events"));
        }
        if let Some(range) = &self.protocol
            && !(range.min..=range.max).contains(&1)
        {
            return Err(Error::Incompatible {
                min: range.min,
                max: range.max,
            });
        }
        Ok(())
    }
}

#[derive(Debug)]
pub enum Error {
    Endpoint,
    Io(std::io::Error),
    Timeout,
    Status(u16),
    Protocol(&'static str),
    Incompatible { min: u32, max: u32 },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Endpoint => write!(
                f,
                "expected an absolute Unix socket or numeric HTTP loopback endpoint"
            ),
            Self::Io(e) => e.fmt(f),
            Self::Timeout => write!(f, "local daemon read timed out"),
            Self::Status(code) => write!(f, "local daemon returned HTTP {code}"),
            Self::Protocol(message) => f.write_str(message),
            Self::Incompatible { min, max } => {
                write!(f, "daemon speaks protocol {min}–{max}; client speaks 1")
            }
        }
    }
}
impl std::error::Error for Error {}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<tokio::time::error::Elapsed> for Error {
    fn from(_: tokio::time::error::Elapsed) -> Self {
        Self::Timeout
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
pub struct Gap {
    pub from: u64,
    pub to: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Delivery {
    Event(Box<Event>),
    Gap(Gap),
    /// A new subscription is required. The previous cursor still identifies its old log.
    LogReset {
        host: String,
        log: String,
    },
    /// A bounded page wait finished without new records.
    Idle,
}

#[derive(Deserialize)]
struct Page {
    host: String,
    log: String,
    events: Vec<Event>,
    next: u64,
    head: u64,
    gap: Option<Gap>,
}

/// A handshake on one local connection, with the same connection used for pages.
pub struct Client {
    transport: Arc<dyn http::Transport>,
    connection: http::Connection,
    meta: Metadata,
}

impl Client {
    pub async fn connect(endpoint: Endpoint) -> Result<Self, Error> {
        Self::handshake(Arc::new(endpoint)).await
    }
    /// Prefer the supplied Unix socket. Only a missing or unserved socket falls
    /// back to the supplied loopback address; a daemon's handshake error is final.
    pub async fn connect_local(
        socket: &std::path::Path,
        loopback: std::net::SocketAddr,
    ) -> Result<Self, Error> {
        use http::Transport;
        let socket = Arc::new(Endpoint::unix(socket)?);
        let loopback = Endpoint::tcp(loopback)?;
        match socket.open().await {
            Ok(connection) => Self::identify(socket, connection).await,
            Err(Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                Self::connect(loopback).await
            }
            Err(error) => Err(error),
        }
    }

    async fn handshake(transport: Arc<dyn http::Transport>) -> Result<Self, Error> {
        let connection = transport.open().await?;
        Self::identify(transport, connection).await
    }

    async fn identify(
        transport: Arc<dyn http::Transport>,
        mut connection: http::Connection,
    ) -> Result<Self, Error> {
        let meta: Metadata = connection.get("/v2/meta").await?;
        meta.check()?;
        Ok(Self {
            transport,
            connection,
            meta,
        })
    }
    pub fn metadata(&self) -> &Metadata {
        &self.meta
    }

    pub fn follow(self, saved: Option<Cursor>) -> Follower {
        let cursor = saved.unwrap_or_else(|| Cursor {
            host: self.meta.host.clone(),
            log: self.meta.log.id.clone(),
            seq: 0,
        });
        Follower {
            transport: self.transport.clone(),
            cursor,
            client: Some(self),
            pending: VecDeque::new(),
            stopped: false,
        }
    }
}

pub struct Follower {
    transport: Arc<dyn http::Transport>,
    cursor: Cursor,
    client: Option<Client>,
    pending: VecDeque<Delivery>,
    stopped: bool,
}

impl Follower {
    /// The position of the last item passed to the caller, including a reported gap.
    pub fn cursor(&self) -> &Cursor {
        &self.cursor
    }

    fn deliver(&mut self, item: Delivery) -> Delivery {
        match &item {
            Delivery::Gap(gap) => self.cursor.seq = gap.to,
            Delivery::Event(event) => self.cursor.seq = event.seq,
            Delivery::LogReset { .. } => self.stopped = true,
            Delivery::Idle => {}
        }
        item
    }

    fn reset(&self, host: &str, log: &str) -> Option<Delivery> {
        (host != self.cursor.host || log != self.cursor.log).then(|| Delivery::LogReset {
            host: host.to_owned(),
            log: log.to_owned(),
        })
    }

    fn accept(&mut self, page: Page) -> Result<Delivery, Error> {
        if page.host.is_empty() || page.log.is_empty() {
            return Err(Error::Protocol("missing page identity"));
        }
        if let Some(reset) = self.reset(&page.host, &page.log) {
            return Ok(reset);
        }
        let mut previous = self.cursor.seq;
        if let Some(gap) = &page.gap {
            if previous.checked_add(1) != Some(gap.from) || gap.to < gap.from || gap.to > page.head
            {
                return Err(Error::Protocol("inconsistent retention gap"));
            }
            previous = gap.to;
        }
        if page.events.len() > LIMIT {
            return Err(Error::Protocol("too many events in page"));
        }
        for event in &page.events {
            if event.host != page.host
                || previous.checked_add(1) != Some(event.seq)
                || event.seq > page.head
            {
                return Err(Error::Protocol("inconsistent event order or host"));
            }
            previous = event.seq;
        }
        // The request has no filters. Its next position cannot pass an event or
        // retention gap that this reader has yet to deliver.
        if page.next != previous {
            return Err(Error::Protocol("unreported advance in the event cursor"));
        }
        self.pending.extend(page.gap.map(Delivery::Gap));
        self.pending.extend(
            page.events
                .into_iter()
                .map(|e| Delivery::Event(Box::new(e))),
        );
        Ok(self.pending.pop_front().unwrap_or(Delivery::Idle))
    }

    async fn read(&mut self, wait: u8) -> Result<Delivery, Error> {
        // Taking ownership drops a partially read connection if the caller
        // cancels the future, so its next read starts with a fresh handshake.
        let mut client = match self.client.take() {
            Some(client) => client,
            None => Client::handshake(self.transport.clone()).await?,
        };
        if let Some(reset) = self.reset(&client.meta.host, &client.meta.log.id) {
            return Ok(reset);
        }
        let path = format!(
            "/v2/events?after={}&limit={LIMIT}&wait={wait}",
            self.cursor.seq
        );
        let page: Page = client.connection.get(&path).await?;
        let item = self.accept(page)?;
        self.client = Some(client);
        Ok(item)
    }

    /// Wait up to 25 seconds per page. Disconnects restart the handshake and
    /// resume at the last delivered item, with a 250 ms to 10 s backoff.
    /// After a reset, this subscription returns `None` until dropped.
    pub async fn next(&mut self, wait_secs: u8) -> Result<Option<Delivery>, Error> {
        if wait_secs > 25 {
            return Err(Error::Protocol("event page wait exceeds 25 seconds"));
        }
        if self.stopped {
            return Ok(None);
        }
        if let Some(item) = self.pending.pop_front() {
            return Ok(Some(self.deliver(item)));
        }
        let mut backoff = Duration::from_millis(250);
        loop {
            match self.read(wait_secs).await {
                Ok(item) => return Ok(Some(self.deliver(item))),
                Err(Error::Io(_) | Error::Timeout | Error::Status(502..=504)) => {
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(10));
                }
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(test)]
mod tests;
