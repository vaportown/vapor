// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::sealed::fixture::{clock, packets, pair};
use vapor_device::{Freeze, Hash, ServedAt, sealed_profile::LIMIT};

const ORIGIN: &str = "https://relay.invalid";
const ACCOUNT: &str = "owner";

fn refs(packets: &[Vec<u8>]) -> Vec<&[u8]> {
    packets.iter().map(Vec::as_slice).collect()
}

// spec[verify sync.sealed.companion-cutover]
#[test]
fn import_needs_the_exact_paired_history_and_signed_capabilities() {
    let (prior, a, b) = pair();
    let owner = Writer::new(&prior, &a).unwrap();
    let other = Writer::new(&prior, &b).unwrap();
    let approvals = [owner.advertise(), other.advertise()];
    let chain = owner.end_legacy(&approvals, clock(3), ServedAt(3)).unwrap();
    let first = Writer::new(&chain, &a).unwrap();
    let peer = Writer::new(&chain, &b).unwrap();
    let current = [first.advertise(), peer.advertise()];
    let group = first.group_id();
    let head = first.head();
    let device = a.device();
    let expected = Pairing {
        origin: ORIGIN,
        account: ACCOUNT,
        group_id: &group,
        head: &head,
        device: &device,
    };
    let wire = packets(&chain, &approvals);
    let full = refs(&wire);
    let db = VaporStore::open_in_memory("personal").unwrap();
    let install = |p, packets: &[&[u8]]| db.install_sealed_group(p, None, packets);
    assert!(install(expected, &full).is_err());
    db.bind_sync_account(ORIGIN, ACCOUNT).unwrap();
    for p in [
        Pairing {
            origin: "https://other.invalid",
            ..expected
        },
        Pairing {
            account: "stranger",
            ..expected
        },
        Pairing {
            group_id: &head,
            ..expected
        },
        Pairing {
            head: &group,
            ..expected
        },
    ] {
        assert!(install(p, &full).is_err());
    }
    let oversized = vec![0; LIMIT + 1];
    for invalid in [
        vec![],
        full[..2].to_vec(),
        vec![full[0], full[2]],
        vec![full[0]; 33],
        vec![full[0], full[1], full[2], b"{}"],
        vec![&oversized[..]],
    ] {
        assert!(install(expected, &invalid).is_err());
    }
    for bad in [vec![], vec![approvals[0].clone(); 2], current.to_vec()] {
        assert!(install(expected, &refs(&packets(&chain, &bad))).is_err());
    }
    assert!(db.legacy_content_allowed().unwrap());
    assert!(!db.sealed_head_matches(first.reader()));
    let member = install(expected, &full).unwrap();
    assert!(!db.legacy_content_allowed().unwrap());
    assert!(member.writer(&a, &approvals).is_err());
    assert!(member.writer(&a, &current[..1]).is_err());
    assert!(member.writer(&b, &current).is_err());
    let local = member.writer(&a, &current).unwrap();
    assert!(db.sealed_origin_matches(local.reader(), ORIGIN, ACCOUNT));
    assert!(!db.sealed_head_matches(peer.reader()));
    assert!(db.sealed_next_stamp(&peer, 1).is_err());
    assert!(install(expected, &full).is_err());
    assert!(
        db.install_sealed_group(expected, Some(&head), &full)
            .is_ok()
    );
    let alternate = b.device();
    assert!(
        db.install_sealed_group(
            Pairing {
                device: &alternate,
                ..expected
            },
            Some(&head),
            &full
        )
        .is_err()
    );
}

// spec[verify sync.sealed.companion-cutover]
#[test]
fn suspension_retires_cached_file_access_even_after_another_sign_in() {
    let (prior, a, b) = pair();
    let owner = Writer::new(&prior, &a).unwrap();
    let peer = Writer::new(&prior, &b).unwrap();
    let approvals = [owner.advertise(), peer.advertise()];
    let chain = owner.end_legacy(&approvals, clock(3), ServedAt(3)).unwrap();
    let device = a.device();
    let local = Writer::new(&chain, &a).unwrap();
    let current = [
        local.advertise(),
        Writer::new(&chain, &b).unwrap().advertise(),
    ];
    let group = local.group_id();
    let head = local.head();
    let expected = Pairing {
        origin: ORIGIN,
        account: ACCOUNT,
        group_id: &group,
        head: &head,
        device: &device,
    };
    let wire = packets(&chain, &approvals);
    let full = refs(&wire);
    let dir = crate::TestDir::new("vapor-file-access");
    let path = dir.join("replica.db");
    let db = VaporStore::open(&path, "personal").unwrap();
    let other = VaporStore::open(&path, "personal").unwrap();
    db.bind_sync_account(ORIGIN, ACCOUNT).unwrap();
    db.confirm_paired_sync(0, 123).unwrap();
    let member = db.install_sealed_group(expected, None, &full).unwrap();
    let opened = member.writer(&a, &current).unwrap();
    assert!(db.sealed_origin_matches(opened.reader(), ORIGIN, ACCOUNT));
    assert!(db.sealed_progress(opened.reader()).is_ok());
    other.suspend_paired_sync().unwrap();
    assert!(!db.sealed_head_matches(opened.reader()));
    assert!(db.sealed_progress(opened.reader()).is_err());
    assert!(db.sealed_next_stamp(&opened, 456).is_err());
    let suspended = db
        .install_sealed_group(expected, Some(&head), &full)
        .unwrap();
    other
        .confirm_paired_sync(other.paired_generation().unwrap(), 789)
        .unwrap();
    assert!(!db.sealed_head_matches(opened.reader()));
    assert!(!db.sealed_head_matches(local.reader()));
    assert!(suspended.writer(&a, &current).is_err());
    let reopened = db
        .install_sealed_group(expected, Some(&head), &full)
        .unwrap();
    let fresh = reopened.writer(&a, &current).unwrap();
    assert!(db.sealed_origin_matches(fresh.reader(), ORIGIN, ACCOUNT));
    assert!(db.sealed_next_stamp(&fresh, 999).is_ok());
}

// spec[verify sync.sealed.companion-cutover]
#[test]
fn removal_retires_a_cached_reader_without_the_new_epoch_key() {
    let (prior, a, b) = pair();
    let owner = Writer::new(&prior, &a).unwrap();
    let peer = Writer::new(&prior, &b).unwrap();
    let approvals = [owner.advertise(), peer.advertise()];
    let chain = owner.end_legacy(&approvals, clock(3), ServedAt(3)).unwrap();
    let signer = Writer::new(&chain, &a).unwrap();
    let peer = Writer::new(&chain, &b).unwrap();
    let ads = [signer.advertise(), peer.advertise()];
    let dir = crate::TestDir::new("vapor-sealed-removal");
    let path = dir.join("phone.db");
    let db = VaporStore::open(&path, "phone").unwrap();
    db.bind_sync_account(ORIGIN, ACCOUNT).unwrap();
    let (group, old, device) = (peer.group_id(), peer.head(), b.device());
    let expected = Pairing {
        origin: ORIGIN,
        account: ACCOUNT,
        group_id: &group,
        head: &old,
        device: &device,
    };
    let wire = packets(&chain, &approvals);
    let paired = db
        .install_sealed_group(expected, None, &refs(&wire))
        .unwrap();
    let cached = paired.writer(&b, &ads).unwrap();
    assert!(db.sealed_head_matches(cached.reader()));
    drop(db);
    let prior_db = std::fs::read(&path).unwrap();
    let db = VaporStore::open(&path, "phone").unwrap();
    let removed = signer
        .remove(
            b.device(),
            vec![Freeze {
                device: b.device(),
                ictr: 0,
                ihash: Hash::EMPTY,
            }],
            clock(4),
            ServedAt(4),
        )
        .unwrap();
    let survivor = Writer::new(&removed, &a).unwrap();
    let head = survivor.head();
    let next = Pairing {
        head: &head,
        ..expected
    };
    let packets = packets(&removed, &approvals);
    assert!(
        db.install_sealed_group(next, Some("stale"), &refs(&packets))
            .is_err()
    );
    assert!(db.sealed_head_matches(cached.reader()));
    let group = db
        .install_sealed_group(next, Some(&old), &refs(&packets))
        .unwrap();
    assert!(group.writer(&b, &[survivor.advertise()]).is_err());
    assert!(!db.sealed_head_matches(cached.reader()));
    assert!(db.sealed_next_stamp(&cached, 10).is_err());
    assert!(
        db.install_sealed_group(expected, Some(&head), &refs(&wire))
            .is_err()
    );
    assert!(!db.legacy_content_allowed().unwrap());

    // Restoring only the primary must not reinstate the removed device.
    drop(db);
    std::fs::write(&path, prior_db).unwrap();
    let db = VaporStore::open(&path, "phone").unwrap();
    assert!(!db.sealed_head_matches(cached.reader()));
    assert!(db.sealed_next_stamp(&cached, 11).is_err());
    assert!(
        db.install_sealed_group(expected, Some(&old), &refs(&wire))
            .is_err()
    );
    // A signed history that covers both surviving pins can repair the store.
    let repaired = db
        .install_sealed_group(next, Some(&old), &refs(&packets))
        .unwrap();
    assert!(repaired.writer(&b, &[survivor.advertise()]).is_err());
    assert!(!db.sealed_head_matches(cached.reader()));
}
