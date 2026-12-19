// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Two WebRTC peers through the seeded network, on every rung of the ladder, behind
//! the NATs a home network has.

#[path = "common/lab.rs"]
mod lab;
#[path = "common/pair.rs"]
mod pair;
#[path = "common/picture_link.rs"]
mod picture_link;
#[path = "common/pictures.rs"]
mod pictures;
#[path = "../../vapor-view/tests/sim/mod.rs"]
mod sim;
#[path = "common/watch.rs"]
mod watch;

use pair::{Pair, Topology};
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use sim::{Firewall, Link, NatKind};
use std::time::Duration;
use vapor_view::flow::{Ack, Admit, FlowControl, Header};
use vapor_view::ladder::{Policy, Rung};
use vapor_view::turn::{RelayCredentials, RelayTransport, Secret};

const UDP: Rung = Rung::Relayed(RelayTransport::Udp);
const TCP: Rung = Rung::Relayed(RelayTransport::Tcp);
const TLS: Rung = Rung::Relayed(RelayTransport::Tls);

fn nats(host: NatKind, viewer: NatKind) -> Topology {
    Topology {
        host_nat: Some(host),
        viewer_nat: Some(viewer),
    }
}

fn connected(seed: u64, firewall: Firewall, policy: Policy, topology: Topology) -> Pair {
    let mut pair = Pair::with(seed, Link::clean(10), firewall, policy, topology);
    assert!(
        pair.connect(),
        "seed {seed}: no connection; rungs {:?}",
        pair.rungs
    );
    pair
}

fn frames_arrive_intact(pair: &mut Pair, seed: u64) {
    let before = pair.frames.len();
    let sent = pair.schedule_frames(seed, 12, 30, 200..6000);
    let delivered = pair.run_until(Duration::from_secs(3), |p| p.frames.len() >= before + 12);
    assert!(
        delivered,
        "seed {seed}: {} of 12 frames arrived; rungs {:?}",
        pair.frames.len() - before,
        pair.rungs
    );
    let received: Vec<u8> = pair.frames[before..]
        .iter()
        .flat_map(|(_, b)| b.iter().copied())
        .collect();
    assert_eq!(
        received.len(),
        sent.len(),
        "seed {seed}: bytes sent and received differ"
    );
    assert!(
        received == sent,
        "seed {seed}: frame bytes changed in transit"
    );
}

#[test]
fn connects_directly_on_an_open_network() {
    let mut pair = connected(31, Firewall::default(), Policy::Any, Topology::default());
    assert_eq!(pair.rungs.last(), Some(&Rung::Direct));
    // ICE checks every pair, the relayed ones too; media stays off the relay.
    let checks = pair.turn.relayed_bytes;
    frames_arrive_intact(&mut pair, 31);
    assert!(
        pair.turn.relayed_bytes - checks < 2000,
        "media went through the relay"
    );
}

#[test]
fn both_behind_endpoint_independent_nats_connect_directly() {
    let topology = nats(NatKind::EndpointIndependent, NatKind::EndpointIndependent);
    let mut pair = connected(37, Firewall::default(), Policy::Any, topology);
    assert_eq!(pair.rungs.last(), Some(&Rung::Direct), "{:?}", pair.rungs);
    let checks = pair.turn.relayed_bytes;
    frames_arrive_intact(&mut pair, 37);
    assert!(
        pair.turn.relayed_bytes - checks < 2000,
        "media went through the relay"
    );
}

#[test]
fn a_symmetric_nat_on_either_side_connects_relayed() {
    for (seed, topology) in [
        (32, nats(NatKind::EndpointIndependent, NatKind::Symmetric)),
        (38, nats(NatKind::Symmetric, NatKind::EndpointIndependent)),
        (39, nats(NatKind::Symmetric, NatKind::Symmetric)),
    ] {
        let mut pair = connected(seed, Firewall::default(), Policy::Any, topology);
        assert_eq!(pair.rungs.last(), Some(&UDP), "seed {seed}: {topology:?}");
        frames_arrive_intact(&mut pair, seed);
        assert!(pair.turn.relayed_packets > 12, "seed {seed}");
    }
}

#[test]
fn udp_blocked_falls_to_tcp_then_tls_on_443() {
    let topology = nats(NatKind::EndpointIndependent, NatKind::Symmetric);
    let firewall = Firewall {
        block_udp: true,
        ..Firewall::default()
    };
    let mut pair = connected(33, firewall, Policy::Any, topology);
    assert_eq!(pair.rungs.last(), Some(&TCP), "{:?}", pair.rungs);
    frames_arrive_intact(&mut pair, 33);
    let firewall = Firewall {
        block_udp: true,
        tcp_ports: Some(vec![443]),
        ..Firewall::default()
    };
    let mut pair = connected(34, firewall, Policy::Any, topology);
    assert_eq!(pair.rungs.last(), Some(&TLS), "{:?}", pair.rungs);
    frames_arrive_intact(&mut pair, 34);
}

#[test]
fn tls_on_443_connects_on_slow_links() {
    let topology = nats(NatKind::EndpointIndependent, NatKind::Symmetric);
    for (seed, rtt_ms) in [(61u64, 50u64), (62, 150), (63, 300)] {
        let firewall = Firewall {
            block_udp: true,
            tcp_ports: Some(vec![443]),
            ..Firewall::default()
        };
        let link = Link::clean(0).with_delay_us(rtt_ms * 500);
        let mut pair = Pair::with(seed, link, firewall, Policy::Any, topology);
        let connected = pair.run_until(Duration::from_secs(20), |p| {
            p.viewer_connected && p.rungs.last() == Some(&TLS)
        });
        assert!(connected, "{rtt_ms} ms round trip: rungs {:?}", pair.rungs);
        assert_eq!(pair.rungs, [TLS], "{rtt_ms} ms round trip");
    }
}

#[test]
fn forced_turn_relays_on_an_open_network() {
    let mut pair = connected(
        35,
        Firewall::default(),
        Policy::RelayOnly,
        Topology::default(),
    );
    assert_eq!(pair.rungs, vec![UDP]);
    frames_arrive_intact(&mut pair, 35);
    assert!(pair.turn.relayed_packets > 12);
}

#[test]
fn nothing_reaches_the_viewer_when_every_path_is_blocked() {
    let firewall = Firewall {
        block_udp: true,
        tcp_ports: Some(vec![]),
        ..Firewall::default()
    };
    let mut pair = Pair::new(36, Link::clean(10), firewall, Policy::Any);
    pair.run_until(Duration::from_secs(13), |_| false);
    assert!(!pair.viewer_connected);
    assert_eq!(pair.rungs, vec![Rung::Stills]);
}

#[test]
fn a_dropped_direct_path_with_turn_reachable_ends_relayed() {
    let topology = nats(NatKind::EndpointIndependent, NatKind::EndpointIndependent);
    let mut pair = connected(43, Firewall::default(), Policy::Any, topology);
    assert_eq!(pair.rungs, [Rung::Direct]);
    pair.net.firewall.no_direct = true;
    let relayed = pair.run_until(Duration::from_secs(10), |p| p.rungs.last() == Some(&UDP));
    assert!(relayed, "rungs {:?}", pair.rungs);
    assert_eq!(pair.rungs, [Rung::Direct, Rung::Stills, UDP]);
    assert_eq!(pair.offers, 2, "one first offer and one ICE restart");
    frames_arrive_intact(&mut pair, 43);
}

#[test]
fn a_view_on_stills_climbs_back_when_the_network_recovers() {
    let firewall = Firewall {
        block_udp: true,
        tcp_ports: Some(vec![]),
        ..Firewall::default()
    };
    let topology = nats(NatKind::EndpointIndependent, NatKind::EndpointIndependent);
    let mut pair = Pair::with(44, Link::clean(10), firewall, Policy::Any, topology);
    pair.run_until(Duration::from_secs(13), |_| false);
    assert_eq!(pair.rungs, [Rung::Stills]);
    pair.net.firewall = Firewall::default();
    let climbed = pair.run_until(Duration::from_secs(40), |p| {
        p.rungs.last() == Some(&Rung::Direct) && p.viewer_channel_open
    });
    assert!(climbed, "rungs {:?}", pair.rungs);
    frames_arrive_intact(&mut pair, 44);
}

#[test]
fn a_short_udp_outage_does_not_pin_the_view_to_tcp() {
    let firewall = Firewall {
        block_udp: true,
        ..Firewall::default()
    };
    let topology = nats(NatKind::EndpointIndependent, NatKind::EndpointIndependent);
    let mut pair = connected(45, firewall, Policy::Any, topology);
    assert_eq!(pair.rungs, [TCP]);
    pair.net.firewall.block_udp = false;
    let climbed = pair.run_until(Duration::from_secs(40), |p| {
        p.rungs.last() == Some(&Rung::Direct)
    });
    assert!(climbed, "rungs {:?}", pair.rungs);
    frames_arrive_intact(&mut pair, 45);
}

fn tcp_relay_pair(seed: u64) -> Pair {
    let mut pair = connected(
        seed,
        Firewall {
            block_udp: true,
            ..Firewall::default()
        },
        Policy::Any,
        nats(NatKind::Symmetric, NatKind::Symmetric),
    );
    assert_eq!(pair.rungs, [TCP]);
    pair.net.firewall.block_udp = false;
    pair
}

fn first_video_climb(seed: u64) {
    let mut pair = tcp_relay_pair(seed);
    // The first attempt is scheduled after 8–12 seconds. Stream across it at 30 fps.
    pair.run_until(Duration::from_secs(6), |_| false);
    let sent = pair.schedule_frames(seed, 510, 30, 40..41);
    let climbed = pair.run_until(Duration::from_secs(16), |p| p.rungs.last() == Some(&UDP));
    assert!(climbed, "seed {seed}: {:?}", pair.rungs);
    assert_eq!(pair.offers, 2, "seed {seed}: required another restart");
    assert_eq!(pair.rungs, [TCP, UDP]);
    let before = pair.frames.len();
    assert!(before > 0, "seed {seed}: no frames arrived over TCP");
    assert!(pair.run_until(Duration::from_secs(1), |p| p.frames.len() >= before + 8));
    // A restart can drop a frame. Every delivered frame is intact and in order.
    let (frames, remainder) = sent.as_chunks::<45>();
    assert!(remainder.is_empty());
    let mut expected = frames.iter();
    for (_, frame) in &pair.frames {
        assert!(
            expected.any(|bytes| bytes.as_slice() == frame.as_slice()),
            "seed {seed}"
        );
    }
}

// Both scenarios use the same seeds. A failure reports the scenario and seed
// and leaves the other handshakes on the normal Rust test workers.
macro_rules! relay_trials {
    ($($seed:literal => $climb:ident, $channel:ident);+ $(;)?) => {
        $(
            #[test]
            fn $climb() { first_video_climb($seed); }
        )+
        mod a_channel_opens_under_loss_and_reordering_and_then_carries_bytes_intact {
            $(
                #[test]
                fn $channel() { super::lossy_channel($seed); }
            )+
        }
    };
}

relay_trials!(
    41 => video_climbs_from_tcp_41, seed_41;
    42 => video_climbs_from_tcp_42, seed_42;
    43 => video_climbs_from_tcp_43, seed_43;
    44 => video_climbs_from_tcp_44, seed_44;
    45 => video_climbs_from_tcp_45, seed_45;
    46 => video_climbs_from_tcp_46, seed_46;
    47 => video_climbs_from_tcp_47, seed_47;
    48 => video_climbs_from_tcp_48, seed_48;
    122 => video_climbs_from_tcp_122, seed_122;
    239 => video_climbs_from_tcp_239, seed_239;
    275 => video_climbs_from_tcp_275, seed_275;
    373 => video_climbs_from_tcp_373, seed_373;
);

#[test]
fn a_failed_climb_restores_video_on_the_held_tcp_allocation() {
    let mut pair = tcp_relay_pair(122);
    pair.turn.block_udp_relay_path = true;
    pair.schedule_frames(122, 900, 30, 160..161);
    assert!(
        pair.run_until(Duration::from_secs(24), |p| p.offers >= 3),
        "rungs {:?}",
        pair.rungs
    );
    let restore = pair.net.now;
    assert!(pair.run_until(Duration::from_secs(3), |p| {
        p.frames.last().is_some_and(|(at, _)| *at > restore)
    }));
    assert_eq!(pair.rungs, [TCP]);
    assert_eq!(pair.offers, 3);
    assert!(pair.turn.blocked_udp_relay_packets > 0);
    pair.run_until(Duration::from_secs(30), |p| p.schedule.is_empty());
    pair.run_until(Duration::from_millis(300), |_| false);
    assert!(pair.frames.last().unwrap().0 >= restore + Duration::from_secs(4));
    assert_eq!(pair.rungs, [TCP]);
    let gap = pair
        .frames
        .windows(2)
        .map(|frames| frames[1].0 - frames[0].0)
        .max()
        .unwrap();
    assert!(gap <= Duration::from_secs(12), "gap {gap:?}");
    eprintln!("failed relay climb: longest frame gap {gap:?}");
    frames_arrive_intact(&mut pair, 123);
}

#[test]
fn renewed_credentials_remake_a_lost_allocation() {
    let mut pair = connected(
        46,
        Firewall::default(),
        Policy::RelayOnly,
        Topology::default(),
    );
    assert_eq!(pair.rungs, [UDP]);
    // Five minutes in, the service mints new credentials and the old ones expire.
    pair.run_until(Duration::from_secs(300), |_| false);
    pair.turn
        .add_user("1700000600:viewer", "renewed-test-credential");
    pair.viewer.renew_credentials(RelayCredentials {
        username: "1700000600:viewer".into(),
        credential: Secret::new("renewed-test-credential".into()),
    });
    pair.turn.expired.insert(sim::TURN_USER.into());
    // The first allocation's refresh is refused near its tenth minute; it is lost and
    // made again with the renewed credentials.
    let remade = pair.run_until(Duration::from_secs(400), |p| {
        p.rungs.len() >= 3 && p.rungs.last() == Some(&UDP)
    });
    assert!(remade, "rungs {:?}", pair.rungs);
    assert_eq!(pair.rungs, [UDP, Rung::Stills, UDP]);
    assert!(
        pair.turn.refused > 0,
        "the old credentials were never refused"
    );
    frames_arrive_intact(&mut pair, 46);
}

/// The lossy link of the data channel tests: 3% loss and 5% reordering.
fn lossy() -> Link {
    Link {
        delay: Duration::from_millis(20),
        jitter: Duration::from_millis(15),
        loss: 0.03,
        reorder: 0.05,
    }
}

/// Symmetric NATs on both sides, so the view is relayed.
fn relayed_pair(seed: u64, link: Link) -> Pair {
    let topology = nats(NatKind::Symmetric, NatKind::Symmetric);
    Pair::with(seed, link, Firewall::default(), Policy::Any, topology)
}

/// Run until the channel is open at both ends and the view is relayed over UDP.
fn open_relayed_over_udp(pair: &mut Pair, limit: Duration) -> bool {
    pair.run_until(limit, |p| {
        p.channel_open && p.viewer_channel_open && p.rungs.last() == Some(&UDP)
    })
}

/// Send seeded messages from the viewer and check they reach the host whole and in
/// order, and that their plaintext never crossed the TURN server.
fn bytes_cross_intact_and_encrypted(pair: &mut Pair, seed: u64) {
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let marker = b"PROBE-TEXT-7f3a";
    let mut sent = Vec::new();
    for _ in 0..30 {
        let mut message = marker.to_vec();
        let len = rng.random_range(10..900);
        message.extend(sim::payload(&mut rng, len));
        sent.extend_from_slice(&message);
        let now = pair.net.now;
        assert!(pair.viewer.send_data(now, &message).unwrap());
        pair.run_until(Duration::from_millis(7), |_| false);
    }
    let all = sent.len();
    assert!(
        pair.run_until(Duration::from_secs(10), |p| p.to_host.len() >= all),
        "seed {seed}: {} of {all} bytes",
        pair.to_host.len()
    );
    assert_eq!(pair.to_host, sent, "seed {seed}: data channel bytes differ");
    let seen = &pair.turn.seen;
    assert!(
        !seen.windows(marker.len()).any(|w| w == marker),
        "seed {seed}: plaintext crossed the TURN server"
    );
}

#[test]
fn data_channel_bytes_survive_loss_and_reordering_and_stay_encrypted_through_turn() {
    for seed in [41u64, 42] {
        // The channel opens over a link with the same delay and jitter but no loss
        // or reordering, and the loss and reordering start once it is open. A lost
        // handshake packet makes the stack retransmit on timers jittered by its own
        // random source, which the seed does not reach, so a lossy handshake shifts
        // which later packets the seeded model drops, and the run no longer follows
        // the seed. Without loss, every run of a seed sends the same packets at the
        // same virtual times. The next test covers a handshake under loss.
        let calm = Link {
            loss: 0.0,
            reorder: 0.0,
            ..lossy()
        };
        let mut pair = relayed_pair(seed, calm);
        let open = open_relayed_over_udp(&mut pair, Duration::from_secs(15));
        assert!(open, "seed {seed}: no channel; rungs {:?}", pair.rungs);
        pair.net.link = lossy();
        let lost_before = pair.net.lost;
        bytes_cross_intact_and_encrypted(&mut pair, seed);
        assert!(
            pair.net.lost > lost_before,
            "seed {seed}: no packet was lost while the bytes crossed"
        );
    }
}

fn lossy_channel(seed: u64) {
    // Over 200 runs of each of these seeds, every one opened relayed over UDP, in
    // 1.2 s to 22.4 s of virtual time (most within 10 s). The window is five times
    // the longest; virtual time costs nothing while it waits. The run is not
    // repeatable: the stack's own unseeded timers shift which packets are lost.
    let mut pair = relayed_pair(seed, lossy());
    let open = open_relayed_over_udp(&mut pair, Duration::from_secs(120));
    assert!(open, "seed {seed}: no channel; rungs {:?}", pair.rungs);
    bytes_cross_intact_and_encrypted(&mut pair, seed);
}

/// Read whole view messages off the front of a byte stream.
fn take_messages(buffer: &mut Vec<u8>) -> Vec<(Header, Vec<u8>)> {
    let mut out = Vec::new();
    while let Ok((header, body)) = Header::decode(buffer) {
        let used = vapor_view::flow::HEADER_LEN + body.len();
        out.push((header, body.to_vec()));
        buffer.drain(..used);
    }
    out
}

#[test]
fn flow_control_holds_deltas_while_the_viewer_stops_acknowledging() {
    let mut pair = connected(51, Firewall::default(), Policy::Any, Topology::default());
    let mut flow = FlowControl::new(3, 1 << 20);
    let mut rng = ChaCha8Rng::seed_from_u64(51);
    let mut want_keyframe = true;
    let mut last_shown: Option<Header> = None;
    let (mut dropped_in_stall, mut restarted) = (0, false);
    for i in 0..30 {
        let acking = !(10..20).contains(&i);
        let body = sim::payload(&mut rng, 500);
        let now = pair.net.now;
        match flow.admit(now, body.len() as u32, want_keyframe) {
            Admit::Send(header) => {
                want_keyframe = false;
                restarted |= i >= 20 && header.keyframe;
                let mut message = header.encode().to_vec();
                message.extend_from_slice(&body);
                assert!(pair.host.send_data(now, &message).unwrap());
            }
            Admit::Drop { keyframe_next } => {
                want_keyframe |= keyframe_next;
                dropped_in_stall += usize::from((10..20).contains(&i));
            }
        }
        pair.run_until(Duration::from_millis(33), |_| false);
        if let Some((header, _)) = take_messages(&mut pair.to_viewer).pop() {
            last_shown = Some(header);
        }
        if acking && let Some(header) = last_shown {
            let ack = Ack {
                generation: header.generation,
                seq: header.seq,
                waited_ms: 2,
            };
            let now = pair.net.now;
            assert!(pair.viewer.send_data(now, &ack.encode()).unwrap());
            pair.run_until(Duration::from_millis(15), |_| false);
            for (header, body) in take_messages(&mut pair.to_host) {
                let mut bytes = header.encode().to_vec();
                bytes.extend_from_slice(&body);
                flow.on_ack(pair.net.now, Ack::decode(&bytes).unwrap());
            }
        }
        assert!(flow.in_flight() <= 3);
    }
    assert!(
        dropped_in_stall >= 5,
        "only {dropped_in_stall} frames held while the viewer stalled"
    );
    assert!(restarted, "the stream did not restart with a keyframe");
    let delay = flow.network_min().unwrap();
    assert!(
        delay >= Duration::from_millis(20) && delay < Duration::from_millis(80),
        "{delay:?}"
    );
}
