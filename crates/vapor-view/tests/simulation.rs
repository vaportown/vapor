// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Seeded simulations of a view's transport and signalling, and the wire fixtures.

mod sim;

use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};
use sim::{Firewall, Link, Network, Packet, TurnStandIn, Wire, addr};
use std::path::Path;
use std::time::Duration;
use vapor_view::turn::{Relay, RelayError, RelayServer, RelayState, RelayTransport, Secret};
use vapor_view::wire::*;

// ---- Wire fixtures --------------------------------------------------------------

const FIXTURE_OFFER: &str = "v=0\r\no=- 1 2 IN IP4 0.0.0.0\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0\r\na=fingerprint:sha-256 6B:8B:13:F8:2C:A4:B1:93:0E:62:B9:1C:42:9C:3A:61:5A:63:DC:3D:A1:73:F0:0D:5E:11:27:7A:8A:62:9A:C9\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\nc=IN IP4 0.0.0.0\r\na=mid:0\r\na=recvonly\r\na=rtpmap:96 H264/90000\r\na=candidate:1 1 udp 2130706175 10.2.0.2 5000 typ host\r\n";

/// Statement bytes in the fixture: base64url like [`B64`], without its limit.
#[derive(Debug, PartialEq)]
struct Raw(Vec<u8>);

impl Serialize for Raw {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        B64(self.0.clone()).serialize(s)
    }
}

impl<'de> Deserialize<'de> for Raw {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use base64::Engine;
        let text = String::deserialize(d)?;
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(text)
            .map(Raw)
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct SeqCase {
    seq: u64,
    sent_ms: u64,
    host_ms: u64,
    accepted: bool,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Fixtures {
    challenge_request: ChallengeRequest,
    challenge_answer: ChallengeAnswer,
    open_request: Request,
    open_signed: Signed,
    open_answer: Answer,
    restart_request: Request,
    take_request: Request,
    close_request: Request,
    refused_answer: Answer,
    offer_fingerprint: String,
    offer_fingerprint_sha256: B64,
    presence_statement: Raw,
    host_open_statement: Raw,
    request_signing_bytes: Raw,
    /// The host's replay check after an open at `sent_ms` 1,000,000 read at host
    /// time 1,005,000: each case in order against one guard.
    seq_cases: Vec<SeqCase>,
}

fn fixtures() -> Fixtures {
    let challenge = Challenge(core::array::from_fn(|i| i as u8));
    let view_key = B64(vec![0x04; 65]);
    let proof = PresenceProof {
        view_key: view_key.clone(),
        time_ms: 1_000_000,
        sig: B64(vec![0x30; 70]),
    };
    let open = Request {
        view: "rv_01JEQ2".into(),
        seq: 1,
        sent_ms: 1_000_000,
        body: RequestBody::Open {
            challenge,
            proof,
            mode: Mode::Control,
            viewport: Viewport {
                w: 402,
                h: 760,
                scale: 2,
            },
            offer: Sdp(FIXTURE_OFFER.into()),
        },
    };
    let payload = serde_json::to_vec(&open).unwrap();
    let digest = fingerprint_digest(FIXTURE_OFFER).unwrap();
    let statement = presence_statement(&PresenceFields {
        host: "dev_mac_1a2",
        viewer: "dev_ios_4f2",
        challenge: &challenge,
        action: Action::Open,
        mode: Mode::Control,
        target: &Target::Tab { id: "t7".into() },
        fingerprint_digest: digest,
        view_key: &view_key.0,
        time_ms: 1_000_000,
    })
    .unwrap();
    let later = |seq: u64, body: RequestBody| Request {
        view: "rv_01JEQ2".into(),
        seq,
        sent_ms: 1_000_000 + seq * 100,
        body,
    };
    let cases = [
        (2, 1_000_500, 1_005_500),
        (2, 1_000_600, 1_005_600),
        (4, 1_001_000, 1_006_000),
        (3, 1_000_900, 1_006_000),
        (5, 1_001_000, 1_067_001),
        (5, 1_062_000, 1_067_001),
    ];
    let mut guard = SeqGuard::at_open(&open, 1_005_000).unwrap();
    let seq_cases = cases
        .into_iter()
        .map(|(seq, sent_ms, host_ms)| {
            let accepted = guard
                .check(
                    &later(
                        seq,
                        RequestBody::Close {
                            reason: String::new(),
                        },
                    )
                    .with_sent(sent_ms),
                    host_ms,
                )
                .is_ok();
            SeqCase {
                seq,
                sent_ms,
                host_ms,
                accepted,
            }
        })
        .collect();
    Fixtures {
        challenge_request: ChallengeRequest {
            viewer: "dev_ios_4f2".into(),
            target: Target::Handoff {
                id: "hr_9c1".into(),
            },
            action: Action::Open,
        },
        challenge_answer: ChallengeAnswer {
            view: "rv_01JEQ2".into(),
            challenge,
            expires_in_ms: CHALLENGE_TTL_MS,
        },
        open_signed: Signed {
            payload: B64(payload.clone()),
            sig: B64(vec![0x30; 70]),
        },
        open_request: open,
        host_open_statement: Raw(host_open_statement(&HostOpenFields {
            host: "dev_mac_1a2",
            viewer: "dev_ios_4f2",
            view: "rv_01JEQ2",
            challenge: &challenge,
            offer_digest: digest,
            answer_digest: digest,
            host_view_key: &[0x04; 65],
            payload: b"{}",
        })),
        open_answer: Answer {
            view: "rv_01JEQ2".into(),
            seq: 1,
            body: AnswerBody::Open {
                answer: Sdp("v=0\r\n".into()),
                host_view_key: B64(vec![0x04; 65]),
                turn: Some(TurnGrant {
                    urls: vec![
                        "turn:turn.test:3478?transport=udp".into(),
                        "turns:turn.test:443?transport=tcp".into(),
                    ],
                    username: "1700000000:dev_ios_4f2".into(),
                    credential: Secret::new("fixture-credential".into()),
                    ttl_s: 600,
                }),
                limits: Limits {
                    idle_ms: 900_000,
                    absolute_ms: 3_600_000,
                },
            },
        },
        restart_request: later(
            2,
            RequestBody::Restart {
                offer: Sdp(FIXTURE_OFFER.into()),
            },
        ),
        take_request: later(
            5,
            RequestBody::Control {
                op: ControlOp::Take,
                challenge: Some(challenge),
                proof: None,
                viewport: None,
            },
        ),
        close_request: later(
            6,
            RequestBody::Close {
                reason: "returned".into(),
            },
        ),
        refused_answer: Answer {
            view: "rv_01JEQ2".into(),
            seq: 2,
            body: AnswerBody::Refused {
                reason: Refusal::Replayed,
            },
        },
        offer_fingerprint: dtls_fingerprint(FIXTURE_OFFER).unwrap(),
        offer_fingerprint_sha256: B64(digest.to_vec()),
        presence_statement: Raw(statement),
        request_signing_bytes: Raw(signing_bytes(REQUEST_DOMAIN, &payload)),
        seq_cases,
    }
}

trait WithSent {
    fn with_sent(self, sent_ms: u64) -> Self;
}

impl WithSent for Request {
    fn with_sent(mut self, sent_ms: u64) -> Self {
        self.sent_ms = sent_ms;
        self
    }
}

#[test]
fn wire_fixtures_match_byte_for_byte() {
    let fixtures = fixtures();
    let mut rendered = serde_json::to_string_pretty(&fixtures).unwrap();
    rendered.push('\n');
    let decoded: Fixtures = serde_json::from_str(&rendered).unwrap();
    assert_eq!(decoded, fixtures);
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/view-v1.json");
    if std::env::var("UPDATE_FIXTURES").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &rendered).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("read {}: {e} (run `UPDATE_FIXTURES=1 cargo test -p vapor-view --test simulation` to write it)", path.display())
    });
    assert_eq!(
        rendered, expected,
        "view wire fixture drift; regenerate only for an intended change"
    );
    let accepted: Vec<bool> = fixtures.seq_cases.iter().map(|c| c.accepted).collect();
    assert_eq!(accepted, [true, false, true, false, false, true]);
}

// ---- Signalling through a relay that replays and reorders -------------------------

/// The viewer sends 40 signed requests through a relay that delays, reorders, and
/// duplicates them, and replays copies far later. The host's guard accepts each
/// request at most once, only in rising `seq` order, and never a stale copy.
#[test]
fn replayed_reordered_and_stale_signalling_is_refused() {
    for seed in [11u64, 12, 13] {
        let mut rng = ChaCha8Rng::seed_from_u64(seed);
        let link = Link {
            delay: Duration::from_millis(80),
            jitter: Duration::from_millis(120),
            loss: 0.0,
            reorder: 0.3,
        };
        let mut net = Network::new(seed, link, Firewall::default());
        let viewer = addr(sim::VIEWER_IP, 9000);
        let host = addr(sim::HOST_IP, 9000);
        let base_ms = 1_700_000_000_000u64;
        let start = net.now;
        let ms_now = |net: &Network| base_ms + net.now.duration_since(start).as_millis() as u64;
        let open = Request {
            view: "rv_1".into(),
            seq: 1,
            sent_ms: base_ms,
            body: RequestBody::Close {
                reason: String::new(),
            },
        };
        let mut guard = SeqGuard::at_open(&open, base_ms).unwrap();
        let mut sent = Vec::new();
        for seq in 2..42u64 {
            let request = Request {
                view: "rv_1".into(),
                seq,
                sent_ms: ms_now(&net),
                body: RequestBody::Close {
                    reason: String::new(),
                },
            };
            let bytes = serde_json::to_vec(&Signed {
                payload: B64(serde_json::to_vec(&request).unwrap()),
                sig: B64(vec![1]),
            })
            .unwrap();
            sent.push(bytes.clone());
            net.send(Packet {
                wire: Wire::Udp,
                from: viewer,
                to: host,
                bytes: bytes.clone(),
            });
            if rng.random_bool(0.3) {
                net.send(Packet {
                    wire: Wire::Udp,
                    from: viewer,
                    to: host,
                    bytes,
                });
            }
            net.now += Duration::from_millis(rng.random_range(5..60));
        }
        let mut accepted = Vec::new();
        let mut refusals = (0, 0);
        let deliver = |net: &mut Network,
                       guard: &mut SeqGuard,
                       accepted: &mut Vec<u64>,
                       refusals: &mut (u32, u32)| {
            while let Some(at) = net.next_delivery() {
                net.now = net.now.max(at);
                for p in net.due() {
                    let signed = Signed::from_bytes(&p.bytes).unwrap();
                    let request = signed.parse_request(Kind::Close).unwrap();
                    match guard.check(&request, ms_now(net)) {
                        Ok(_) => accepted.push(request.seq),
                        Err(Refusal::Replayed) => refusals.0 += 1,
                        Err(Refusal::Stale) => refusals.1 += 1,
                        Err(other) => panic!("unexpected refusal {other:?}"),
                    }
                }
            }
        };
        deliver(&mut net, &mut guard, &mut accepted, &mut refusals);
        assert!(
            accepted.windows(2).all(|w| w[0] < w[1]),
            "seed {seed}: {accepted:?}"
        );
        assert!(
            accepted.len() >= 20,
            "seed {seed}: only {} accepted",
            accepted.len()
        );
        assert!(
            refusals.0 > 0,
            "seed {seed}: the reordered copies were all accepted"
        );
        // A replay 61 seconds later, even of a seq above the last accepted, is stale.
        net.now += Duration::from_secs(61);
        let last = guard.last_seq();
        let replay = Request {
            view: "rv_1".into(),
            seq: last + 1,
            sent_ms: base_ms,
            body: RequestBody::Close {
                reason: String::new(),
            },
        };
        assert_eq!(guard.check(&replay, ms_now(&net)), Err(Refusal::Stale));
        for bytes in &sent {
            net.send(Packet {
                wire: Wire::Udp,
                from: viewer,
                to: host,
                bytes: bytes.clone(),
            });
        }
        let before = accepted.len();
        deliver(&mut net, &mut guard, &mut accepted, &mut refusals);
        assert_eq!(
            accepted.len(),
            before,
            "seed {seed}: a replayed request was accepted"
        );
    }
}

// ---- The TURN client against the loopback stand-in ----------------------------------

struct TurnRun {
    net: Network,
    turn: TurnStandIn,
    relay: Relay,
    wire: Wire,
    echoed: Vec<u8>,
}

impl TurnRun {
    fn new(seed: u64, transport: RelayTransport, firewall: Firewall) -> Self {
        let server = sim::relay_servers()
            .into_iter()
            .find(|s| s.transport == transport)
            .unwrap();
        Self::with_server(seed, server, firewall)
    }

    fn with_server(seed: u64, server: RelayServer, firewall: Firewall) -> Self {
        let wire = if server.transport == RelayTransport::Udp {
            Wire::Udp
        } else {
            Wire::Tcp
        };
        let net = Network::new(seed, Link::clean(10), firewall);
        let relay = Relay::new(
            server,
            &sim::credentials(),
            addr(sim::VIEWER_IP, 6000),
            sim::origin(),
            Some(sim::tls_client()),
        )
        .unwrap();
        Self {
            net,
            turn: TurnStandIn::new(),
            relay,
            wire,
            echoed: Vec::new(),
        }
    }

    /// Run to `limit` of virtual time. A UDP peer on the host echoes every
    /// datagram back to where it came from.
    fn run(&mut self, limit: Duration) {
        let end = self.net.now + limit;
        loop {
            let now = self.net.now;
            while let Some(bytes) = self.relay.poll_transmit(now) {
                let server = self.relay.server().addr;
                self.net.send(Packet {
                    wire: self.wire,
                    from: self.relay.local_addr(),
                    to: server,
                    bytes,
                });
            }
            for p in self.turn.drive(now) {
                self.net.send(p);
            }
            while let Some((_, bytes)) = self.relay.poll_received() {
                self.echoed.extend_from_slice(&bytes);
            }
            let mut next = self.net.next_delivery().unwrap_or(end);
            if let Some(at) = self.relay.poll_timeout(now) {
                next = next.min(at);
            }
            if let Some(at) = self.turn.poll_timeout(now) {
                next = next.min(at);
            }
            let next = next.max(now + Duration::from_micros(100));
            if next > end {
                self.net.now = end;
                return;
            }
            self.net.now = next;
            for p in self.net.due() {
                let now = self.net.now;
                if p.to.ip() == TurnStandIn::ip() {
                    for out in self.turn.handle(now, p) {
                        self.net.send(out);
                    }
                } else if p.to == self.relay.local_addr() {
                    self.relay.handle_input(now, &p.bytes);
                } else if p.to.ip() == std::net::IpAddr::from(sim::HOST_IP) {
                    self.net.send(Packet {
                        wire: Wire::Udp,
                        from: p.to,
                        to: p.from,
                        bytes: p.bytes,
                    });
                }
            }
        }
    }
}

fn relay_round_trip(
    transport: RelayTransport,
    firewall: Firewall,
    seed: u64,
) -> (u64, Vec<u8>, Vec<u8>) {
    let mut run = TurnRun::new(seed, transport, firewall);
    run.run(Duration::from_millis(400));
    assert!(
        matches!(run.relay.state(), RelayState::Allocated(_)),
        "{transport:?}: {:?}",
        run.relay.state()
    );
    let peer = addr(sim::HOST_IP, 4000);
    let first = run.relay.send_to(run.net.now, peer, b"x");
    assert_eq!(first, Err(RelayError::PermissionPending));
    run.run(Duration::from_millis(200));
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let mut sent = Vec::new();
    for _ in 0..20 {
        let len = rng.random_range(1..1200);
        let bytes = sim::payload(&mut rng, len);
        sent.extend_from_slice(&bytes);
        if let Some(wire) = run.relay.send_to(run.net.now, peer, &bytes).unwrap() {
            let server = run.relay.server().addr;
            run.net.send(Packet {
                wire: run.wire,
                from: run.relay.local_addr(),
                to: server,
                bytes: wire,
            });
        }
        run.run(Duration::from_millis(5));
    }
    run.run(Duration::from_millis(300));
    (run.turn.relayed_packets, sent, run.echoed)
}

#[test]
fn turn_client_relays_over_udp() {
    let (relayed, sent, echoed) = relay_round_trip(RelayTransport::Udp, Firewall::default(), 21);
    assert_eq!(echoed, sent);
    assert_eq!(relayed, 20);
}

#[test]
fn turn_client_relays_over_tcp_when_udp_is_blocked() {
    let firewall = Firewall {
        block_udp: true,
        ..Firewall::default()
    };
    let (_, sent, echoed) = relay_round_trip(RelayTransport::Tcp, firewall, 22);
    assert_eq!(echoed, sent);
}

#[test]
fn turn_client_relays_over_tls_on_443() {
    let firewall = Firewall {
        block_udp: true,
        tcp_ports: Some(vec![443]),
        ..Firewall::default()
    };
    let (_, sent, echoed) = relay_round_trip(RelayTransport::Tls, firewall, 23);
    assert_eq!(echoed, sent);
}

#[test]
fn turn_over_udp_does_not_allocate_through_a_udp_blocking_network() {
    let firewall = Firewall {
        block_udp: true,
        ..Firewall::default()
    };
    let mut run = TurnRun::new(24, RelayTransport::Udp, firewall);
    run.run(Duration::from_millis(1500));
    assert!(run.relay.relayed_addr().is_none());
}

#[test]
fn turn_over_tls_refuses_a_server_with_another_name() {
    let mut server = sim::relay_servers().pop().unwrap();
    server.name = "other.test".into();
    let mut run = TurnRun::with_server(25, server, Firewall::default());
    run.run(Duration::from_millis(1000));
    assert!(run.relay.relayed_addr().is_none());
}
