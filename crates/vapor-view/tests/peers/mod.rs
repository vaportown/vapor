//! Two WebRTC peers through the seeded network, on every rung of the ladder.

use crate::sim::pair::Pair;
use crate::sim::{self, Firewall, Link};
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use std::time::Duration;
use vapor_view::flow::{Ack, Admit, FlowControl, Header};
use vapor_view::ladder::{Policy, Rung};
use vapor_view::turn::RelayTransport;

fn connected(seed: u64, firewall: Firewall, policy: Policy) -> Pair {
    let mut pair = Pair::new(seed, Link::clean(10), firewall, policy);
    assert!(
        pair.connect(),
        "seed {seed}: no connection; rungs {:?}",
        pair.rungs
    );
    pair
}

fn frames_arrive_intact(pair: &mut Pair, seed: u64) {
    let sent = pair.schedule_frames(seed, 12, 30, 200..6000);
    let delivered = pair.run_until(Duration::from_secs(3), |p| p.frames.len() == 12);
    assert!(
        delivered,
        "seed {seed}: {} of 12 frames arrived",
        pair.frames.len()
    );
    let received: Vec<u8> = pair
        .frames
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
    let mut pair = connected(31, Firewall::default(), Policy::Any);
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
fn relays_over_udp_without_a_direct_path() {
    let firewall = Firewall {
        no_direct: true,
        ..Firewall::default()
    };
    let mut pair = connected(32, firewall, Policy::Any);
    assert_eq!(pair.rungs.last(), Some(&Rung::Relayed(RelayTransport::Udp)));
    frames_arrive_intact(&mut pair, 32);
    assert!(pair.turn.relayed_packets > 12);
}

#[test]
fn relays_over_tcp_when_udp_is_blocked() {
    let firewall = Firewall {
        block_udp: true,
        ..Firewall::default()
    };
    let mut pair = connected(33, firewall, Policy::Any);
    assert_eq!(pair.rungs.last(), Some(&Rung::Relayed(RelayTransport::Tcp)));
    frames_arrive_intact(&mut pair, 33);
}

#[test]
fn relays_over_tls_on_443_when_only_443_is_open() {
    let firewall = Firewall {
        block_udp: true,
        tcp_ports: Some(vec![443]),
        ..Firewall::default()
    };
    let mut pair = connected(34, firewall, Policy::Any);
    assert_eq!(pair.rungs.last(), Some(&Rung::Relayed(RelayTransport::Tls)));
    frames_arrive_intact(&mut pair, 34);
}

#[test]
fn forced_turn_relays_on_an_open_network() {
    let mut pair = connected(35, Firewall::default(), Policy::RelayOnly);
    assert_eq!(pair.rungs, vec![Rung::Relayed(RelayTransport::Udp)]);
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
fn data_channel_bytes_survive_loss_and_reordering_and_stay_encrypted_through_turn() {
    for seed in [41u64, 42] {
        let link = Link {
            delay: Duration::from_millis(20),
            jitter: Duration::from_millis(15),
            loss: 0.03,
            reorder: 0.05,
        };
        let mut pair = Pair::new(
            seed,
            link,
            Firewall {
                no_direct: true,
                ..Firewall::default()
            },
            Policy::Any,
        );
        assert!(pair.connect(), "seed {seed}: no connection");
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
    let mut pair = connected(51, Firewall::default(), Policy::Any);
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
