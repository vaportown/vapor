// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One end of a view's transport: the peer, its TURN allocations, its reflexive
//! addresses, and the ladder, driven by datagrams and time.
//!
//! The caller owns the sockets: UDP sockets for host candidates, and one socket for
//! each TURN allocation, opened when [`TransportOutput::Connect`] asks and named with
//! [`ViewTransport::relay_socket`]. Every allocation gets a socket of its own: a
//! server refuses a second allocation on the 5-tuple of one that is live. The
//! caller passes every datagram or stream segment that arrives and the current time,
//! sends what [`ViewTransport::poll_output`] returns, and calls again at
//! [`ViewTransport::poll_timeout`].
//!
//! Both ends learn their public address from the TURN server's STUN port, so two
//! devices behind NATs that keep one mapping per socket reach each other directly.
//! When they cannot, the viewer's relayed address carries the view: the viewer asks
//! the TURN server to accept the host's addresses from the answer, and the host's
//! checks to the relayed address open its own NAT on the way.

use crate::ladder::{Action, Input, Ladder, LadderConfig, Policy, Rung};
use crate::peer::{LocalKind, Peer, PeerError, PeerEvent, PeerOutput, Role};
use crate::stun::{Reflex, ReflexState};
use crate::turn::{Relay, RelayCredentials, RelayServer, RelayState, RelayTransport};
use crate::wire::Sdp;
use rustls::ClientConfig;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use str0m::Candidate;
use str0m::crypto::CryptoProvider;

/// How long the host waits for its reflexive address before answering without it.
pub const ANSWER_WAIT: Duration = Duration::from_secs(2);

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

/// How one end of a view starts.
#[derive(Clone)]
pub struct TransportConfig {
    pub role: Role,
    /// A fixed instant at or before the first `now`; it maps time for the TURN client.
    pub epoch: Instant,
    /// DTLS and SRTP for the peer: [`crate::peer::apple_crypto`] in the apps.
    pub crypto: Arc<CryptoProvider>,
    /// Local UDP socket addresses offered as host candidates.
    pub sockets: Vec<SocketAddr>,
    /// The STUN server that tells each socket its public address: the TURN server's
    /// UDP address.
    pub stun: Option<SocketAddr>,
    /// The TURN servers the viewer may use; the host uses none.
    pub relays: Vec<RelayServer>,
    pub credentials: Option<RelayCredentials>,
    pub tls: Option<Arc<ClientConfig>>,
    pub policy: Policy,
    pub ladder: LadderConfig,
    /// Seeds the ladder's jitter.
    pub seed: u64,
}

impl fmt::Debug for TransportConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TransportConfig")
            .field("role", &self.role)
            .field("sockets", &self.sockets)
            .field("stun", &self.stun)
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
    /// Open a socket to a TURN server: bind a UDP socket, or connect over TCP for
    /// TCP and TLS. Name it with [`ViewTransport::relay_socket`], or report
    /// [`ViewTransport::relay_socket_failed`].
    Connect {
        transport: RelayTransport,
        server: SocketAddr,
    },
    /// Close the socket from `local` to `remote`.
    Close {
        net: Net,
        local: SocketAddr,
        remote: SocketAddr,
    },
    Event(PeerEvent),
    /// The path in use changed (viewer). [`Rung::Stills`] means no WebRTC path is
    /// live: show stills until another rung arrives.
    Rung(Rung),
    /// Send this offer to the host (viewer). After the first, it is an ICE restart.
    Offer(Sdp),
    /// Send this answer to the viewer (host).
    Answer(Sdp),
}

/// One end of a view's transport.
pub struct ViewTransport {
    config: TransportConfig,
    peer: Peer,
    ladder: Option<Ladder>,
    relays: BTreeMap<RelayTransport, Relay>,
    /// Allocations waiting for the caller's socket.
    connecting: BTreeSet<RelayTransport>,
    reported: BTreeMap<RelayTransport, RelayState>,
    reflexes: Vec<Reflex>,
    reflex_reported: bool,
    remote: BTreeSet<IpAddr>,
    remote_relayed: BTreeSet<SocketAddr>,
    path: Option<Rung>,
    pending_offer: Option<(Sdp, Instant)>,
    peer_deadline: Instant,
    out: VecDeque<TransportOutput>,
}

impl fmt::Debug for ViewTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ViewTransport")
            .field("role", &self.config.role)
            .field("relays", &self.relays)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl ViewTransport {
    /// The viewer: start gathering. The offer arrives as [`TransportOutput::Offer`].
    pub fn viewer(config: TransportConfig, now: Instant) -> Self {
        let transports: Vec<RelayTransport> = if config.credentials.is_some() {
            config.relays.iter().map(|r| r.transport).collect()
        } else {
            Vec::new()
        };
        let mut ladder = Ladder::new(config.ladder, config.policy, transports, config.seed, now);
        ladder.start(now);
        let mut transport = Self::new(config, Some(ladder), now);
        transport.pump(now);
        transport
    }

    /// The host: offer host candidates, learn its public address, and wait for the
    /// viewer's offer. The answer arrives as [`TransportOutput::Answer`].
    pub fn host(config: TransportConfig, now: Instant) -> Result<Self, PeerError> {
        let mut transport = Self::new(config, None, now);
        for addr in transport.config.sockets.clone() {
            transport.peer.add_host_candidate(addr)?;
        }
        transport.reflect(now);
        transport.pump(now);
        Ok(transport)
    }

    fn new(config: TransportConfig, ladder: Option<Ladder>, now: Instant) -> Self {
        Self {
            peer: Peer::new(config.role, now, config.crypto.clone()),
            config,
            ladder,
            relays: BTreeMap::new(),
            connecting: BTreeSet::new(),
            reported: BTreeMap::new(),
            reflexes: Vec::new(),
            reflex_reported: true,
            remote: BTreeSet::new(),
            remote_relayed: BTreeSet::new(),
            path: None,
            pending_offer: None,
            peer_deadline: now,
            out: VecDeque::new(),
        }
    }

    /// New TURN credentials, before the current ones expire. Allocations in place
    /// keep the credentials they were made with; every allocation made from now on,
    /// including one that replaces a lost allocation, uses these.
    pub fn renew_credentials(&mut self, credentials: RelayCredentials) {
        self.config.credentials = Some(credentials);
    }

    /// The host takes the viewer's offer, the first or a restart.
    pub fn accept_offer(&mut self, now: Instant, offer: &Sdp) -> Result<(), PeerError> {
        if self.config.role != Role::Host {
            return Err(PeerError::State);
        }
        let offer = usable_candidates(offer);
        str0m::change::SdpOffer::from_sdp_string(&offer.0).map_err(|_| PeerError::Sdp)?;
        self.learn_remote(&offer);
        self.pending_offer = Some((offer, now + ANSWER_WAIT));
        self.pump(now);
        Ok(())
    }

    /// The viewer takes the host's answer.
    pub fn accept_answer(&mut self, now: Instant, answer: &Sdp) -> Result<(), PeerError> {
        let answer = usable_candidates(answer);
        self.peer.accept_answer(&answer)?;
        self.learn_remote(&answer);
        self.permit_remote(now);
        self.pump(now);
        Ok(())
    }

    fn learn_remote(&mut self, sdp: &Sdp) {
        let candidates = candidates(sdp);
        self.remote = candidates.iter().map(|c| c.addr().ip()).collect();
        self.remote_relayed = candidates
            .iter()
            .filter(|c| c.kind() == str0m::CandidateKind::Relayed)
            .map(|c| c.addr())
            .collect();
    }

    /// Ask every allocation to accept the other end's addresses before its checks
    /// arrive: a TURN server drops what comes from an address without a permission.
    fn permit_remote(&mut self, now: Instant) {
        for relay in self.relays.values_mut() {
            for ip in &self.remote {
                relay.permit(now, *ip);
            }
        }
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
        let relay = self.relays.values_mut().find(|relay| {
            relay.server().addr == datagram.from && relay.local_addr() == datagram.to
        });
        if let Some(relay) = relay {
            relay.handle_input(now, &datagram.bytes);
        } else if datagram.net == Net::Udp && self.config.sockets.contains(&datagram.to) {
            let reflexed = self.reflexes.iter_mut().any(|r| {
                r.local() == datagram.to && r.handle_input(now, datagram.from, &datagram.bytes)
            });
            if !reflexed {
                self.peer
                    .receive(now, datagram.from, datagram.to, &datagram.bytes)?;
                self.heard(now, Rung::Direct);
            }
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
        for relay in self.relays.values_mut() {
            if let Some(relay_at) = relay.poll_timeout(now) {
                at = at.min(relay_at);
            }
        }
        for reflex in &self.reflexes {
            if let Some(reflex_at) = reflex.poll_timeout() {
                at = at.min(reflex_at);
            }
        }
        if let Some((_, deadline)) = &self.pending_offer {
            at = at.min(*deadline);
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

    /// Bytes arrived on `via`. Only the path in use counts: ICE keeps checking the
    /// others, and their checks say nothing about the view.
    fn heard(&mut self, now: Instant, via: Rung) {
        if self.path == Some(via)
            && let Some(ladder) = self.ladder.as_mut()
        {
            ladder.handle(now, Input::Heard);
        }
    }

    fn feed(&mut self, now: Instant, input: Input) {
        if let Some(ladder) = self.ladder.as_mut() {
            ladder.handle(now, input);
        }
    }

    fn reflect(&mut self, now: Instant) {
        self.reflexes.clear();
        self.reflex_reported = false;
        if let Some(server) = self.config.stun {
            for local in self.config.sockets.clone() {
                self.reflexes.push(Reflex::new(local, server, now));
            }
        }
    }

    /// Move everything that is ready between the ladder, the relays, the reflexive
    /// lookups, and the peer.
    fn pump(&mut self, now: Instant) {
        loop {
            let mut progressed = self.run_ladder(now);
            progressed |= self.run_reflexes(now);
            progressed |= self.run_relays(now);
            progressed |= self.run_answer(now);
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
                Action::Reflect => self.reflect(now),
                Action::Gathered { direct, relays } => self.gathered(now, direct, &relays),
                Action::Rung(rung) => self.out.push_back(TransportOutput::Rung(rung)),
            }
        }
        progressed
    }

    fn allocate(&mut self, now: Instant, transport: RelayTransport) {
        if let Some(relay) = self.relays.get(&transport)
            && relay.relayed_addr().is_some()
        {
            self.feed(now, Input::RelayAllocated(transport));
            return;
        }
        self.release(transport);
        let server = self.config.relays.iter().find(|r| r.transport == transport);
        match (server, &self.config.credentials) {
            (Some(server), Some(_)) => {
                self.connecting.insert(transport);
                self.out.push_back(TransportOutput::Connect {
                    transport,
                    server: server.addr,
                });
            }
            _ => self.feed(now, Input::RelayFailed(transport)),
        }
    }

    /// The socket [`TransportOutput::Connect`] asked for is open at `local`.
    pub fn relay_socket(&mut self, now: Instant, transport: RelayTransport, local: SocketAddr) {
        if !self.connecting.remove(&transport) {
            return;
        }
        let server = self.config.relays.iter().find(|r| r.transport == transport);
        let relay = match (server, &self.config.credentials) {
            (Some(server), Some(credentials)) => Relay::new(
                server.clone(),
                credentials,
                local,
                self.config.epoch,
                self.config.tls.clone(),
            )
            .ok(),
            _ => None,
        };
        match relay {
            Some(relay) => {
                self.relays.insert(transport, relay);
            }
            None => self.feed(now, Input::RelayFailed(transport)),
        }
        self.pump(now);
    }

    /// The socket [`TransportOutput::Connect`] asked for could not be opened.
    pub fn relay_socket_failed(&mut self, now: Instant, transport: RelayTransport) {
        if self.connecting.remove(&transport) {
            self.feed(now, Input::RelayFailed(transport));
            self.pump(now);
        }
    }

    fn release(&mut self, transport: RelayTransport) {
        self.reported.remove(&transport);
        self.connecting.remove(&transport);
        let Some(relay) = self.relays.remove(&transport) else {
            return;
        };
        if let Some(relayed) = relay.relayed_addr() {
            self.peer
                .remove_candidates(|kind, addr| kind == LocalKind::Relayed && addr == relayed);
        }
        self.out.push_back(TransportOutput::Close {
            net: if transport == RelayTransport::Udp {
                Net::Udp
            } else {
                Net::Tcp
            },
            local: relay.local_addr(),
            remote: relay.server().addr,
        });
    }

    fn gathered(&mut self, now: Instant, direct: bool, relays: &[RelayTransport]) {
        let mut wanted: Vec<(LocalKind, SocketAddr, SocketAddr)> = Vec::new();
        if direct {
            for addr in &self.config.sockets {
                wanted.push((LocalKind::Host, *addr, *addr));
            }
            for reflex in &self.reflexes {
                if let ReflexState::Mapped { addr, .. } = reflex.state() {
                    wanted.push((LocalKind::Reflexive, addr, reflex.local()));
                }
            }
        }
        for transport in relays {
            if let Some(relay) = self.relays.get(transport)
                && let Some(relayed) = relay.relayed_addr()
            {
                wanted.push((LocalKind::Relayed, relayed, relay.local_addr()));
            }
        }
        self.peer.remove_candidates(|kind, addr| {
            !wanted.iter().any(|(k, a, _)| *k == kind && *a == addr)
        });
        for (kind, addr, base) in wanted {
            let _ = match kind {
                LocalKind::Host => self.peer.add_host_candidate(addr),
                LocalKind::Reflexive => self.peer.add_reflexive_candidate(addr, base),
                LocalKind::Relayed => self.peer.add_relayed_candidate(addr, base),
            };
        }
        if let Ok(offer) = self.peer.offer() {
            // The next path the peer reports is the one this offer settles on.
            self.path = None;
            self.permit_remote(now);
            self.out.push_back(TransportOutput::Offer(offer));
        }
    }

    fn run_reflexes(&mut self, now: Instant) -> bool {
        let mut progressed = false;
        for reflex in &mut self.reflexes {
            while let Some(bytes) = reflex.poll_transmit(now) {
                progressed = true;
                self.out.push_back(TransportOutput::Send(Datagram {
                    net: Net::Udp,
                    from: reflex.local(),
                    to: reflex.server(),
                    bytes,
                }));
            }
        }
        let settled = self
            .reflexes
            .iter()
            .all(|r| r.state() != ReflexState::Pending);
        if settled && !self.reflex_reported {
            self.reflex_reported = true;
            progressed = true;
            let rtt = self.reflexes.iter().find_map(|r| match r.state() {
                ReflexState::Mapped { rtt, .. } => Some(rtt),
                _ => None,
            });
            if let Some(rtt) = rtt {
                self.feed(now, Input::RoundTrip(rtt));
            }
            self.feed(now, Input::Reflexive);
        }
        progressed
    }

    /// The host answers once its reflexive address is known, or the wait ends.
    fn run_answer(&mut self, now: Instant) -> bool {
        let Some((_, deadline)) = &self.pending_offer else {
            return false;
        };
        let settled = self
            .reflexes
            .iter()
            .all(|r| r.state() != ReflexState::Pending);
        if !settled && now < *deadline {
            return false;
        }
        let Some((offer, _)) = self.pending_offer.take() else {
            return false;
        };
        for reflex in &self.reflexes {
            if let ReflexState::Mapped { addr, .. } = reflex.state() {
                let _ = self.peer.add_reflexive_candidate(addr, reflex.local());
            }
        }
        if let Ok(answer) = self.peer.accept_offer(&offer) {
            self.path = None;
            self.out.push_back(TransportOutput::Answer(answer));
        }
        true
    }

    fn run_relays(&mut self, now: Instant) -> bool {
        let mut progressed = false;
        let transports: Vec<RelayTransport> = self.relays.keys().copied().collect();
        for transport in transports {
            let Some(relay) = self.relays.get_mut(&transport) else {
                continue;
            };
            relay.poll_timeout(now);
            let net = if transport == RelayTransport::Udp {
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
            let state = relay.state();
            if let Some(relayed) = relayed {
                for (peer, bytes) in received {
                    progressed = true;
                    if self.peer.receive(now, peer, relayed, &bytes).is_ok() {
                        self.heard(now, Rung::Relayed(transport));
                    }
                }
            }
            if self.reported.get(&transport) == Some(&state) {
                continue;
            }
            self.reported.insert(transport, state);
            progressed = true;
            match state {
                RelayState::Allocated(_) => {
                    if let Some(relay) = self.relays.get_mut(&transport) {
                        for ip in &self.remote {
                            relay.permit(now, *ip);
                        }
                    }
                    self.feed(now, Input::RelayAllocated(transport));
                }
                RelayState::Failed => {
                    self.release(transport);
                    self.feed(now, Input::RelayFailed(transport));
                }
                RelayState::Lost => {
                    self.release(transport);
                    self.feed(now, Input::RelayLost(transport));
                }
                RelayState::Allocating => {}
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
                PeerOutput::Event(PeerEvent::Stats { loss_permille, rtt }) => {
                    progressed = true;
                    if let Some(rtt) = rtt {
                        self.feed(now, Input::RoundTrip(rtt));
                    }
                    if let Some(loss_permille) = loss_permille {
                        self.feed(
                            now,
                            Input::Quality {
                                kbps: None,
                                loss_permille,
                            },
                        );
                    }
                }
                PeerOutput::Event(event) => {
                    progressed = true;
                    self.out.push_back(TransportOutput::Event(event));
                }
            }
        }
    }

    fn transmit(&mut self, now: Instant, from: SocketAddr, to: SocketAddr, bytes: Vec<u8>) {
        let via = self
            .relays
            .iter()
            .find(|(_, r)| r.relayed_addr() == Some(from))
            .map(|(t, _)| *t);
        // DTLS, SRTP, and SCTP bytes (not STUN checks) show the pair ICE selected.
        if self.peer.is_connected() && bytes.first().is_some_and(|b| *b >= 20) {
            let rung = match via {
                Some(t) => Some(Rung::Relayed(t)),
                None if self.remote_relayed.contains(&to) => None,
                None => Some(Rung::Direct),
            };
            if let Some(rung) = rung
                && self.path != Some(rung)
            {
                self.path = Some(rung);
                self.feed(now, Input::Connected(rung));
            }
        }
        let Some(transport) = via else {
            self.out.push_back(TransportOutput::Send(Datagram {
                net: Net::Udp,
                from,
                to,
                bytes,
            }));
            return;
        };
        let Some(relay) = self.relays.get_mut(&transport) else {
            return;
        };
        let net = if transport == RelayTransport::Udp {
            Net::Udp
        } else {
            Net::Tcp
        };
        // A pending permission drops the datagram; ICE and DTLS retransmit.
        if let Ok(Some(wire)) = relay.send_to(now, to, &bytes) {
            self.out.push_back(TransportOutput::Send(Datagram {
                net,
                from: relay.local_addr(),
                to: relay.server().addr,
                bytes: wire,
            }));
        }
        while let Some(wire) = relay.poll_transmit(now) {
            self.out.push_back(TransportOutput::Send(Datagram {
                net,
                from: relay.local_addr(),
                to: relay.server().addr,
                bytes: wire,
            }));
        }
    }
}

fn candidates(sdp: &Sdp) -> Vec<Candidate> {
    sdp.0
        .lines()
        .filter_map(|line| line.trim_end().strip_prefix("a="))
        .filter(|line| line.starts_with("candidate:"))
        .filter_map(|line| Candidate::from_sdp_string(line).ok())
        .collect()
}

/// An address a remote candidate may not name: the checks it starts would go to
/// this device's own loopback, to every device on a link, or nowhere.
pub fn refused_candidate_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_link_local()
                || v4.is_broadcast()
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.is_unicast_link_local()
                || v6.to_ipv4_mapped().is_some()
        }
    }
}

/// The session description without the candidates [`refused_candidate_ip`] refuses
/// and without candidate lines that do not parse.
pub fn usable_candidates(sdp: &Sdp) -> Sdp {
    let mut out = String::with_capacity(sdp.0.len());
    for line in sdp.0.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        let refused = body
            .strip_prefix("a=")
            .filter(|l| l.starts_with("candidate:"))
            .is_some_and(|l| {
                Candidate::from_sdp_string(l).map_or(true, |c| refused_candidate_ip(c.addr().ip()))
            });
        if !refused {
            out.push_str(line);
        }
    }
    Sdp(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_on_loopback_link_local_and_multicast_are_dropped() {
        let sdp = Sdp(concat!(
            "v=0\r\n",
            "a=candidate:1 1 udp 2130706175 127.0.0.1 5000 typ host\r\n",
            "a=candidate:2 1 udp 2130706175 169.254.10.1 5000 typ host\r\n",
            "a=candidate:3 1 udp 2130706175 224.0.0.1 5000 typ host\r\n",
            "a=candidate:4 1 udp 2130706175 ::1 5000 typ host\r\n",
            "a=candidate:5 1 udp 2130706175 fe80::1 5000 typ host\r\n",
            "a=candidate:6 1 udp 2130706175 192.168.1.20 5000 typ host\r\n",
            "a=candidate:7 1 udp 1694498815 198.51.100.7 61000 typ srflx raddr 0.0.0.0 rport 0\r\n",
            "a=end-of-candidates\r\n",
        )
        .into());
        let kept = usable_candidates(&sdp);
        let addrs: Vec<String> = candidates(&kept)
            .iter()
            .map(|c| c.addr().ip().to_string())
            .collect();
        assert_eq!(addrs, ["192.168.1.20", "198.51.100.7"]);
        assert!(kept.0.starts_with("v=0\r\n") && kept.0.ends_with("a=end-of-candidates\r\n"));
    }

    #[test]
    fn candidate_lines_that_do_not_parse_are_dropped() {
        let sdp = Sdp(concat!(
            "v=0\r\n",
            "a=candidate:1 1 udp 2130706175 not-an-address 5000 typ host\r\n",
            "a=candidate:2 1 udp\r\n",
            "a=candidate:\r\n",
            "a=candidate:3 1 udp 2130706175 192.168.1.20 5000 typ host\r\n",
            "a=end-of-candidates\r\n",
        )
        .into());
        let kept = usable_candidates(&sdp);
        assert_eq!(
            kept.0,
            "v=0\r\na=candidate:3 1 udp 2130706175 192.168.1.20 5000 typ host\r\na=end-of-candidates\r\n"
        );
    }
}
