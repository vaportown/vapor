// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Both callers use the same WebRTC peer. Only their datagram carriers differ.
//! Exercise opaque signed messages with disposable keys and one synthetic tab.
//! The Apple clients own admission, presence, decoding and dispatch.

use super::{Carrier, Role, Watch};
use crate::watch::tests::{endpoints, negotiate_with_key};
use ring::{
    rand::SystemRandom,
    signature::{self, EcdsaKeyPair, KeyPair},
};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

fn transcript(label: &str, fields: &[&[u8]]) -> Vec<u8> {
    let mut message = format!("vapor-tab-v1/{label}\0").into_bytes();
    for field in fields {
        message.extend((field.len() as u64).to_be_bytes());
        message.extend(*field);
    }
    message
}

fn key() -> EcdsaKeyPair {
    let algorithm = &signature::ECDSA_P256_SHA256_ASN1_SIGNING;
    let rng = SystemRandom::new();
    let bytes = EcdsaKeyPair::generate_pkcs8(algorithm, &rng).unwrap();
    EcdsaKeyPair::from_pkcs8(algorithm, bytes.as_ref(), &rng).unwrap()
}

fn signed(key: &EcdsaKeyPair, header: &[&[u8]], message: &[u8]) -> Vec<u8> {
    let mut data = header.concat();
    data.extend(key.sign(&SystemRandom::new(), message).unwrap().as_ref());
    data
}

fn verified(public: &[u8], message: &[u8], proof: &[u8]) -> bool {
    signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, public)
        .verify(message, proof)
        .is_ok()
}

struct Link {
    viewer: Watch,
    host: Watch,
    to_viewer: Carrier,
    to_host: Carrier,
    until: Instant,
}

impl Link {
    fn open(paired: bool, key: &[u8]) -> (Self, Vec<u8>) {
        let (mut viewer, mut host) = if paired {
            (
                Watch::paired(Role::Viewer).unwrap(),
                Watch::paired(Role::Host).unwrap(),
            )
        } else {
            endpoints()
        };
        let payload = negotiate_with_key(&mut viewer, &mut host, key);
        let mut link = Self {
            viewer,
            host,
            to_viewer: Carrier::default(),
            to_host: Carrier::default(),
            until: Instant::now() + Duration::from_secs(6),
        };
        while !(link.host.ready() && link.viewer.ready()) {
            for event in link.poll() {
                assert!(matches!(event[0], 0 | 1 | 4 | 5));
            }
        }
        (link, payload)
    }

    fn poll(&mut self) -> [Vec<u8>; 2] {
        assert!(
            Instant::now() < self.until,
            "WebRTC exchange exceeded its deadline"
        );
        let a = self.to_viewer.poll(&mut self.viewer, &mut self.to_host);
        let b = self.to_host.poll(&mut self.host, &mut self.to_viewer);
        std::thread::yield_now();
        [a, b]
    }

    fn send(&mut self, from: Role, bytes: &[u8], picture: Option<&[u8]>) -> Vec<u8> {
        let sender = match from {
            Role::Host => &mut self.host,
            Role::Viewer => &mut self.viewer,
        };
        assert!(sender.step(5, bytes).unwrap().is_empty());
        let mut received = None;
        let mut video = false;
        while received.is_none() || video != picture.is_some() {
            let [viewer, host] = self.poll();
            let (at_peer, local) = match from {
                Role::Host => (viewer, host),
                Role::Viewer => (host, viewer),
            };
            assert!(matches!(local[0], 0 | 4 | 5));
            match at_peer[0] {
                2 => assert!(received.replace(at_peer[1..].to_vec()).is_none()),
                3 => {
                    assert!(!video && from == Role::Host);
                    assert_eq!(&at_peer[1..5], &bytes[1..5]);
                    assert_eq!(&at_peer[13..], picture.unwrap());
                    video = true;
                }
                0 | 4 | 5 => {}
                other => panic!("unexpected WebRTC event {other}"),
            }
        }
        let data = received.unwrap();
        assert_eq!(data, bytes);
        data
    }
}

// A single 16x16 black baseline IDR from the ffmpeg color source, with SPS and
// PPS, no SEI and four-byte Annex B start codes. Reuse the same pixels twice.
const UNIT: &[u8] = &[
    0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x0a, 0xdd, 0xec, 0x04, 0x40, 0, 0, 3, 0, 0x40, 0, 0, 3, 0, 0x83,
    0xc4, 0x89, 0xe0, 0, 0, 0, 1, 0x68, 0xce, 0x0f, 0x2c, 0x80, 0, 0, 0, 1, 0x65, 0x88, 0x84, 0x04,
    0xbc, 0x98, 0xa0, 0, 0x38, 0xa3, 0x80,
];

fn hash(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

fn exercise(paired: bool) {
    let (browser, person, publisher, viewer, input) = (key(), key(), key(), key(), key());
    let (mut link, payload) = Link::open(paired, publisher.public_key().as_ref());
    let bind = |tab: &[u8]| {
        hash(&transcript(
            "watch-binding",
            &[
                b"owner",
                b"host",
                b"mac",
                if paired { b"phone" } else { b"mac-viewer" },
                browser.public_key().as_ref(),
                person.public_key().as_ref(),
                b"61B9B4C9-8E3B-4F60-8D83-FABEE171780A",
                b"session",
                tab,
                b"handoff",
                b"task",
                b"document",
                b"profile",
                b"https://example.test",
                b"52AE619F-844B-4028-87A5-105D0DD40762",
                b"v7",
                &[8; 32],
                viewer.public_key().as_ref(),
                publisher.public_key().as_ref(),
                &link.viewer.peer.fingerprint_digest().unwrap(),
                &link.host.peer.fingerprint_digest().unwrap(),
                &hash(&payload),
            ],
        ))
    };
    let binding = bind(b"tab_17");
    let other = bind(b"tab_18");

    // Match VaporTabLink's TabInteractionReview. An approval for another tab,
    // or the view key on this very connection, cannot sign this control visit.
    let nonce = [2; 32];
    let scope = b"tap+bounded-scroll";
    let review = |binding: &[u8]| transcript("interaction-review-v1", &[binding, &nonce, scope]);
    let challenge = signed(&browser, &[&[0x91], &nonce], &review(&binding));
    let challenge = link.send(Role::Host, &challenge, None);
    let signer = browser.public_key().as_ref();
    assert!(verified(signer, &review(&binding), &challenge[33..]));
    assert!(!verified(signer, &review(&other), &challenge[33..]));
    let presence = transcript(
        "interaction-presence-v1",
        &[&binding, &nonce, scope, input.public_key().as_ref()],
    );
    let packet = signed(&person, &[&[0x92], input.public_key().as_ref()], &presence);
    let response = link.send(Role::Viewer, &packet, None);
    assert!(verified(
        person.public_key().as_ref(),
        &presence,
        &response[66..]
    ));
    assert!(!verified(
        viewer.public_key().as_ref(),
        &presence,
        &response[66..]
    ));
    let public = &response[1..66];
    let visit = hash(&presence);

    let mut previous = Vec::new();
    let mut previous_tap = None;
    let mut last_tick = None;
    // Tap followed by a bounded scroll on the next picture.
    for (n, action) in [
        (1_u64, &[1, 0x13, 0x88, 0x09, 0xc4][..]),
        (2, &[2, 0xff, 0x06][..]),
    ] {
        let revision = n.to_be_bytes();
        let nonce = [n as u8; 32];
        let demand = transcript("watch-next", &[&binding, &nonce, &previous]);
        let message = signed(&viewer, &[&[1], &nonce], &demand);
        let request = link.send(Role::Viewer, &message, None);
        assert!(verified(
            viewer.public_key().as_ref(),
            &demand,
            &request[33..]
        ));
        let pulse = transcript("watch-pulse", &[&binding, &nonce]);
        let reply = signed(&publisher, &[&[2]], &pulse);
        let received = link.send(Role::Host, &reply, None);
        assert!(verified(
            publisher.public_key().as_ref(),
            &pulse,
            &received[1..]
        ));
        let tick = link.host.step(6, UNIT).unwrap();
        assert_ne!(last_tick.replace(tick.clone()), Some(tick.clone()));
        let picture = transcript(
            "watch-picture",
            &[&binding, &nonce, &revision, &tick, &hash(UNIT)],
        );
        let metadata = signed(&publisher, &[&[3], &tick, &revision], &picture);
        let received = link.send(Role::Host, &metadata, Some(UNIT));
        assert!(verified(
            publisher.public_key().as_ref(),
            &picture,
            &received[13..]
        ));
        let receipt = hash(&picture);
        let step = |id: &[u8], body: &[u8]| {
            transcript("interaction-step-v1", &[&visit, &revision, id, body])
        };
        let header: &[&[u8]] = &[&[0x94], &revision, &receipt, &[action.len() as u8], action];
        let message = signed(&input, header, &step(&receipt, action));
        let request = link.send(Role::Viewer, &message, None);
        let proof = &request[42 + action.len()..];
        assert!(verified(public, &step(&receipt, action), proof));
        assert!(!verified(public, &step(&previous, action), proof));
        assert!(!verified(public, &step(&receipt, b"other"), proof));
        assert!(!verified(
            viewer.public_key().as_ref(),
            &step(&receipt, action),
            proof
        ));
        // Replay the actual tap against the updated picture. Identical
        // pixels cannot make the first revision authorize the second one.
        if let Some((tap, signature)) = previous_tap.replace((action, proof.to_vec())) {
            assert!(!verified(public, &step(&receipt, tap), &signature));
        }
        previous = receipt.to_vec();
    }
    assert_eq!(link.to_host.received > 0, paired);
    assert_eq!(link.to_viewer.received > 0, paired);
    link.viewer.deadline = Instant::now();
    assert!(link.viewer.step(5, &previous).is_none());
    assert!(link.viewer.step(4, &[]).is_none());
}

// spec[verify view.browser.embedded]
#[test]
fn same_webrtc_picture_and_signed_input_on_local_and_paired_tabs() {
    if !vapor_os::watch::SUPPORTED {
        assert!(Watch::paired(Role::Viewer).is_none());
        return;
    }
    exercise(false);
    exercise(true);
}
