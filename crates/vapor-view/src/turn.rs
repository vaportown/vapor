// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The TURN client, over UDP, TCP, or TLS to the server, without I/O.
//!
//! [`Relay`] wraps `turn-client-proto`'s UDP and TCP clients. For TLS it runs the
//! TCP client inside a `rustls` client connection built from the caller's
//! configuration, on the workspace's `ring` provider. The relayed side is always
//! UDP. The caller moves bytes between the relay and one socket to the server, and
//! passes time in; the relay never reads a clock.
//!
//! Nothing the server sends can panic the relay: a broken TLS record, a protocol
//! error, or a message the client did not expect ends the allocation as
//! [`RelayState::Failed`] or [`RelayState::Lost`], or is ignored.

use rustls::ClientConfig;
use rustls::ClientConnection;
use rustls_pki_types::ServerName;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{BTreeSet, VecDeque};
use std::fmt;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use turn_client_proto::api::{TurnClientApi, TurnConfig, TurnEvent, TurnPollRet, TurnRecvRet};
use turn_client_proto::stun::Instant as TurnInstant;
use turn_client_proto::stun::agent::Transmit;
use turn_client_proto::stun::types::TransportType;
use turn_client_proto::tcp::TurnClientTcp;
use turn_client_proto::types::TurnCredentials;
use turn_client_proto::udp::TurnClientUdp;

turn_client_proto::impl_client!(Client, (Udp, TurnClientUdp), (Tcp, TurnClientTcp));

/// Datagrams from peers kept for the caller before the oldest is dropped.
pub const MAX_QUEUED: usize = 256;
/// Plaintext the TLS layer holds for sending before the handshake ends.
pub const TLS_BUFFER_LIMIT: usize = 64 * 1024;

/// A secret string, such as a TURN credential. `Debug` never prints it and there is
/// no `Display`. Its own buffer is overwritten when dropped; copies the TURN client
/// makes (its credentials and the long-term key) are not.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: String) -> Self {
        Self(value)
    }

    /// The secret, for the one call that needs it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        let mut bytes = std::mem::take(&mut self.0).into_bytes();
        bytes.fill(0);
        std::hint::black_box(&bytes);
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(Self)
    }
}

/// TURN credentials. `Debug` prints neither the username, which carries a device
/// id, nor the credential.
#[derive(Clone, PartialEq, Eq)]
pub struct RelayCredentials {
    pub username: String,
    pub credential: Secret,
}

impl fmt::Debug for RelayCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RelayCredentials(..)")
    }
}

/// How a client reaches the TURN server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RelayTransport {
    Udp,
    Tcp,
    Tls,
}

/// One TURN server address for one transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayServer {
    pub transport: RelayTransport,
    pub addr: SocketAddr,
    /// The name the server's TLS certificate carries; used only for [`RelayTransport::Tls`].
    pub name: String,
}

/// Where an allocation stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayState {
    Allocating,
    Allocated(SocketAddr),
    /// The allocation was never made.
    Failed,
    /// The allocation was made and is gone: a refresh failed, the server closed the
    /// connection, or the TLS session broke. A new one needs a new [`Relay`].
    Lost,
}

/// Why a relay could not start or send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayError {
    /// TLS was asked for without a `rustls` configuration or a valid server name.
    Tls,
    /// The allocation is not in place, or failed.
    NotAllocated,
    /// A permission for the peer is being created; the datagram was dropped and the
    /// caller's protocol retransmits.
    PermissionPending,
}

impl fmt::Display for RelayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Tls => "TLS to the TURN server needs a configuration and a server name",
            Self::NotAllocated => "the TURN allocation is not in place",
            Self::PermissionPending => "a TURN permission for the peer is pending",
        })
    }
}

impl std::error::Error for RelayError {}

/// One allocation on a TURN server.
pub struct Relay {
    client: Client,
    /// The TLS session the TCP client runs inside, for [`RelayTransport::Tls`].
    tls: Option<Box<ClientConnection>>,
    server: RelayServer,
    epoch: Instant,
    state: RelayState,
    pending_permissions: BTreeSet<IpAddr>,
    received: VecDeque<(SocketAddr, Vec<u8>)>,
}

impl fmt::Debug for Relay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The inner client's own `Debug` includes the credentials; never print it.
        f.debug_struct("Relay")
            .field("server", &self.server)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl Relay {
    /// Start an allocation from `local` to `server`. `epoch` is any fixed instant at or
    /// before the first `now` the caller passes; it maps time onto the TURN client's
    /// own clock type.
    pub fn new(
        server: RelayServer,
        credentials: &RelayCredentials,
        local: SocketAddr,
        epoch: Instant,
        tls: Option<Arc<ClientConfig>>,
    ) -> Result<Self, RelayError> {
        let credentials =
            TurnCredentials::new(&credentials.username, credentials.credential.expose());
        let config = TurnConfig::new(credentials);
        let (client, tls) = match server.transport {
            RelayTransport::Udp => (
                Client::Udp(TurnClientUdp::allocate(local, server.addr, config)),
                None,
            ),
            RelayTransport::Tcp => (
                Client::Tcp(TurnClientTcp::allocate(local, server.addr, config)),
                None,
            ),
            RelayTransport::Tls => {
                let tls = tls.ok_or(RelayError::Tls)?;
                let name =
                    ServerName::try_from(server.name.clone()).map_err(|_| RelayError::Tls)?;
                let mut connection =
                    ClientConnection::new(tls, name).map_err(|_| RelayError::Tls)?;
                connection.set_buffer_limit(Some(TLS_BUFFER_LIMIT));
                (
                    Client::Tcp(TurnClientTcp::allocate(local, server.addr, config)),
                    Some(Box::new(connection)),
                )
            }
        };
        Ok(Self {
            client,
            tls,
            server,
            epoch,
            state: RelayState::Allocating,
            pending_permissions: BTreeSet::new(),
            received: VecDeque::new(),
        })
    }

    pub fn server(&self) -> &RelayServer {
        &self.server
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.client.local_addr()
    }

    pub fn state(&self) -> RelayState {
        self.state
    }

    pub fn relayed_addr(&self) -> Option<SocketAddr> {
        match self.state {
            RelayState::Allocated(addr) => Some(addr),
            _ => None,
        }
    }

    fn clock(&self, now: Instant) -> TurnInstant {
        let nanos = now.saturating_duration_since(self.epoch).as_nanos();
        TurnInstant::from_nanos(i64::try_from(nanos).unwrap_or(i64::MAX))
    }

    fn unclock(&self, at: TurnInstant) -> Instant {
        let since = at.saturating_duration_since(TurnInstant::from_nanos(0));
        self.epoch + since
    }

    /// The relay can no longer carry anything.
    fn end(&mut self) {
        self.state = match self.state {
            RelayState::Allocating | RelayState::Failed => RelayState::Failed,
            RelayState::Allocated(_) | RelayState::Lost => RelayState::Lost,
        };
        self.pending_permissions.clear();
    }

    fn is_over(&self) -> bool {
        matches!(self.state, RelayState::Failed | RelayState::Lost)
    }

    /// Bytes that arrived from the TURN server on the caller's socket to it.
    pub fn handle_input(&mut self, now: Instant, bytes: &[u8]) {
        if self.is_over() {
            return;
        }
        let at = self.clock(now);
        if self.tls.is_some() {
            self.handle_tls_input(at, bytes);
        } else {
            self.handle_plain(at, bytes);
        }
        self.drain_events();
    }

    fn handle_plain(&mut self, at: TurnInstant, bytes: &[u8]) {
        let transmit = Transmit::new(
            bytes,
            self.client.transport(),
            self.server.addr,
            self.client.local_addr(),
        );
        if let TurnRecvRet::PeerData(data) = self.client.recv(transmit, at) {
            let item = (data.peer, data.data().to_vec());
            self.queue(item);
        }
        while let Some(data) = self.client.poll_recv(at) {
            let item = (data.peer, data.data().to_vec());
            self.queue(item);
        }
    }

    fn handle_tls_input(&mut self, at: TurnInstant, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let mut plain = Vec::new();
            {
                let Some(tls) = self.tls.as_mut() else {
                    return;
                };
                if !matches!(tls.read_tls(&mut bytes), Ok(n) if n > 0)
                    || tls.process_new_packets().is_err()
                {
                    // A broken record or session; rustls queues an alert for the
                    // caller to send before closing.
                    self.end();
                    return;
                }
                let mut buf = [0u8; 4096];
                loop {
                    match tls.reader().read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => plain.extend_from_slice(&buf[..n]),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(_) => {
                            self.end();
                            return;
                        }
                    }
                }
            }
            // Each record's plaintext goes on as it arrives, so none piles up here.
            if !plain.is_empty() {
                self.handle_plain(at, &plain);
            }
        }
    }

    fn queue(&mut self, item: (SocketAddr, Vec<u8>)) {
        if self.received.len() >= MAX_QUEUED {
            self.received.pop_front();
        }
        self.received.push_back(item);
    }

    /// Ask the server to let `peer` reach the relayed address, before the first
    /// datagram to it. Does nothing when a permission exists or is pending.
    pub fn permit(&mut self, now: Instant, peer: IpAddr) {
        if self.relayed_addr().is_none()
            || self.client.have_permission(TransportType::Udp, peer)
            || self.pending_permissions.contains(&peer)
        {
            return;
        }
        let at = self.clock(now);
        if self
            .client
            .create_permission(TransportType::Udp, peer, at)
            .is_ok()
        {
            self.pending_permissions.insert(peer);
        }
    }

    /// Send a datagram from the relayed address to `peer`. The first datagram to a new
    /// peer address asks the server for a permission and is dropped.
    pub fn send_to(
        &mut self,
        now: Instant,
        peer: SocketAddr,
        bytes: &[u8],
    ) -> Result<Option<Vec<u8>>, RelayError> {
        if self.relayed_addr().is_none() {
            return Err(RelayError::NotAllocated);
        }
        let at = self.clock(now);
        if !self.client.have_permission(TransportType::Udp, peer.ip()) {
            self.permit(now, peer.ip());
            return Err(RelayError::PermissionPending);
        }
        let wire = match self.client.send_to(TransportType::Udp, peer, bytes, at) {
            Ok(Some(transmit)) => transmit.build().data,
            Ok(None) => return Ok(None),
            Err(_) => return Err(RelayError::NotAllocated),
        };
        if self.tls.is_none() {
            return Ok(Some(wire));
        }
        Ok(self.seal(&wire))
    }

    /// Encrypt plaintext for the server; `None` when the TLS session cannot take it.
    fn seal(&mut self, plain: &[u8]) -> Option<Vec<u8>> {
        let tls = self.tls.as_mut()?;
        if tls.writer().write_all(plain).is_err() {
            self.end();
            return None;
        }
        self.drain_tls()
    }

    fn drain_tls(&mut self) -> Option<Vec<u8>> {
        let tls = self.tls.as_mut()?;
        let mut out = Vec::new();
        while tls.wants_write() {
            match tls.write_tls(&mut out) {
                Ok(0) => break,
                Ok(_) => {}
                Err(_) => {
                    self.end();
                    break;
                }
            }
        }
        (!out.is_empty()).then_some(out)
    }

    /// The next bytes to send to the TURN server on the caller's socket.
    pub fn poll_transmit(&mut self, now: Instant) -> Option<Vec<u8>> {
        let at = self.clock(now);
        if self.tls.is_none() {
            if self.is_over() {
                return None;
            }
            let transmit = self.client.poll_transmit(at)?;
            return Some(transmit.data.to_vec());
        }
        if !self.is_over() {
            while let Some(transmit) = self.client.poll_transmit(at) {
                let Some(tls) = self.tls.as_mut() else {
                    break;
                };
                if tls.writer().write_all(&transmit.data).is_err() {
                    self.end();
                    break;
                }
            }
        }
        // After a failure this flushes the alert rustls queued, too.
        self.drain_tls()
    }

    /// The next datagram a peer sent to the relayed address: `(peer, bytes)`.
    pub fn poll_received(&mut self) -> Option<(SocketAddr, Vec<u8>)> {
        self.received.pop_front()
    }

    /// Advance timers to `now` and return when to call again.
    pub fn poll_timeout(&mut self, now: Instant) -> Option<Instant> {
        if self.is_over() {
            return None;
        }
        let at = self.clock(now);
        let ret = self.client.poll(at);
        self.drain_events();
        match ret {
            TurnPollRet::WaitUntil(until) => {
                if self.is_over() {
                    None
                } else {
                    // A TLS handshake in flight reports a far deadline; stay responsive.
                    Some(self.unclock(until).min(now + Duration::from_secs(1)))
                }
            }
            TurnPollRet::Closed => {
                self.end();
                None
            }
            // TCP allocations (RFC 6062) are never requested, so neither is asked for;
            // treat either as the end rather than spin.
            TurnPollRet::AllocateTcpSocket { .. } | TurnPollRet::TcpClose { .. } => {
                self.end();
                None
            }
        }
    }

    fn drain_events(&mut self) {
        while let Some(event) = self.client.poll_event() {
            match event {
                TurnEvent::AllocationCreated(TransportType::Udp, addr) => {
                    if self.state == RelayState::Allocating {
                        self.state = RelayState::Allocated(addr);
                    }
                }
                TurnEvent::AllocationCreateFailed(_) => self.end(),
                TurnEvent::PermissionCreated(_, ip) => {
                    self.pending_permissions.remove(&ip);
                }
                TurnEvent::PermissionCreateFailed(_, ip) => {
                    // The server stopped taking these credentials, or refuses the
                    // peer: the allocation can carry nothing new. It is lost, and the
                    // caller makes another with the credentials it holds now.
                    self.pending_permissions.remove(&ip);
                    self.end();
                }
                _ => {}
            }
        }
        if let RelayState::Allocated(addr) = self.state
            && !self.client.relayed_addresses().any(|(_, a)| a == addr)
        {
            self.end();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_never_print() {
        let credentials = RelayCredentials {
            username: "1700000000:viewer".into(),
            credential: Secret::new("hunter2-credential".into()),
        };
        let shown = format!("{credentials:?}");
        assert!(!shown.contains("viewer"), "{shown}");
        assert!(!shown.contains("hunter2"), "{shown}");
        let server = RelayServer {
            transport: RelayTransport::Udp,
            addr: "192.0.2.1:3478".parse().unwrap(),
            name: "turn.test".into(),
        };
        let relay = Relay::new(
            server,
            &credentials,
            "198.51.100.2:5000".parse().unwrap(),
            Instant::now(),
            None,
        )
        .unwrap();
        let shown = format!("{relay:?}");
        assert!(!shown.contains("hunter2"), "{shown}");
    }

    #[test]
    fn tls_without_a_configuration_is_refused() {
        let credentials = RelayCredentials {
            username: "u".into(),
            credential: Secret::new("p".into()),
        };
        let server = RelayServer {
            transport: RelayTransport::Tls,
            addr: "192.0.2.1:443".parse().unwrap(),
            name: "turn.test".into(),
        };
        let relay = Relay::new(
            server,
            &credentials,
            "198.51.100.2:5000".parse().unwrap(),
            Instant::now(),
            None,
        );
        assert_eq!(relay.err(), Some(RelayError::Tls));
    }
}
