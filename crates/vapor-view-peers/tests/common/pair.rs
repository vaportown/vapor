// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A host and a viewer joined by the seeded network, for the peer tests and the
//! loopback measurement.

#![allow(dead_code)]

use crate::sim::{self, Firewall, Link, NatKind, Network, Packet, Side, TurnStandIn, Wire, addr};
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use str0m::crypto::CryptoProvider;
use vapor_view::ladder::{LadderConfig, Policy, Rung};
use vapor_view::peer::{PeerEvent, Role};
use vapor_view::transport::{Datagram, Net, TransportConfig, TransportOutput, ViewTransport};

pub const HOST_SOCKET: SocketAddr = SocketAddr::new(
    std::net::IpAddr::V4(std::net::Ipv4Addr::new(10, 1, 0, 2)),
    4000,
);
pub const VIEWER_SOCKET: SocketAddr = SocketAddr::new(
    std::net::IpAddr::V4(std::net::Ipv4Addr::new(10, 2, 0, 2)),
    5000,
);

/// The provider the apps ship on Apple platforms; elsewhere, the test-only one.
#[cfg(target_vendor = "apple")]
pub fn crypto() -> Arc<CryptoProvider> {
    vapor_view::peer::apple_crypto()
}

#[cfg(not(target_vendor = "apple"))]
pub fn crypto() -> Arc<CryptoProvider> {
    Arc::new(str0m_rust_crypto::default_provider())
}

/// Where each device sits.
#[derive(Debug, Clone, Copy, Default)]
pub struct Topology {
    pub host_nat: Option<NatKind>,
    pub viewer_nat: Option<NatKind>,
}

/// A host and a viewer joined by a seeded network and the loopback TURN stand-in.
pub struct Pair {
    pub net: Network,
    pub turn: TurnStandIn,
    pub host: ViewTransport,
    pub viewer: ViewTransport,
    pub rungs: Vec<Rung>,
    pub offers: usize,
    pub host_connected: bool,
    pub viewer_connected: bool,
    pub channel_open: bool,
    pub viewer_channel_open: bool,
    /// Frames the viewer received, with the virtual time each arrived.
    pub frames: Vec<(Instant, Vec<u8>)>,
    pub to_host: Vec<u8>,
    pub to_viewer: Vec<u8>,
    /// Frames waiting for their send time: (when, keyframe, bytes).
    pub schedule: VecDeque<(Instant, bool, Vec<u8>)>,
    /// When each scheduled frame was handed to the host.
    pub sent_at: Vec<Instant>,
    /// Advance virtual time by the wall-clock time each call into the stack takes.
    pub charge_cpu: bool,
    /// Wall-clock time spent in the two transports while `charge_cpu` is set.
    pub charged: Duration,
    /// The next local port for a viewer's TURN socket.
    next_port: u16,
}

impl Pair {
    pub fn new(seed: u64, link: Link, firewall: Firewall, policy: Policy) -> Self {
        Self::with(seed, link, firewall, policy, Topology::default())
    }

    pub fn with(
        seed: u64,
        link: Link,
        firewall: Firewall,
        policy: Policy,
        topology: Topology,
    ) -> Self {
        let mut net = Network::new(seed, link, firewall);
        if let Some(kind) = topology.host_nat {
            net.behind(Side::Host, kind);
        }
        if let Some(kind) = topology.viewer_nat {
            net.behind(Side::Viewer, kind);
        }
        let now = net.now;
        let stun = Some(addr(sim::TURN_IP, 3478));
        let host = ViewTransport::host(
            TransportConfig {
                role: Role::Host,
                epoch: sim::origin(),
                crypto: crypto(),
                sockets: vec![HOST_SOCKET],
                stun,
                relays: Vec::new(),
                credentials: None,
                tls: None,
                policy: Policy::Any,
                ladder: LadderConfig::default(),
                seed,
            },
            now,
        )
        .unwrap();
        let viewer = ViewTransport::viewer(
            TransportConfig {
                role: Role::Viewer,
                epoch: sim::origin(),
                crypto: crypto(),
                sockets: vec![VIEWER_SOCKET],
                stun,
                relays: sim::relay_servers(),
                credentials: Some(sim::credentials()),
                tls: Some(sim::tls_client()),
                policy,
                ladder: LadderConfig::default(),
                seed,
            },
            now,
        );
        Self {
            net,
            turn: TurnStandIn::new(),
            host,
            viewer,
            rungs: Vec::new(),
            offers: 0,
            host_connected: false,
            viewer_connected: false,
            channel_open: false,
            viewer_channel_open: false,
            frames: Vec::new(),
            to_host: Vec::new(),
            to_viewer: Vec::new(),
            schedule: VecDeque::new(),
            sent_at: Vec::new(),
            charge_cpu: false,
            charged: Duration::ZERO,
            next_port: 5001,
        }
    }

    fn charge(&mut self, started: Instant) {
        if self.charge_cpu {
            let spent = started.elapsed();
            self.charged += spent;
            self.net.now += spent;
        }
    }

    fn flush(&mut self) {
        loop {
            let mut any = false;
            while let Some(out) = self.viewer.poll_output() {
                any = true;
                match out {
                    TransportOutput::Send(d) => self.net.send(packet(d)),
                    TransportOutput::Offer(offer) => {
                        // Signalling travels out of band here; its own tests cover it.
                        self.offers += 1;
                        let now = self.net.now;
                        self.host.accept_offer(now, &offer).unwrap();
                    }
                    TransportOutput::Rung(rung) => self.rungs.push(rung),
                    TransportOutput::Connect { transport, .. } => {
                        let local = addr(sim::VIEWER_IP, self.next_port);
                        self.next_port += 1;
                        let now = self.net.now;
                        self.viewer.relay_socket(now, transport, local);
                    }
                    TransportOutput::Event(event) => match event {
                        PeerEvent::Connected => self.viewer_connected = true,
                        PeerEvent::ChannelOpen => self.viewer_channel_open = true,
                        PeerEvent::Frame { bytes, .. } => self.frames.push((self.net.now, bytes)),
                        PeerEvent::Data(bytes) => self.to_viewer.extend_from_slice(&bytes),
                        _ => {}
                    },
                    TransportOutput::Close { .. } | TransportOutput::Answer(_) => {}
                }
            }
            while let Some(out) = self.host.poll_output() {
                any = true;
                match out {
                    TransportOutput::Send(d) => self.net.send(packet(d)),
                    TransportOutput::Answer(answer) => {
                        let now = self.net.now;
                        self.viewer.accept_answer(now, &answer).unwrap();
                    }
                    TransportOutput::Event(PeerEvent::Connected) => self.host_connected = true,
                    TransportOutput::Event(PeerEvent::ChannelOpen) => self.channel_open = true,
                    TransportOutput::Event(PeerEvent::Data(bytes)) => {
                        self.to_host.extend_from_slice(&bytes)
                    }
                    _ => {}
                }
            }
            if !any {
                return;
            }
        }
    }

    /// Run until `done` holds or `limit` of virtual time passes. Returns `done`.
    pub fn run_until(&mut self, limit: Duration, mut done: impl FnMut(&Pair) -> bool) -> bool {
        let end = self.net.now + limit;
        loop {
            self.flush();
            if done(self) {
                return true;
            }
            let now = self.net.now;
            if self.net.next_delivery().is_some_and(|at| at <= now) {
                // Packets sent during the last step are due now: a link with no delay
                // delivers them without moving time.
                self.step();
                continue;
            }
            let mut next = self.net.next_delivery().unwrap_or(end);
            next = next
                .min(self.host.poll_timeout(now))
                .min(self.viewer.poll_timeout(now));
            if let Some(at) = self.turn.poll_timeout(now) {
                next = next.min(at);
            }
            if let Some((at, _, _)) = self.schedule.front() {
                next = next.min(*at);
            }
            let next = next.max(now + Duration::from_micros(50));
            if next > end {
                self.net.now = end;
                return done(self);
            }
            self.net.now = next;
            self.step();
        }
    }

    fn step(&mut self) {
        while self
            .schedule
            .front()
            .is_some_and(|(at, _, _)| *at <= self.net.now)
        {
            let (_, _, bytes) = self.schedule.pop_front().unwrap();
            let started = Instant::now();
            self.sent_at.push(self.net.now);
            self.host.send_frame(self.net.now, &bytes).unwrap();
            self.charge(started);
        }
        for p in self.net.due() {
            let now = self.net.now;
            if p.to.ip() == TurnStandIn::ip() {
                for out in self.turn.handle(now, p) {
                    self.net.send(out);
                }
                self.flush();
                continue;
            }
            let started = Instant::now();
            if p.to.ip() == HOST_SOCKET.ip() {
                let _ = self.host.handle_datagram(now, datagram(p));
            } else {
                let _ = self.viewer.handle_datagram(now, datagram(p));
            }
            self.charge(started);
            self.flush();
        }
        let now = self.net.now;
        let started = Instant::now();
        let _ = self.host.handle_timeout(now);
        let _ = self.viewer.handle_timeout(now);
        self.charge(started);
        for out in self.turn.drive(now) {
            self.net.send(out);
        }
    }

    pub fn connect(&mut self) -> bool {
        self.run_until(Duration::from_secs(15), |p| {
            p.host_connected
                && p.viewer_connected
                && p.channel_open
                && p.viewer_channel_open
                && p.rungs.last().is_some_and(|r| *r != Rung::Stills)
        })
    }

    /// Queue `count` frames of seeded sizes at `fps`, the first a keyframe.
    pub fn schedule_frames(
        &mut self,
        seed: u64,
        count: usize,
        fps: u32,
        sizes: std::ops::Range<usize>,
    ) -> Vec<u8> {
        let mut rng = ChaCha8Rng::seed_from_u64(seed);
        let mut all = Vec::new();
        let start = self.net.now;
        for i in 0..count {
            let keyframe = i == 0;
            let mut unit = vec![0, 0, 0, 1, if keyframe { 0x65 } else { 0x41 }];
            let len = rng.random_range(sizes.clone());
            unit.extend(sim::payload(&mut rng, len));
            all.extend_from_slice(&unit);
            let at = start + Duration::from_secs(1) * i as u32 / fps;
            self.schedule.push_back((at, keyframe, unit));
        }
        all
    }
}

fn packet(d: Datagram) -> Packet {
    Packet {
        wire: if d.net == Net::Udp {
            Wire::Udp
        } else {
            Wire::Tcp
        },
        from: d.from,
        to: d.to,
        bytes: d.bytes,
    }
}

fn datagram(p: Packet) -> Datagram {
    Datagram {
        net: if p.wire == Wire::Udp {
            Net::Udp
        } else {
            Net::Tcp
        },
        from: p.from,
        to: p.to,
        bytes: p.bytes,
    }
}
