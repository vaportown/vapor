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

#[test]
fn what_is_signed_leaves_out_the_signature_and_a_refoundings_place() {
    let cast = Cast::new();
    let g = genesis(&cast);
    let input = g.signature_input();
    assert!(input.starts_with(b"vapor-group-v1{\"change\":"));
    let text = String::from_utf8(input).unwrap();
    assert!(!text.contains("\"sig\":"));
    assert!(text.contains("\"parent\":null") && text.contains(",\"v\":1}"));
    let v2 = add(&g, &cast.mac1, &cast.phone, &[Cap::Approves], JoinVia::Code);
    let r = refound(&v2, &v2, &cast.recovery, &[&cast.phone.id], None, None);
    let text = String::from_utf8(r.signature_input()).unwrap();
    assert!(!text.contains("\"parent\":") && !text.contains("\"v\":3"));
    assert!(text.contains("\"seen\":{\"hash\":"));
    // The relay fills in a re-founding's place: moving it keeps the signature valid.
    let mut moved = r.clone();
    moved.v = 9;
    moved.parent = Some(Hash([1; 32]));
    assert_eq!(moved.signature_input(), r.signature_input());
    assert_ne!(moved.hash(), r.hash());
}

#[test]
fn the_cosignature_input_has_its_own_tag_and_the_signature_covers_it() {
    let cast = Cast::new();
    let g = genesis(&cast);
    let set = recovery_kind(
        &cast,
        &g,
        &cast.mac1,
        Change::RecoverySet {
            recovery: cast.recovery2_keys(),
        },
        true,
    );
    assert!(
        set.cosignature_input()
            .starts_with(b"vapor-group-cosig-v1{")
    );
    let cosig_text = String::from_utf8(set.cosignature_input()).unwrap();
    assert!(!cosig_text.contains("\"cosig\":") && !cosig_text.contains("\"sig\":"));
    assert!(
        String::from_utf8(set.signature_input())
            .unwrap()
            .contains("\"cosig\":")
    );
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
    let Judgement::Valid(head) = verify_genesis(ServedVersion {
        record: &g.encode(),
        at: ServedAt(1),
    }) else {
        panic!("genesis")
    };
    let records = [v2.encode(), v3.encode(), bad.encode(), v5.encode()];
    let served: Vec<ServedVersion<'_>> = records
        .iter()
        .enumerate()
        .map(|(i, r)| ServedVersion {
            record: r,
            at: ServedAt(10 + i as u64),
        })
        .collect();
    let fetch = verify_fetch(&head, &served);
    assert_eq!(fetch.applied, 2);
    assert_eq!(fetch.head.head(), v3.head());
    assert_eq!(fetch.head.served_at(), ServedAt(11));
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
    assert!(verify_fetch(&fetch.head, &earlier).stopped.is_none());
}

#[test]
fn the_recovery_kinds_are_never_judged_whatever_they_carry() {
    let cast = Cast::new();
    let g = genesis(&cast);
    let Judgement::Valid(head) = verify_genesis(ServedVersion {
        record: &g.encode(),
        at: ServedAt(1),
    }) else {
        panic!("genesis")
    };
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
            &head,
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
    let heads = |records: &[Vec<u8>]| {
        let Judgement::Valid(mut head) = verify_genesis(ServedVersion {
            record: &records[0],
            at: ServedAt(0),
        }) else {
            panic!()
        };
        for r in &records[1..] {
            match verify_next(
                &head,
                ServedVersion {
                    record: r,
                    at: ServedAt(0),
                },
            ) {
                Judgement::Valid(next) => head = next,
                other => return Err(other),
            }
        }
        Ok(head)
    };
    let base = [g.encode(), v2.encode(), v3.encode(), v4.encode()];
    let by_phone = remove(&v4, &cast.phone, &cast.mac1.id, &[], &[]);
    assert!(heads(&[base.to_vec(), vec![by_phone.encode()]].concat()).is_ok());
    // Mac 1 removing the phone takes Mac 2 and, through Mac 2, Linux.
    let by_mac1 = remove(
        &v4,
        &cast.mac1,
        &cast.phone.id,
        &[&cast.mac2.id, &cast.linux.id],
        &[],
    );
    assert!(heads(&[base.to_vec(), vec![by_mac1.encode()]].concat()).is_ok());
    let partial = remove(&v4, &cast.mac1, &cast.phone.id, &[&cast.mac2.id], &[]);
    assert_eq!(
        heads(&[base.to_vec(), vec![partial.encode()]].concat()).err(),
        Some(Judgement::Invalid(Invalid::Cascade))
    );
    // Keeping Mac 2 removes Linux, which Mac 2 added: keep names devices one by one.
    let keep_mac2 = remove(
        &v4,
        &cast.mac1,
        &cast.phone.id,
        &[&cast.mac2.id, &cast.linux.id],
        &[&cast.mac2.id],
    );
    assert!(heads(&[base.to_vec(), vec![keep_mac2.encode()]].concat()).is_ok());
}
