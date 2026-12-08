//! One end of a view's transport: the peer, its TURN allocation, and the ladder,
//! driven by datagrams and time.
//!
//! The caller owns the sockets: UDP sockets for host candidates, and one socket per
//! TURN server transport. It passes every datagram or stream segment that arrives
//! and the current time, sends what [`ViewTransport::poll_output`] returns, and calls
//! again at [`ViewTransport::poll_timeout`].

use crate::ladder::{Action, Input, Ladder, LadderConfig, Policy, Rung};
use crate::peer::{Peer, PeerError, PeerEvent, PeerOutput, Role};
use crate::turn::{Relay, RelayCredentials, RelayServer, RelayState, RelayTransport};
use crate::wire::Sdp;
use rustls::ClientConfig;
use std::collections::{BTreeSet, VecDeque};
use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;
use str0m::Candidate;

/// The kind of socket bytes travel on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Net {
    Udp,
    /// A TCP connection; TLS bytes to a TURN server travel on one too.
    Tcp,
}

/// Bytes on a socket. Over TCP they are a segment of the stream, in order.
#[derive(Clone, PartialEq, Eq)]
pub struct Datagram {
    pub net: Net,
    pub from: SocketAddr,
    pub to: SocketAddr,
    pub bytes: Vec<u8>,
}

impl fmt::Debug for Datagram {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Datagram({:?} {} -> {}, {} bytes)",
            self.net,
            self.from,
            self.to,
            self.bytes.len()
        )
    }
}

/// A TURN server the viewer may use, with the local address of its socket to it.
#[derive(Debug, Clone)]
pub struct RelayRoute {
    pub server: RelayServer,
    pub local: SocketAddr,
}

/// How one end of a view starts.
#[derive(Clone)]
pub struct TransportConfig {
    pub role: Role,
    /// A fixed instant at or before the first `now`; it maps time for the TURN client.
    pub epoch: Instant,
    /// Local UDP socket addresses offered as host candidates.
    pub sockets: Vec<SocketAddr>,
    pub relays: Vec<RelayRoute>,
    pub credentials: Option<RelayCredentials>,
    pub tls: Option<Arc<ClientConfig>>,
    pub policy: Policy,
    pub ladder: LadderConfig,
}

impl fmt::Debug for TransportConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TransportConfig")
            .field("role", &self.role)
            .field("sockets", &self.sockets)
            .field("relays", &self.relays)
            .field("credentials", &self.credentials)
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

/// What the caller does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportOutput {
    Send(Datagram),
    /// Close the socket from `local` to `remote`.
    Close {
        net: Net,
        local: SocketAddr,
        remote: SocketAddr,
    },
    Event(PeerEvent),
    /// The path in use changed (viewer).
    Rung(Rung),
    /// Candidates are gathered: send this offer to the host (viewer).
    Offer(Sdp),
}

/// One end of a view's transport.
pub struct ViewTransport {
    config: TransportConfig,
    peer: Peer,
    ladder: Option<Ladder>,
    relay: Option<Relay>,
    relay_reported: Option<RelayState>,
    remote_relayed: BTreeSet<SocketAddr>,
    path: Option<Rung>,
    peer_deadline: Instant,
    out: VecDeque<TransportOutput>,
}

impl fmt::Debug for ViewTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ViewTransport")
            .field("role", &self.config.role)
            .field("relay", &self.relay)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl ViewTransport {
    /// The viewer: start gathering. The offer arrives as [`TransportOutput::Offer`].
    pub fn viewer(config: TransportConfig, now: Instant) -> Self {
        let transports: Vec<RelayTransport> = if config.credentials.is_some() {
            config.relays.iter().map(|r| r.server.transport).collect()
        } else {
            Vec::new()
        };
        let mut ladder = Ladder::new(config.ladder, config.policy, transports);
        ladder.start(now);
        let mut transport = Self::new(config, Some(ladder), now);
        transport.pump(now);
        transport
    }

    /// The host: offer host candidates and wait for the viewer's offer.
    pub fn host(config: TransportConfig, now: Instant) -> Result<Self, PeerError> {
        let mut transport = Self::new(config, None, now);
        for addr in transport.config.sockets.clone() {
            transport.peer.add_host_candidate(addr)?;
        }
        Ok(transport)
    }

    fn new(config: TransportConfig, ladder: Option<Ladder>, now: Instant) -> Self {
        Self {
            peer: Peer::new(config.role, now),
            config,
            ladder,
            relay: None,
            relay_reported: None,
            remote_relayed: BTreeSet::new(),
            path: None,
            peer_deadline: now,
            out: VecDeque::new(),
        }
    }

    /// The host answers the viewer's offer.
    pub fn accept_offer(&mut self, now: Instant, offer: &Sdp) -> Result<Sdp, PeerError> {
        self.remote_relayed = relayed_candidates(offer);
        let answer = self.peer.accept_offer(offer)?;
        self.pump(now);
        Ok(answer)
    }

    /// The viewer takes the host's answer.
    pub fn accept_answer(&mut self, now: Instant, answer: &Sdp) -> Result<(), PeerError> {
        self.remote_relayed = relayed_candidates(answer);
        self.peer.accept_answer(answer)?;
        self.pump(now);
        Ok(())
    }

    /// [`crate::wire::fingerprint_digest`] of this end's own session description.
    pub fn fingerprint_digest(&self) -> Option<[u8; 32]> {
        self.peer.fingerprint_digest()
    }

    /// The path in use, on the viewer.
    pub fn rung(&self) -> Option<Rung> {
        self.ladder.as_ref().and_then(Ladder::rung)
    }

    /// Bytes that arrived on one of the caller's sockets.
    pub fn handle_datagram(&mut self, now: Instant, datagram: Datagram) -> Result<(), PeerError> {
        let from_server = self.relay.as_ref().is_some_and(|relay| {
            relay.server().addr == datagram.from && relay.local_addr() == datagram.to
        });
        if from_server {
            if let Some(relay) = self.relay.as_mut() {
                relay.handle_input(now, &datagram.bytes);
            }
        } else if datagram.net == Net::Udp && self.config.sockets.contains(&datagram.to) {
            self.peer
                .receive(now, datagram.from, datagram.to, &datagram.bytes)?;
            self.heard(now);
        }
        self.pump(now);
        Ok(())
    }

    /// Advance every timer to `now`.
    pub fn handle_timeout(&mut self, now: Instant) -> Result<(), PeerError> {
        if now >= self.peer_deadline {
            self.peer.timeout(now)?;
        }
        if let Some(ladder) = self.ladder.as_mut()
            && ladder.poll_timeout().is_some_and(|at| now >= at)
        {
            ladder.handle_timeout(now);
        }
        self.pump(now);
        Ok(())
    }

    /// When to call [`ViewTransport::handle_timeout`] next.
    pub fn poll_timeout(&mut self, now: Instant) -> Instant {
        let mut at = self.peer_deadline;
        if let Some(relay) = self.relay.as_mut()
            && let Some(relay_at) = relay.poll_timeout(now)
        {
            at = at.min(relay_at);
        }
        if let Some(ladder_at) = self.ladder.as_ref().and_then(Ladder::poll_timeout) {
            at = at.min(ladder_at);
        }
        at.max(now)
    }

    pub fn poll_output(&mut self) -> Option<TransportOutput> {
        self.out.pop_front()
    }

    /// The host sends one access unit.
    pub fn send_frame(&mut self, now: Instant, access_unit: &[u8]) -> Result<(), PeerError> {
        self.peer.send_frame(now, access_unit)?;
        self.pump(now);
        Ok(())
    }

    /// Send one data channel message. Returns false when the channel is not open.
    pub fn send_data(&mut self, now: Instant, bytes: &[u8]) -> Result<bool, PeerError> {
        let sent = self.peer.send_data(bytes)?;
        self.pump(now);
        Ok(sent)
    }

    fn heard(&mut self, now: Instant) {
        if let Some(ladder) = self.ladder.as_mut() {
            ladder.handle(now, Input::Heard);
        }
    }

    /// Move everything that is ready between the ladder, the relay, and the peer.
    fn pump(&mut self, now: Instant) {
        loop {
            let mut progressed = self.run_ladder(now);
            progressed |= self.run_relay(now);
            progressed |= self.run_peer(now);
            if !progressed {
                break;
            }
        }
    }

    fn run_ladder(&mut self, now: Instant) -> bool {
        let mut progressed = false;
        while let Some(action) = self.ladder.as_mut().and_then(Ladder::poll_action) {
            progressed = true;
            match action {
                Action::Allocate(transport) => self.allocate(now, transport),
                Action::Release(transport) => self.release(transport),
                Action::Gathered { relay, relay_only } => self.gathered(relay, relay_only),
                Action::Rung(rung) => self.out.push_back(TransportOutput::Rung(rung)),
            }
        }
        progressed
    }

    fn allocate(&mut self, now: Instant, transport: RelayTransport) {
        let route = self
            .config
            .relays
            .iter()
            .find(|r| r.server.transport == transport);
        let relay = match (route, &self.config.credentials) {
            (Some(route), Some(credentials)) => Relay::new(
                route.server.clone(),
                credentials,
                route.local,
                self.config.epoch,
                self.config.tls.clone(),
            )
            .ok(),
            _ => None,
        };
        self.relay_reported = None;
        match relay {
            Some(relay) => self.relay = Some(relay),
            None => {
                if let Some(ladder) = self.ladder.as_mut() {
                    ladder.handle(now, Input::RelayFailed(transport));
                }
            }
        }
    }

    fn release(&mut self, transport: RelayTransport) {
        if !self
            .relay
            .as_ref()
            .is_some_and(|r| r.server().transport == transport)
        {
            return;
        }
        if let Some(relay) = self.relay.take()
            && transport != RelayTransport::Udp
        {
            self.out.push_back(TransportOutput::Close {
                net: Net::Tcp,
                local: relay.local_addr(),
                remote: relay.server().addr,
            });
        }
    }

    fn gathered(&mut self, relay: Option<RelayTransport>, relay_only: bool) {
        if !relay_only {
            for addr in self.config.sockets.clone() {
                let _ = self.peer.add_host_candidate(addr);
            }
        }
        if relay.is_some()
            && let Some(r) = self.relay.as_ref()
            && let Some(relayed) = r.relayed_addr()
        {
            let _ = self.peer.add_relayed_candidate(relayed, r.local_addr());
        }
        if let Ok(offer) = self.peer.offer() {
            self.out.push_back(TransportOutput::Offer(offer));
        }
    }

    fn run_relay(&mut self, now: Instant) -> bool {
        let Some(relay) = self.relay.as_mut() else {
            return false;
        };
        let mut progressed = false;
        relay.poll_timeout(now);
        let state = relay.state();
        if self.relay_reported != Some(state) {
            self.relay_reported = Some(state);
            let transport = relay.server().transport;
            let input = match state {
                RelayState::Allocated(_) => Some(Input::RelayAllocated(transport)),
                RelayState::Failed => Some(Input::RelayFailed(transport)),
                RelayState::Allocating => None,
            };
            if let (Some(input), Some(ladder)) = (input, self.ladder.as_mut()) {
                ladder.handle(now, input);
                progressed = true;
            }
        }
        let Some(relay) = self.relay.as_mut() else {
            return progressed;
        };
        let net = if relay.server().transport == RelayTransport::Udp {
            Net::Udp
        } else {
            Net::Tcp
        };
        while let Some(bytes) = relay.poll_transmit(now) {
            progressed = true;
            self.out.push_back(TransportOutput::Send(Datagram {
                net,
                from: relay.local_addr(),
                to: relay.server().addr,
                bytes,
            }));
        }
        let relayed = relay.relayed_addr();
        let mut received = Vec::new();
        while let Some(item) = relay.poll_received() {
            received.push(item);
        }
        if let Some(relayed) = relayed {
            for (peer, bytes) in received {
                progressed = true;
                if self.peer.receive(now, peer, relayed, &bytes).is_ok() {
                    self.heard(now);
                }
            }
        }
        progressed
    }

    fn run_peer(&mut self, now: Instant) -> bool {
        let mut progressed = false;
        loop {
            let output = match self.peer.poll() {
                Ok(output) => output,
                Err(_) => return progressed,
            };
            match output {
                PeerOutput::Timeout(at) => {
                    self.peer_deadline = at;
                    return progressed;
                }
                PeerOutput::Transmit { from, to, bytes } => {
                    progressed = true;
                    self.transmit(now, from, to, bytes);
                }
                PeerOutput::Event(event) => {
                    progressed = true;
                    if matches!(event, PeerEvent::Frame { .. } | PeerEvent::Data(_)) {
                        self.heard(now);
                    }
                    self.out.push_back(TransportOutput::Event(event));
                }
            }
        }
    }

    fn transmit(&mut self, now: Instant, from: SocketAddr, to: SocketAddr, bytes: Vec<u8>) {
        let relayed = self.relay.as_ref().and_then(Relay::relayed_addr);
        let via_relay = relayed == Some(from);
        // DTLS, SRTP, and SCTP bytes (not STUN checks) show the pair ICE selected.
        if self.peer.is_connected() && bytes.first().is_some_and(|b| *b >= 20) {
            let rung = if via_relay {
                self.relay
                    .as_ref()
                    .map(|r| Rung::Relayed(r.server().transport))
            } else if self.remote_relayed.contains(&to) {
                None
            } else {
                Some(Rung::Direct)
            };
            if let Some(rung) = rung
                && self.path != Some(rung)
            {
                self.path = Some(rung);
                if let Some(ladder) = self.ladder.as_mut() {
                    ladder.handle(now, Input::Connected(rung));
                }
            }
        }
        if via_relay {
            let Some(relay) = self.relay.as_mut() else {
                return;
            };
            if let Ok(Some(wire)) = relay.send_to(now, to, &bytes) {
                let net = if relay.server().transport == RelayTransport::Udp {
                    Net::Udp
                } else {
                    Net::Tcp
                };
                self.out.push_back(TransportOutput::Send(Datagram {
                    net,
                    from: relay.local_addr(),
                    to: relay.server().addr,
                    bytes: wire,
                }));
            }
            // A pending permission drops the datagram; ICE and DTLS retransmit.
            while let Some(wire) = relay.poll_transmit(now) {
                let net = if relay.server().transport == RelayTransport::Udp {
                    Net::Udp
                } else {
                    Net::Tcp
                };
                self.out.push_back(TransportOutput::Send(Datagram {
                    net,
                    from: relay.local_addr(),
                    to: relay.server().addr,
                    bytes: wire,
                }));
            }
        } else {
            self.out.push_back(TransportOutput::Send(Datagram {
                net: Net::Udp,
                from,
                to,
                bytes,
            }));
        }
    }
}

/// The relayed candidate addresses a session description names.
fn relayed_candidates(sdp: &Sdp) -> BTreeSet<SocketAddr> {
    sdp.0
        .lines()
        .filter_map(|line| line.trim_end().strip_prefix("a="))
        .filter(|line| line.starts_with("candidate:") && line.contains(" typ relay"))
        .filter_map(|line| Candidate::from_sdp_string(line).ok())
        .map(|c| c.addr())
        .collect()
}
