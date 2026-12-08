//! The TURN client, over UDP, TCP, or TLS to the server, without I/O.
//!
//! [`Relay`] wraps `turn-client-proto` (UDP and TCP) and `turn-client-rustls` (TLS
//! over TCP, with the caller's `rustls` configuration on the workspace's `ring`
//! provider). The relayed side is always UDP. The caller moves bytes between the
//! relay and one socket to the server, and passes time in; the relay never reads a
//! clock.

use rustls::ClientConfig;
use rustls_pki_types::ServerName;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{BTreeSet, VecDeque};
use std::fmt;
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
use turn_client_rustls::TurnClientRustls;

turn_client_proto::impl_client!(
    Client,
    (Udp, TurnClientUdp),
    (Tcp, TurnClientTcp),
    (Tls, TurnClientRustls)
);

/// A secret string, such as a TURN credential. `Debug` never prints it and there is
/// no `Display`; it is overwritten when dropped.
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

/// TURN credentials. `Debug` prints the username only.
#[derive(Clone, PartialEq, Eq)]
pub struct RelayCredentials {
    pub username: String,
    pub credential: Secret,
}

impl fmt::Debug for RelayCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayCredentials")
            .field("username", &self.username)
            .field("credential", &self.credential)
            .finish()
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
    Failed,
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
        let client = match server.transport {
            RelayTransport::Udp => Client::Udp(TurnClientUdp::allocate(local, server.addr, config)),
            RelayTransport::Tcp => Client::Tcp(TurnClientTcp::allocate(local, server.addr, config)),
            RelayTransport::Tls => {
                let tls = tls.ok_or(RelayError::Tls)?;
                let name =
                    ServerName::try_from(server.name.clone()).map_err(|_| RelayError::Tls)?;
                Client::Tls(TurnClientRustls::allocate(
                    local,
                    server.addr,
                    config,
                    name,
                    tls,
                ))
            }
        };
        Ok(Self {
            client,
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

    /// Bytes that arrived from the TURN server on the caller's socket to it.
    pub fn handle_input(&mut self, now: Instant, bytes: &[u8]) {
        let at = self.clock(now);
        let transmit = Transmit::new(
            bytes,
            self.client.transport(),
            self.server.addr,
            self.client.local_addr(),
        );
        if let TurnRecvRet::PeerData(data) = self.client.recv(transmit, at) {
            self.received.push_back((data.peer, data.data().to_vec()));
        }
        while let Some(data) = self.client.poll_recv(at) {
            self.received.push_back((data.peer, data.data().to_vec()));
        }
        self.drain_events();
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
            if self.pending_permissions.insert(peer.ip()) {
                self.client
                    .create_permission(TransportType::Udp, peer.ip(), at)
                    .map_err(|_| RelayError::NotAllocated)?;
            }
            return Err(RelayError::PermissionPending);
        }
        match self.client.send_to(TransportType::Udp, peer, bytes, at) {
            Ok(Some(transmit)) => Ok(Some(transmit.build().data)),
            Ok(None) => Ok(None),
            Err(_) => Err(RelayError::NotAllocated),
        }
    }

    /// The next bytes to send to the TURN server on the caller's socket.
    pub fn poll_transmit(&mut self, now: Instant) -> Option<Vec<u8>> {
        let at = self.clock(now);
        let transmit = self.client.poll_transmit(at)?;
        Some(transmit.data.to_vec())
    }

    /// The next datagram a peer sent to the relayed address: `(peer, bytes)`.
    pub fn poll_received(&mut self) -> Option<(SocketAddr, Vec<u8>)> {
        self.received.pop_front()
    }

    /// Advance timers to `now` and return when to call again.
    pub fn poll_timeout(&mut self, now: Instant) -> Option<Instant> {
        let at = self.clock(now);
        let ret = self.client.poll(at);
        self.drain_events();
        match ret {
            TurnPollRet::WaitUntil(until) => {
                if self.state == RelayState::Failed {
                    None
                } else {
                    // A TLS handshake in flight reports a far deadline; stay responsive.
                    Some(self.unclock(until).min(now + Duration::from_secs(1)))
                }
            }
            TurnPollRet::Closed => {
                if self.state == RelayState::Allocating {
                    self.state = RelayState::Failed;
                }
                None
            }
            TurnPollRet::AllocateTcpSocket { .. } | TurnPollRet::TcpClose { .. } => Some(now),
        }
    }

    fn drain_events(&mut self) {
        while let Some(event) = self.client.poll_event() {
            match event {
                TurnEvent::AllocationCreated(TransportType::Udp, addr) => {
                    self.state = RelayState::Allocated(addr);
                }
                TurnEvent::AllocationCreateFailed(_) => {
                    if self.state == RelayState::Allocating {
                        self.state = RelayState::Failed;
                    }
                }
                TurnEvent::PermissionCreated(_, ip) | TurnEvent::PermissionCreateFailed(_, ip) => {
                    self.pending_permissions.remove(&ip);
                }
                _ => {}
            }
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
        assert!(shown.contains("viewer"));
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
