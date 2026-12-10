// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

mod build;
mod fixture;
mod props;

use crate::*;
use build::*;

#[test]
fn the_fingerprint_is_the_version_and_sixty_bits_in_crockford_base32() {
    let zero = Head {
        v: 8,
        hash: Hash([0; 32]),
    };
    assert_eq!(zero.fingerprint(), "v8 \u{b7} 0000-0000-0000");
    let mut bytes = [0u8; 32];
    bytes[..8].copy_from_slice(&[0xff; 8]);
    // Only the first 60 bits count: the last four bits of byte 7 and all later bytes do not.
    bytes[7] = 0xf0;
    bytes[8] = 0xff;
    let ones = Head {
        v: 12,
        hash: Hash(bytes),
    };
    assert_eq!(ones.fingerprint(), "v12 \u{b7} ZZZZ-ZZZZ-ZZZZ");
    // 0x0123456789abcdef, first 60 bits in fives: 0 4 17 19 10 25 28 9 20 15 6 30.
    let mut bytes = [0u8; 32];
    bytes[..8].copy_from_slice(&[0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);
    let mixed = Head {
        v: 1,
        hash: Hash(bytes),
    };
    assert_eq!(mixed.fingerprint(), "v1 \u{b7} 04HM-ASW9-NF6Y");
}

#[test]
fn a_device_id_is_its_keys_digest_and_has_one_spelling() {
    let dev = Dev::new("id");
    let text = dev.id.as_str();
    assert_eq!(text.len(), 30);
    assert_eq!(DeviceId::parse(text), Some(dev.id.clone()));
    // The 26th digit carries two padding bits, which must be zero.
    let last = text.as_bytes()[29];
    let alphabet = b"0123456789abcdefghjkmnpqrstvwxyz";
    let index = alphabet.iter().position(|c| *c == last).unwrap();
    assert_eq!(index % 4, 0);
    let other = format!("{}{}", &text[..29], char::from(alphabet[index + 1]));
    assert_eq!(DeviceId::parse(&other), None);
    assert_eq!(DeviceId::parse(&text.to_uppercase()), None);
    assert_eq!(DeviceId::parse(&format!("{text}0")), None);
}

/// A chain verified from genesis, in order.
fn chain_of(records: &[Vec<u8>]) -> Result<crate::Chain, Judgement> {
    let mut chain = crate::Chain::start(ServedVersion {
        record: &records[0],
        at: ServedAt(0),
    })?;
    for record in &records[1..] {
        let fetch = verify_fetch(
            &chain,
            &[ServedVersion {
                record,
                at: ServedAt(0),
            }],
        );
        if let Some(stopped) = fetch.stopped {
            return Err(stopped);
        }
        chain = fetch.chain;
    }
    Ok(chain)
}

#[test]
fn a_device_id_hashes_its_tag_and_keys() {
    let dev = Dev::new("tagged");
    let mut input = b"vapor-device-id-v1".to_vec();
    input.extend_from_slice(&dev.key.public().0);
    input.extend_from_slice(dev.boxk.as_bytes());
    let digest = Hash::of(&input);
    let untagged = {
        let mut keys = dev.key.public().0.to_vec();
        keys.extend_from_slice(dev.boxk.as_bytes());
        Hash::of(&keys)
    };
    // The first 16 bytes, 26 digits of five bits from the most significant, two zero bits.
    let alphabet = b"0123456789abcdefghjkmnpqrstvwxyz";
    let mut bits = String::new();
    for byte in &digest.0[..16] {
        bits.push_str(&format!("{byte:08b}"));
    }
    bits.push_str("00");
    let digits: String = bits
        .as_bytes()
        .chunks(5)
        .map(|five| {
            let index = usize::from_str_radix(std::str::from_utf8(five).unwrap(), 2).unwrap();
            char::from(alphabet[index])
        })
        .collect();
    assert_eq!(dev.id.as_str(), format!("dev_{digits}"));
    assert_ne!(digest, untagged);
}

#[test]
fn what_is_signed_leaves_out_the_signature_and_a_refoundings_place() {
    let cast = Cast::new();
    let g = genesis(&cast);
    // The genesis version signs under 32 zero bytes, every later version under its hash.
    let input = g.signature_input(&Hash::EMPTY);
    assert!(input.starts_with(b"vapor-group-v1"));
    assert_eq!(&input[14..46], &[0u8; 32]);
    assert!(input[46..].starts_with(b"{\"change\":"));
    let text = String::from_utf8(input[46..].to_vec()).unwrap();
    assert!(!text.contains("\"sig\":"));
    assert!(text.contains("\"parent\":null") && text.contains(",\"v\":1}"));
    assert!(text.contains("\"cosig\":null") && text.contains("\"seen\":null"));
    let v2 = add(&g, &cast.mac1, &cast.phone, &[Cap::Approves], JoinVia::Code);
    assert_eq!(&v2.signature_input(&g.hash())[14..46], &g.hash().0);
    let r = refound(&v2, &v2, &cast.recovery, &[&cast.phone.id], None, None);
    let text = String::from_utf8(r.signature_input(&g.hash())[46..].to_vec()).unwrap();
    assert!(!text.contains("\"parent\":") && !text.contains("\"v\":3"));
    assert!(text.contains("\"seen\":{\"hash\":"));
    // The relay fills in a re-founding's place: moving it keeps the signature valid, and
    // its epoch id, the hash of its signature input, stays the same.
    let mut moved = r.clone();
    moved.v = 9;
    moved.parent = Some(Hash([1; 32]));
    assert_eq!(
        moved.signature_input(&g.hash()),
        r.signature_input(&g.hash())
    );
    assert_ne!(moved.hash(), r.hash());
    assert_eq!(
        moved.started_epoch_id(&g.hash()),
        r.started_epoch_id(&g.hash())
    );
    assert_eq!(
        r.started_epoch_id(&g.hash()),
        Hash::of(&r.signature_input(&g.hash()))
    );
    assert_eq!(v2.started_epoch_id(&g.hash()), v2.hash());
}

#[test]
fn the_cosignature_input_has_its_own_tag_and_the_signature_covers_it() {
    let cast = Cast::new();
    let g = genesis(&cast);
    let group = g.hash();
    let set = recovery_kind(
        &cast,
        &g,
        &cast.mac1,
        Change::RecoverySet {
            recovery: cast.recovery2_keys(),
        },
        true,
    );
    let cosig_input = set.cosignature_input(&group);
    assert!(cosig_input.starts_with(b"vapor-group-cosig-v1"));
    assert_eq!(&cosig_input[20..52], &group.0);
    let cosig_text = String::from_utf8(cosig_input[52..].to_vec()).unwrap();
    assert!(cosig_text.starts_with('{'));
    assert!(!cosig_text.contains("\"cosig\":") && !cosig_text.contains("\"sig\":"));
    let sig_text = String::from_utf8(set.signature_input(&group)[46..].to_vec()).unwrap();
    assert!(sig_text.contains(&format!(
        "\"cosig\":\"{}\"",
        crate::record::hex(&set.cosig.unwrap().0)
    )));
}

#[test]
fn a_wait_report_signs_its_fields_each_after_its_length() {
    let id = DeviceId::from_keys(&SignKey([1; 32]), &BoxKey::x25519([2; 32]));
    let report = WaitReport {
        device: id.clone(),
        v: 0x0102,
        hash: Hash([3; 32]),
        rw: Some(Hash([4; 32])),
        sig: Signature([0; 64]),
    };
    let mut expected = b"vapor-head-v1".to_vec();
    expected.extend_from_slice(&30u32.to_be_bytes());
    expected.extend_from_slice(id.as_str().as_bytes());
    expected.extend_from_slice(&8u32.to_be_bytes());
    expected.extend_from_slice(&[0, 0, 0, 0, 0, 0, 1, 2]);
    expected.extend_from_slice(&32u32.to_be_bytes());
    expected.extend_from_slice(&[3; 32]);
    expected.extend_from_slice(&32u32.to_be_bytes());
    expected.extend_from_slice(&[4; 32]);
    assert_eq!(report.signature_input(), expected);
    let none = WaitReport { rw: None, ..report };
    let cut = expected.len() - 32 - 4;
    let mut empty = expected[..cut].to_vec();
    empty.extend_from_slice(&0u32.to_be_bytes());
    assert_eq!(none.signature_input(), empty);
}

#[test]
fn a_failing_version_never_becomes_the_head() {
    let cast = Cast::new();
    let g = genesis(&cast);
    let v2 = add(&g, &cast.mac1, &cast.phone, &[Cap::Approves], JoinVia::Code);
    let v3 = rotate(&v2, &cast.phone);
    let mut bad = rotate(&v3, &cast.mac1);
    bad.sig.0[5] ^= 0x10;
    let v4_ok = rotate(&v3, &cast.mac1);
    let v5 = rotate(&v4_ok, &cast.phone);
    let chain = chain_of(&[g.encode()]).expect("genesis");
    let records = [v2.encode(), v3.encode(), bad.encode(), v5.encode()];
    let served: Vec<ServedVersion<'_>> = records
        .iter()
        .enumerate()
        .map(|(i, r)| ServedVersion {
            record: r,
            at: ServedAt(10 + i as u64),
        })
        .collect();
    let fetch = verify_fetch(&chain, &served);
    assert_eq!(fetch.applied, 2);
    assert_eq!(fetch.chain.head().head(), v3.head());
    assert_eq!(fetch.chain.head().served_at(), ServedAt(11));
    assert_eq!(fetch.chain.versions().len(), 3);
    assert_eq!(
        fetch.stopped,
        Some(Judgement::Invalid(Invalid::BadSignature))
    );
    // The served time is data: a version served earlier than its parent verifies here,
    // because that check lands with the recovery wait.
    let earlier = [ServedVersion {
        record: &v4_ok.encode(),
        at: ServedAt(0),
    }];
    assert!(verify_fetch(&fetch.chain, &earlier).stopped.is_none());
}

#[test]
fn the_recovery_kinds_are_never_judged_whatever_they_carry() {
    let cast = Cast::new();
    let g = genesis(&cast);
    let chain = chain_of(&[g.encode()]).expect("genesis");
    let kinds = [
        Change::RecoverySet {
            recovery: cast.recovery2_keys(),
        },
        Change::RecoveryConfirm {
            proposal: Hash([1; 32]),
            proposed_at: 0,
            ends_at: 0,
        },
        Change::RecoveryFinal {
            confirm: Hash([2; 32]),
            reports: Vec::new(),
        },
        Change::RecoveryCancel {
            proposal: Hash([3; 32]),
        },
    ];
    for change in kinds {
        let kind = change.kind();
        // Signed by a device that is not a member, with a broken signature and a wrong parent:
        // not judged, never invalid and never valid.
        let mut version = recovery_kind(&cast, &g, &cast.stranger, change, false);
        version.sig.0[0] ^= 1;
        version.parent = Some(Hash([9; 32]));
        let judgement = verify_next(
            &chain,
            ServedVersion {
                record: &version.encode(),
                at: ServedAt(2),
            },
        );
        assert_eq!(
            judgement,
            Judgement::NotJudged(NotJudged::RecoveryKind(kind))
        );
    }
}

#[test]
fn a_removal_cascades_along_adders_but_stops_at_the_signer() {
    // Mac 1 added the phone, the phone added Mac 2, Mac 2 added Linux. The phone removing
    // Mac 1 cascades to nothing: the line from Mac 2 reaches the signer first.
    let cast = Cast::new();
    let g = genesis(&cast);
    let v2 = add(&g, &cast.mac1, &cast.phone, &[Cap::Approves], JoinVia::Code);
    let v3 = add(&v2, &cast.phone, &cast.mac2, &[Cap::Approves], JoinVia::Qr);
    let v4 = add(&v3, &cast.mac2, &cast.linux, &[], JoinVia::Code);
    let base = [g.encode(), v2.encode(), v3.encode(), v4.encode()];
    let with = |next: &GroupVersion| chain_of(&[base.to_vec(), vec![next.encode()]].concat());
    assert!(with(&remove(&v4, &cast.phone, &cast.mac1.id, &[], &[])).is_ok());
    // Mac 1 removing the phone takes Mac 2 and, through Mac 2, Linux.
    let both = [&cast.mac2.id, &cast.linux.id];
    assert!(with(&remove(&v4, &cast.mac1, &cast.phone.id, &both, &[])).is_ok());
    assert_eq!(
        with(&remove(
            &v4,
            &cast.mac1,
            &cast.phone.id,
            &[&cast.mac2.id],
            &[]
        ))
        .err(),
        Some(Judgement::Invalid(Invalid::Cascade))
    );
    // Keeping Mac 2 removes Linux, which Mac 2 added: keep names devices one by one.
    let keep = [&cast.mac2.id];
    assert!(with(&remove(&v4, &cast.mac1, &cast.phone.id, &both, &keep)).is_ok());
}

#[test]
fn a_refounding_across_a_fork_returns_what_it_does_not_list() {
    // This device added a Linux host; the relay's chain rotated instead and was re-founded
    // naming the phone and Mac 2. `seen` is not on this device's chain.
    let cast = Cast::new();
    let g = genesis(&cast);
    let v2 = add(
        &g,
        &cast.mac1,
        &cast.phone,
        &[Cap::AppKeys, Cap::Approves],
        JoinVia::Code,
    );
    let v3 = add(&v2, &cast.phone, &cast.mac2, &[Cap::Approves], JoinVia::Qr);
    let v4l = add(
        &v3,
        &cast.mac1,
        &cast.linux,
        &[Cap::FullReplica],
        JoinVia::Code,
    );
    let v4o = rotate(&v3, &cast.mac1);
    let r = refound(
        &v4o,
        &v4o,
        &cast.recovery,
        &[&cast.phone.id, &cast.mac2.id],
        None,
        None,
    );
    let chain = chain_of(&[g.encode(), v2.encode(), v3.encode(), v4l.encode()]).unwrap();
    let fetch = verify_fetch(
        &chain,
        &[ServedVersion {
            record: &r.encode(),
            at: ServedAt(5),
        }],
    );
    assert!(fetch.stopped.is_none(), "{:?}", fetch.stopped);
    let head = fetch.chain.head();
    let linux: Vec<&DeviceId> = head.forgotten().iter().map(|m| &m.device).collect();
    assert_eq!(linux, [&cast.linux.id]);
    assert_eq!(head.frozen_at_zero(), std::slice::from_ref(&cast.linux.id));
    // Only the re-founding is known to be on the way to the new head.
    assert_eq!(fetch.chain.versions().len(), 1);
    assert_eq!(head.epoch_id(), r.started_epoch_id(&g.hash()));
    // Mac 1 is in the record's freeze, so only the Linux host is frozen at counter 0.
    assert!(!head.frozen_at_zero().contains(&cast.mac1.id));
    // The chain keeps the forgotten list across later versions.
    let later = legacy_off(&r, &cast.phone);
    let fetch = verify_fetch(
        &fetch.chain,
        &[ServedVersion {
            record: &later.encode(),
            at: ServedAt(6),
        }],
    );
    assert!(fetch.stopped.is_none(), "{:?}", fetch.stopped);
    let kept: Vec<&DeviceId> = fetch.chain.forgotten().iter().map(|m| &m.device).collect();
    assert_eq!(kept, [&cast.linux.id]);
}

#[test]
fn the_largest_version_after_any_state_fits_the_record_cap() {
    // 256 hybrid X-Wing entries of the longest form, 64 of them active, boxes for 64 devices
    // and two recovery keys at the 2,048-byte box limit, and the largest change: an `add`
    // adopting 256 trail ids of 128 characters.
    let longest = |i: usize| {
        let sign = SignKey(Hash::of(format!("sign {i}").as_bytes()).0);
        let mut xwing = [0u8; XWING_BOX_KEY_BYTES];
        let seed = Hash::of(format!("box {i}").as_bytes()).0;
        for chunk in xwing.chunks_mut(32) {
            chunk.copy_from_slice(&seed[..chunk.len()]);
        }
        let boxk = BoxKey::xwing(xwing);
        Member {
            device: DeviceId::from_keys(&sign, &boxk),
            host: HostId::parse(&format!("host_{:032x}", i)).unwrap(),
            sign,
            boxk,
            presence: Some(PresenceKey([0xff; 33])),
            caps: Cap::ALL.to_vec(),
            status: if i < 64 {
                Status::Active
            } else {
                Status::Replaced
            },
            via: Via::Recovery,
            added_by: Some(DeviceId::from_keys(
                &SignKey([0; 32]),
                &BoxKey::x25519([0; 32]),
            )),
            added_at: MAX_INTEGER,
        }
    };
    let mut members: Vec<Member> = (0..MAX_MEMBERS).map(longest).collect();
    members.sort_by(|a, b| a.device.cmp(&b.device));
    let mut boxes: Vec<(BoxName, SealedBox)> = members
        .iter()
        .filter(|m| m.status == Status::Active)
        .map(|m| {
            (
                BoxName::Device(m.device.clone()),
                SealedBox(vec![0xff; MAX_BOX_BYTES]),
            )
        })
        .collect();
    boxes.push((BoxName::Recovery, SealedBox(vec![0xff; MAX_BOX_BYTES])));
    boxes.push((BoxName::RecoveryPrev, SealedBox(vec![0xff; MAX_BOX_BYTES])));
    let largest = GroupVersion {
        v: MAX_INTEGER,
        parent: Some(Hash([0xff; 32])),
        refound: MAX_INTEGER,
        hlc: hlc(1),
        members,
        recovery: RecoveryKeys {
            sign: SignKey([0xff; 32]),
            boxk: BoxKey::xwing([0xff; XWING_BOX_KEY_BYTES]),
        },
        recovery_pending: None,
        recovery_prev: None,
        epoch: Epoch {
            eid: Some(Hash([0xff; 32])),
            commit: Hash([0xff; 32]),
            boxes,
        },
        change: Change::Add {
            device: DeviceId::from_keys(&SignKey([1; 32]), &BoxKey::x25519([1; 32])),
            via: JoinVia::Code,
            transcript: Hash([0xff; 32]),
            adopts: (0..MAX_ADOPTS)
                .map(|i| TrailId::parse(&format!("{i:04}{}", "t".repeat(124))).unwrap())
                .collect(),
        },
        seen: None,
        signer: Signer::Device(DeviceId::from_keys(
            &SignKey([2; 32]),
            &BoxKey::x25519([2; 32]),
        )),
        cosig: None,
        sig: Signature([0xff; 64]),
    };
    let size = largest.encode().len();
    assert!(size <= MAX_RECORD_BYTES, "{size}");
    assert!(crate::record::leaves_room(&largest, size));
}

#[test]
fn hybrid_xwing_box_keys_and_sealed_boxes_roundtrip_and_verify() {
    let mut c = Cast::new();
    let xwing_dev_box = BoxKey::xwing([0x3au8; XWING_BOX_KEY_BYTES]);
    let xwing_rec_box = BoxKey::xwing([0x5cu8; XWING_BOX_KEY_BYTES]);
    assert!(xwing_dev_box.is_post_quantum());
    assert!(!c.mac1.boxk.is_post_quantum());

    c.mac1.boxk = xwing_dev_box;
    c.mac1.id = DeviceId::from_keys(&c.mac1.key.public(), &c.mac1.boxk);
    c.recovery_box = xwing_rec_box;

    let mut g = genesis(&c);
    // Simulate a hybrid X-Wing sealed epoch box (1120 B CT + 32 B wrapped key + 16 B tag + 12 B framing = 1180 B).
    for (_, b) in &mut g.epoch.boxes {
        *b = SealedBox(vec![0xab; 1180]);
    }
    let g = sign(g, &c.mac1.key);
    let encoded = g.encode();
    let decoded = decode(&encoded).expect("decode hybrid X-Wing genesis");
    assert_eq!(decoded, g);
    assert!(decoded.members[0].boxk.is_post_quantum());
    assert!(decoded.recovery.boxk.is_post_quantum());
    let verified = match verify_genesis(ServedVersion {
        record: &encoded,
        at: ServedAt(0),
    }) {
        Judgement::Valid(v) => v,
        other => panic!("expected valid hybrid genesis, got {other:?}"),
    };
    assert_eq!(verified.version().epoch.boxes[0].1.0.len(), 1180);

    // Invalid box key lengths (neither 32 nor 1216) must be rejected.
    assert!(BoxKey::from_bytes(vec![0u8; 31]).is_none());
    assert!(BoxKey::from_bytes(vec![0u8; 64]).is_none());
    assert!(BoxKey::from_bytes(vec![0u8; 1215]).is_none());
    assert!(BoxKey::from_bytes(vec![0u8; 1217]).is_none());
}
