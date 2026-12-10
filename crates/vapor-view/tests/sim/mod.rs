// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A seeded network in virtual time, with a loopback TURN server.
//!
//! Packets wait in one queue ordered by delivery time. UDP may be delayed, jittered,
//! reordered, or lost by the seeded model; TCP segments arrive in order and are never
//! lost. Each device may sit behind a NAT: one that keeps one public port per local
//! socket (endpoint-independent mapping) or one per local socket and destination
//! (symmetric). Both filter inbound packets to the exact addresses the mapping sent
//! to, and nothing outside a private network reaches a private address, the TURN
//! server included. A firewall on the viewer's side can refuse UDP or TCP to some
//! ports, and a cut can drop UDP between the two devices at any time. No socket is
//! opened and no clock is read: time starts at a fixed instant and moves only by the
//! queue.

#![allow(dead_code)]

use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use sha2::Digest;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use turn_server_proto::api::{TurnServerApi, TurnServerPollRet};
use turn_server_proto::server::TurnServer;
use turn_server_proto::stun::Instant as TurnInstant;
use turn_server_proto::stun::agent::Transmit;
use turn_server_proto::stun::types::TransportType;
use turn_server_proto::stun::types::attribute::{Userhash, Username};
use turn_server_proto::stun::types::message::Message;
use turn_server_rustls::RustlsTurnServer;
use vapor_view::turn::{RelayCredentials, RelayServer, RelayTransport, Secret};

pub const HOST_IP: [u8; 4] = [10, 1, 0, 2];
pub const VIEWER_IP: [u8; 4] = [10, 2, 0, 2];
pub const REALM: &str = "vapor.test";
pub const HOST_PUBLIC: [u8; 4] = [198, 51, 100, 10];
pub const VIEWER_PUBLIC: [u8; 4] = [198, 51, 100, 20];
pub const TURN_IP: [u8; 4] = [203, 0, 113, 1];
pub const TURN_USER: &str = "1700000000:viewer";
pub const TURN_PASSWORD: &str = "loopback-test-credential";
pub const TURN_NAME: &str = "turn.test";

pub fn addr(ip: [u8; 4], port: u16) -> SocketAddr {
    SocketAddr::from((ip, port))
}

/// One fixed origin for virtual time, shared by every test in the binary.
pub fn origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Wire {
    Udp,
    Tcp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub bytes: Vec<u8>,
    pub from: SocketAddr,
    pub to: SocketAddr,
    pub wire: Wire,
}

/// The seeded link model for UDP.
#[derive(Debug, Clone, Copy)]
pub struct Link {
    /// One-way delay.
    pub delay: Duration,
    /// Extra delay drawn uniformly from zero to this.
    pub jitter: Duration,
    pub loss: f64,
    /// Chance a datagram is held back by a further `delay`, so later ones pass it.
    pub reorder: f64,
}

impl Link {
    pub fn clean(delay_ms: u64) -> Self {
        Self {
            delay: Duration::from_millis(delay_ms),
            jitter: Duration::ZERO,
            loss: 0.0,
            reorder: 0.0,
        }
    }

    pub fn with_delay_us(mut self, us: u64) -> Self {
        self.delay = Duration::from_micros(us);
        self
    }
}

/// What the viewer's network lets through, and whether the devices can reach each
/// other over UDP at all.
#[derive(Debug, Clone, Default)]
pub struct Firewall {
    pub block_udp: bool,
    /// When set, TCP from the viewer reaches only these ports.
    pub tcp_ports: Option<Vec<u16>>,
    /// Drop UDP between the two devices, as when a path drops mid-view.
    pub no_direct: bool,
}

/// How a NAT maps a local socket to a public port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NatKind {
    /// One public port per local socket, whatever the destination.
    EndpointIndependent,
    /// One public port per local socket and destination.
    Symmetric,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    Host,
    Viewer,
}

struct NatTable {
    kind: NatKind,
    public: IpAddr,
    out: HashMap<(Wire, SocketAddr, Option<SocketAddr>), u16>,
    /// Public port to the local socket and the remote addresses it sent to.
    inbound: HashMap<(Wire, u16), (SocketAddr, HashSet<SocketAddr>)>,
    next_port: u16,
}

impl NatTable {
    fn new(kind: NatKind, public: [u8; 4]) -> Self {
        Self {
            kind,
            public: IpAddr::from(public),
            out: HashMap::new(),
            inbound: HashMap::new(),
            next_port: 40000,
        }
    }

    fn outbound(&mut self, wire: Wire, from: SocketAddr, to: SocketAddr) -> SocketAddr {
        let key = match self.kind {
            NatKind::EndpointIndependent => (wire, from, None),
            NatKind::Symmetric => (wire, from, Some(to)),
        };
        let next = &mut self.next_port;
        let port = *self.out.entry(key).or_insert_with(|| {
            *next += 1;
            *next
        });
        self.inbound
            .entry((wire, port))
            .or_insert_with(|| (from, HashSet::new()))
            .1
            .insert(to);
        SocketAddr::new(self.public, port)
    }

    fn inbound(&self, wire: Wire, from: SocketAddr, to: SocketAddr) -> Option<SocketAddr> {
        let (local, allowed) = self.inbound.get(&(wire, to.port()))?;
        allowed.contains(&from).then_some(*local)
    }
}

pub struct Network {
    pub now: Instant,
    rng: ChaCha8Rng,
    pub link: Link,
    pub firewall: Firewall,
    nats: HashMap<Side, NatTable>,
    queue: BTreeMap<(Instant, u64), Packet>,
    counter: u64,
    tcp_tail: HashMap<(SocketAddr, SocketAddr), Instant>,
    /// Packets refused by a NAT or the firewall, or lost by the link.
    pub dropped: u64,
    /// Packets the link lost, a subset of `dropped`.
    pub lost: u64,
}

impl Network {
    pub fn new(seed: u64, link: Link, firewall: Firewall) -> Self {
        Self {
            now: origin(),
            rng: ChaCha8Rng::seed_from_u64(seed),
            link,
            firewall,
            nats: HashMap::new(),
            queue: BTreeMap::new(),
            counter: 0,
            tcp_tail: HashMap::new(),
            dropped: 0,
            lost: 0,
        }
    }

    /// Put `side` behind a NAT of `kind`.
    pub fn behind(&mut self, side: Side, kind: NatKind) {
        let public = match side {
            Side::Host => HOST_PUBLIC,
            Side::Viewer => VIEWER_PUBLIC,
        };
        self.nats.insert(side, NatTable::new(kind, public));
    }

    fn private_side(ip: IpAddr) -> Option<Side> {
        if ip == IpAddr::from(HOST_IP) {
            Some(Side::Host)
        } else if ip == IpAddr::from(VIEWER_IP) {
            Some(Side::Viewer)
        } else {
            None
        }
    }

    fn side(&self, ip: IpAddr) -> Option<Side> {
        Self::private_side(ip).or_else(|| {
            self.nats
                .iter()
                .find(|(_, t)| t.public == ip)
                .map(|(side, _)| *side)
        })
    }

    /// The viewer's firewall, on the viewer's own addresses.
    fn viewer_allows(&self, p: &Packet) -> bool {
        let viewer = |a: SocketAddr| a.ip() == IpAddr::from(VIEWER_IP);
        if !viewer(p.from) && !viewer(p.to) {
            return true;
        }
        let fw = &self.firewall;
        match p.wire {
            Wire::Udp => !fw.block_udp,
            Wire::Tcp => {
                let server_port = if viewer(p.from) {
                    p.to.port()
                } else {
                    p.from.port()
                };
                fw.tcp_ports
                    .as_ref()
                    .is_none_or(|ports| ports.contains(&server_port))
            }
        }
    }

    /// Translate and filter `p` as the NATs and firewalls on its way would.
    fn route(&mut self, mut p: Packet) -> Option<Packet> {
        if !self.viewer_allows(&p) {
            return None;
        }
        let from_side = Self::private_side(p.from.ip());
        if let Some(side) = from_side
            && let Some(table) = self.nats.get_mut(&side)
        {
            p.from = table.outbound(p.wire, p.from, p.to);
        }
        let to_side = self.side(p.to.ip());
        if let Some(side) = to_side
            && let Some(table) = self.nats.get(&side)
        {
            if p.to.ip() == table.public {
                p.to = table.inbound(p.wire, p.from, p.to)?;
            } else {
                // A private address behind a NAT: unroutable from outside.
                return None;
            }
        }
        if !self.viewer_allows(&p) {
            return None;
        }
        let across = matches!(
            (from_side, to_side),
            (Some(Side::Host), Some(Side::Viewer)) | (Some(Side::Viewer), Some(Side::Host))
        );
        if self.firewall.no_direct && across && p.wire == Wire::Udp {
            return None;
        }
        Some(p)
    }

    pub fn send(&mut self, p: Packet) {
        let Some(p) = self.route(p) else {
            self.dropped += 1;
            return;
        };
        let link = self.link;
        let at = match p.wire {
            Wire::Udp => {
                if self.rng.random_bool(link.loss) {
                    self.dropped += 1;
                    self.lost += 1;
                    return;
                }
                let jitter = if link.jitter.is_zero() {
                    Duration::ZERO
                } else {
                    Duration::from_nanos(self.rng.random_range(0..link.jitter.as_nanos() as u64))
                };
                let hold = if self.rng.random_bool(link.reorder) {
                    link.delay
                } else {
                    Duration::ZERO
                };
                self.now + link.delay + jitter + hold
            }
            Wire::Tcp => {
                // A stream keeps its order: never earlier than its previous segment.
                let key = (p.from, p.to);
                let at = (self.now + link.delay)
                    .max(self.tcp_tail.get(&key).copied().unwrap_or(self.now));
                self.tcp_tail.insert(key, at);
                at
            }
        };
        self.counter += 1;
        self.queue.insert((at, self.counter), p);
    }

    pub fn next_delivery(&self) -> Option<Instant> {
        self.queue.keys().next().map(|(at, _)| *at)
    }

    /// Take every packet due at or before the current time.
    pub fn due(&mut self) -> Vec<Packet> {
        let mut out = Vec::new();
        while let Some(entry) = self.queue.first_entry() {
            if entry.key().0 > self.now {
                break;
            }
            out.push(entry.remove());
        }
        out
    }
}

pub fn credentials() -> RelayCredentials {
    RelayCredentials {
        username: TURN_USER.into(),
        credential: Secret::new(TURN_PASSWORD.into()),
    }
}

/// The three TURN servers a viewer may use, at Cloudflare's ports.
pub fn relay_servers() -> Vec<RelayServer> {
    vec![
        RelayServer {
            transport: RelayTransport::Udp,
            addr: addr(TURN_IP, 3478),
            name: TURN_NAME.into(),
        },
        RelayServer {
            transport: RelayTransport::Tcp,
            addr: addr(TURN_IP, 3478),
            name: TURN_NAME.into(),
        },
        RelayServer {
            transport: RelayTransport::Tls,
            addr: addr(TURN_IP, 443),
            name: TURN_NAME.into(),
        },
    ]
}

pub fn ring() -> Arc<rustls::crypto::CryptoProvider> {
    // The workspace's one TLS provider, as the daemon and the app core use it.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    Arc::new(provider)
}

/// A client configuration that trusts only the loopback test authority.
pub fn tls_client() -> Arc<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(rustls_pki_types::CertificateDer::from(
            include_bytes!("../fixtures/turn-test-ca.der").to_vec(),
        ))
        .unwrap();
    Arc::new(
        rustls::ClientConfig::builder_with_provider(ring())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

pub fn tls_server() -> Arc<rustls::ServerConfig> {
    let cert = rustls_pki_types::CertificateDer::from(
        include_bytes!("../fixtures/turn-test-leaf.der").to_vec(),
    );
    let key = rustls_pki_types::PrivateKeyDer::Pkcs8(
        include_bytes!("../fixtures/turn-test-leaf.key.der")
            .to_vec()
            .into(),
    );
    Arc::new(
        rustls::ServerConfig::builder_with_provider(ring())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap(),
    )
}

fn turn_time(now: Instant) -> TurnInstant {
    TurnInstant::from_nanos(now.saturating_duration_since(origin()).as_nanos() as i64)
}

fn std_time(at: TurnInstant) -> Instant {
    origin() + at.saturating_duration_since(TurnInstant::from_nanos(0))
}

enum Server {
    Udp(TurnServer),
    Tcp(TurnServer),
    Tls(RustlsTurnServer),
}

macro_rules! each {
    ($server:expr, $s:ident => $body:expr) => {
        match $server {
            Server::Udp($s) => $body,
            Server::Tcp($s) => $body,
            Server::Tls($s) => $body,
        }
    };
}

/// The loopback TURN stand-in: UDP and TCP on 3478, TLS on 443, relayed UDP ports
/// from 49152. It records every byte it receives, for checks that relayed media is
/// encrypted.
pub struct TurnStandIn {
    servers: Vec<Server>,
    relay_owner: HashMap<SocketAddr, usize>,
    next_port: u16,
    pub seen: Vec<u8>,
    /// Drop peer traffic to allocated UDP relay ports while allowing allocation.
    pub block_udp_relay_path: bool,
    pub blocked_udp_relay_packets: u64,
    pub relayed_packets: u64,
    pub relayed_bytes: u64,
    /// Usernames whose credentials have expired: their requests over UDP go
    /// unanswered, as a TURN service refuses an expired time-limited credential.
    pub expired: HashSet<String>,
    pub refused: u64,
}

impl Default for TurnStandIn {
    fn default() -> Self {
        Self::new()
    }
}

impl TurnStandIn {
    pub fn new() -> Self {
        let realm = String::from(REALM);
        let mut udp = TurnServer::new(TransportType::Udp, addr(TURN_IP, 3478), realm.clone());
        let mut tcp = TurnServer::new(TransportType::Tcp, addr(TURN_IP, 3478), realm.clone());
        let mut tls = RustlsTurnServer::new(addr(TURN_IP, 443), realm, tls_server());
        udp.add_user(TURN_USER.into(), TURN_PASSWORD.into());
        tcp.add_user(TURN_USER.into(), TURN_PASSWORD.into());
        tls.add_user(TURN_USER.into(), TURN_PASSWORD.into());
        Self {
            servers: vec![Server::Udp(udp), Server::Tcp(tcp), Server::Tls(tls)],
            relay_owner: HashMap::new(),
            next_port: 49152,
            seen: Vec::new(),
            block_udp_relay_path: false,
            blocked_udp_relay_packets: 0,
            relayed_packets: 0,
            relayed_bytes: 0,
            expired: HashSet::new(),
            refused: 0,
        }
    }

    pub fn add_user(&mut self, username: &str, password: &str) {
        for server in &mut self.servers {
            each!(server, s => s.add_user(username.into(), password.into()));
        }
    }

    fn sent_with_expired_credentials(&self, p: &Packet) -> bool {
        if self.expired.is_empty() || p.wire != Wire::Udp {
            return false;
        }
        let Ok(message) = Message::from_bytes(&p.bytes) else {
            return false;
        };
        if let Ok(user) = message.attribute::<Username>() {
            return self.expired.contains(user.username());
        }
        // RFC 8489 clients send SHA-256(username ":" realm) in USERHASH instead.
        let Ok(hash) = message.attribute::<Userhash>() else {
            return false;
        };
        self.expired.iter().any(|user| {
            let digest = sha2::Sha256::digest(format!("{user}:{REALM}").as_bytes());
            hash.hash()[..] == digest[..]
        })
    }

    pub fn ip() -> IpAddr {
        IpAddr::from(TURN_IP)
    }

    fn server_for(&self, p: &Packet) -> Option<usize> {
        if let Some(owner) = self.relay_owner.get(&p.to) {
            return (p.wire == Wire::Udp).then_some(*owner);
        }
        match (p.wire, p.to.port()) {
            (Wire::Udp, 3478) => Some(0),
            (Wire::Tcp, 3478) => Some(1),
            (Wire::Tcp, 443) => Some(2),
            _ => None,
        }
    }

    /// Take one packet addressed to the stand-in; return what it sends.
    pub fn handle(&mut self, now: Instant, p: Packet) -> Vec<Packet> {
        self.seen.extend_from_slice(&p.bytes);
        let Some(index) = self.server_for(&p) else {
            return Vec::new();
        };
        if !self.relay_owner.contains_key(&p.to) && self.sent_with_expired_credentials(&p) {
            self.refused += 1;
            return Vec::new();
        }
        if self.relay_owner.contains_key(&p.to) {
            if self.block_udp_relay_path && matches!(self.servers[index], Server::Udp(_)) {
                self.blocked_udp_relay_packets += 1;
                return Vec::new();
            }
            self.relayed_packets += 1;
            self.relayed_bytes += p.bytes.len() as u64;
        }
        let transport = if p.wire == Wire::Udp {
            TransportType::Udp
        } else {
            TransportType::Tcp
        };
        let at = turn_time(now);
        let transmit = Transmit::new(p.bytes.as_slice(), transport, p.from, p.to);
        let reply = each!(&mut self.servers[index], s => s.recv(transmit, at).map(|t| t.build()));
        let mut out: Vec<Packet> = reply
            .into_iter()
            .map(to_packet)
            .map(|mut reply| {
                // turn-server-proto 0.8.0 addresses its BINDING response to the
                // server's own address; it belongs to the requester.
                if reply.to == p.to {
                    reply.to = p.from;
                }
                reply
            })
            .collect();
        out.extend(self.drive(now));
        out
    }

    fn allocate(
        &mut self,
        index: usize,
        ret: TurnServerPollRet,
        at: TurnInstant,
    ) -> Option<TurnInstant> {
        match ret {
            TurnServerPollRet::AllocateSocket {
                transport,
                listen_addr,
                client_addr,
                allocation_transport,
                family,
            } => {
                let relayed = addr(TURN_IP, self.next_port);
                self.next_port += 1;
                self.relay_owner.insert(relayed, index);
                each!(&mut self.servers[index], s => s.allocated_socket(
                    transport, listen_addr, client_addr, allocation_transport, family, Ok(relayed), at,
                ));
                Some(at)
            }
            TurnServerPollRet::WaitUntil(until) => Some(until),
            _ => None,
        }
    }

    /// Advance the servers' timers and collect what they send.
    pub fn drive(&mut self, now: Instant) -> Vec<Packet> {
        let at = turn_time(now);
        let mut out = Vec::new();
        for index in 0..self.servers.len() {
            loop {
                let ret = each!(&mut self.servers[index], s => s.poll(at));
                let allocating = matches!(ret, TurnServerPollRet::AllocateSocket { .. });
                self.allocate(index, ret, at);
                if !allocating {
                    break;
                }
            }
            while let Some(t) = each!(&mut self.servers[index], s => s.poll_transmit(at)) {
                out.push(to_packet(t));
            }
        }
        out
    }

    /// When the servers next need [`TurnStandIn::drive`].
    pub fn poll_timeout(&mut self, now: Instant) -> Option<Instant> {
        let at = turn_time(now);
        let mut next: Option<Instant> = None;
        for index in 0..self.servers.len() {
            let ret = each!(&mut self.servers[index], s => s.poll(at));
            if let Some(until) = self.allocate(index, ret, at) {
                let until = std_time(until);
                next = Some(next.map_or(until, |n| n.min(until)));
            }
        }
        next
    }
}

fn to_packet(t: Transmit<Vec<u8>>) -> Packet {
    Packet {
        wire: if t.transport == TransportType::Udp {
            Wire::Udp
        } else {
            Wire::Tcp
        },
        from: t.from,
        to: t.to,
        bytes: t.data,
    }
}

/// Seeded bytes that never contain an H.264 start code.
pub fn payload(rng: &mut ChaCha8Rng, len: usize) -> Vec<u8> {
    (0..len).map(|_| rng.random_range(0x10u8..=0xff)).collect()
}
