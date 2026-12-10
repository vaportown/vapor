// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Property and mutation tests over the decoder: decode(encode(x)) == x for any record,
//! encode(decode(b)) == b for any accepted bytes, no input panics, and a changed byte never
//! yields a second encoding of the same signed content.

use super::build::Dev;
use super::fixture::committed;
use crate::record::decode_unguarded;
use crate::*;
use proptest::collection::vec;
use proptest::prelude::*;
use std::sync::OnceLock;

fn pool() -> &'static [Dev] {
    static POOL: OnceLock<Vec<Dev>> = OnceLock::new();
    POOL.get_or_init(|| (0..6).map(|i| Dev::new(&format!("pool {i}"))).collect())
}

fn id(i: usize) -> DeviceId {
    pool()[i % 6].id.clone()
}

fn ids() -> impl Strategy<Value = Vec<DeviceId>> {
    vec(0usize..6, 0..4).prop_map(|is| {
        let mut ids: Vec<DeviceId> = is.into_iter().map(id).collect();
        ids.sort();
        ids.dedup();
        ids
    })
}

fn int() -> impl Strategy<Value = u64> {
    prop_oneof![0u64..4, Just(MAX_INTEGER), 0..=MAX_INTEGER]
}

fn hash() -> impl Strategy<Value = Hash> {
    any::<[u8; 32]>().prop_map(Hash)
}

fn sig() -> impl Strategy<Value = Signature> {
    (any::<[u8; 32]>(), any::<[u8; 32]>()).prop_map(|(a, b)| {
        let mut s = [0u8; 64];
        s[..32].copy_from_slice(&a);
        s[32..].copy_from_slice(&b);
        Signature(s)
    })
}

fn box_key() -> impl Strategy<Value = BoxKey> {
    prop_oneof![
        any::<[u8; 32]>().prop_map(BoxKey::x25519),
        any::<[u8; 32]>().prop_map(|seed| {
            let mut buf = [0u8; XWING_BOX_KEY_BYTES];
            for chunk in buf.chunks_mut(32) {
                chunk.copy_from_slice(&seed[..chunk.len()]);
            }
            BoxKey::xwing(buf)
        }),
    ]
}

fn keys() -> impl Strategy<Value = RecoveryKeys> {
    (any::<[u8; 32]>(), box_key()).prop_map(|(s, b)| RecoveryKeys {
        sign: SignKey(s),
        boxk: b,
    })
}

fn caps() -> impl Strategy<Value = Vec<Cap>> {
    vec(0usize..8, 0..5).prop_map(|is| {
        let mut caps: Vec<Cap> = is.into_iter().map(|i| Cap::ALL[i]).collect();
        caps.sort();
        caps.dedup();
        caps
    })
}

fn freeze() -> impl Strategy<Value = Vec<Freeze>> {
    vec((0usize..6, int(), hash()), 0..3).prop_map(|items| {
        let mut out: Vec<Freeze> = items
            .into_iter()
            .map(|(i, ictr, ihash)| Freeze {
                device: id(i),
                ictr,
                ihash,
            })
            .collect();
        out.sort_by(|a, b| a.device.cmp(&b.device));
        out.dedup_by(|a, b| a.device == b.device);
        out
    })
}

fn member() -> impl Strategy<Value = Member> {
    (
        0usize..6,
        caps(),
        0usize..3,
        0usize..4,
        proptest::option::of(0usize..6),
        int(),
        proptest::option::of(any::<[u8; 32]>()),
    )
        .prop_map(|(i, caps, status, via, by, at, presence)| {
            let dev = &pool()[i];
            Member {
                device: dev.id.clone(),
                host: dev.host.clone(),
                sign: dev.key.public(),
                boxk: dev.boxk.clone(),
                presence: presence.map(|p| {
                    let mut key = [3u8; 33];
                    key[1..].copy_from_slice(&p);
                    PresenceKey(key)
                }),
                caps,
                status: [Status::Active, Status::Removed, Status::Replaced][status],
                via: [Via::Genesis, Via::Code, Via::Qr, Via::Recovery][via],
                added_by: by.map(id),
                added_at: at,
            }
        })
}

fn change() -> impl Strategy<Value = Change> {
    let join = prop_oneof![Just(JoinVia::Code), Just(JoinVia::Qr)];
    prop_oneof![
        Just(Change::Genesis),
        (
            0usize..6,
            join.clone(),
            hash(),
            vec("[!#-\\[\\]-~]{1,12}", 0..3)
        )
            .prop_map(|(d, via, transcript, adopts)| {
                let mut adopts: Vec<TrailId> =
                    adopts.iter().filter_map(|t| TrailId::parse(t)).collect();
                adopts.sort();
                adopts.dedup();
                Change::Add {
                    device: id(d),
                    via,
                    transcript,
                    adopts,
                }
            }),
        (0usize..6, ids(), ids(), freeze()).prop_map(|(d, cascade, keep, freeze)| {
            Change::Remove {
                device: id(d),
                cascade,
                keep,
                freeze,
            }
        }),
        Just(Change::Rotate),
        (0usize..6, caps(), caps()).prop_map(|(d, grant, revoke)| Change::Caps {
            device: id(d),
            grant,
            revoke
        }),
        (0usize..6, 0usize..6, join, hash(), freeze()).prop_map(
            |(d, o, via, transcript, freeze)| Change::Replace {
                device: id(d),
                old: id(o),
                via,
                transcript,
                freeze,
            }
        ),
        (0..=MAX_STAMP_MS, vec((0usize..6, int()), 0..3)).prop_map(|(r, items)| {
            let mut counters: Vec<Counter> = items
                .into_iter()
                .map(|(i, ictr)| Counter {
                    device: id(i),
                    ictr,
                })
                .collect();
            counters.sort_by(|a, b| a.device.cmp(&b.device));
            counters.dedup_by(|a, b| a.device == b.device);
            Change::ClockRepair { r, counters }
        }),
        (proptest::option::of(keys()), freeze()).prop_map(|(recovery, freeze)| {
            // Names and the new device follow the members in `normalize`.
            Change::Refound {
                names: Vec::new(),
                new: None,
                recovery,
                freeze,
            }
        }),
        Just(Change::LegacyOff),
        keys().prop_map(|recovery| Change::RecoverySet { recovery }),
        (hash(), int(), int()).prop_map(|(proposal, proposed_at, ends_at)| {
            Change::RecoveryConfirm {
                proposal,
                proposed_at,
                ends_at,
            }
        }),
        (
            hash(),
            vec(
                (
                    0usize..6,
                    int(),
                    hash(),
                    proptest::option::of(hash()),
                    sig()
                ),
                0..3
            )
        )
            .prop_map(|(confirm, items)| {
                let mut reports: Vec<WaitReport> = items
                    .into_iter()
                    .map(|(i, v, hash, rw, sig)| WaitReport {
                        device: id(i),
                        v,
                        hash,
                        rw,
                        sig,
                    })
                    .collect();
                reports.sort_by(|a, b| a.device.cmp(&b.device));
                reports.dedup_by(|a, b| a.device == b.device);
                Change::RecoveryFinal { confirm, reports }
            }),
        hash().prop_map(|proposal| Change::RecoveryCancel { proposal }),
    ]
}

/// Any record the decoder accepts: fields are random, and only what a record must agree
/// with itself about is set to agree.
pub(crate) fn record() -> impl Strategy<Value = GroupVersion> {
    (
        (
            int(),
            hash(),
            int(),
            any::<u64>(),
            vec(member(), 1..5),
            keys(),
        ),
        (
            proptest::option::of((proptest::option::of(hash()), int(), 0usize..6, keys())),
            proptest::option::of((any::<[u8; 32]>(), any::<[u8; 32]>(), hash(), ids())),
            (
                proptest::option::of(hash()),
                hash(),
                vec((0usize..8, vec(any::<u8>(), 1..40)), 0..4),
            ),
        ),
        (
            change(),
            (int(), hash()),
            sig(),
            any::<bool>(),
            sig(),
            0usize..6,
        ),
    )
        .prop_map(
            |(
                (v, parent, count, ms, members, recovery),
                (pending, prev, (eid, commit, boxes)),
                (change, (seen_v, seen_hash), cosig, immediate, signature, signer),
            )| {
                let mut members = members;
                members.sort_by(|a, b| a.device.cmp(&b.device));
                members.dedup_by(|a, b| a.device == b.device);
                let mut boxes: Vec<(BoxName, SealedBox)> = boxes
                    .into_iter()
                    .map(|(i, bytes)| {
                        let name = match i {
                            6 => BoxName::Recovery,
                            7 => BoxName::RecoveryPrev,
                            i => BoxName::Device(id(i)),
                        };
                        (name, SealedBox(bytes))
                    })
                    .collect();
                boxes.sort_by(|a, b| a.0.cmp(&b.0));
                boxes.dedup_by(|a, b| a.0 == b.0);
                let mut version = GroupVersion {
                    v,
                    parent: Some(parent),
                    refound: count,
                    hlc: Hlc::parse(&format!(
                        "{:013}{:04}-{:016x}",
                        ms % 10_000_000_000_000,
                        ms % 10_000,
                        ms
                    ))
                    .expect("hlc"),
                    members,
                    recovery,
                    recovery_pending: pending.map(|(proposal, v, by, recovery)| RecoveryPending {
                        proposal,
                        v,
                        by: id(by),
                        recovery,
                    }),
                    recovery_prev: prev.map(|(sign, boxk, confirm, members)| RecoveryPrev {
                        sign: SignKey(sign),
                        boxk: BoxKey::x25519(boxk),
                        confirm,
                        members,
                    }),
                    epoch: Epoch { eid, commit, boxes },
                    change,
                    seen: None,
                    signer: Signer::Device(id(signer)),
                    cosig: None,
                    sig: signature,
                };
                normalize(&mut version, seen_v, seen_hash, cosig, immediate);
                version
            },
        )
}

fn normalize(
    version: &mut GroupVersion,
    seen_v: u64,
    seen_hash: Hash,
    cosig: Signature,
    immediate: bool,
) {
    match &mut version.change {
        Change::Genesis => {
            version.v = 1;
            version.parent = None;
        }
        Change::Refound { names, new, .. } => {
            version.seen = Some(Head {
                v: seen_v,
                hash: seen_hash,
            });
            version.signer = Signer::Recovery;
            *new = version
                .members
                .iter()
                .find(|m| m.status == Status::Active && m.via == Via::Recovery)
                .map(|m| m.device.clone());
            *names = version
                .members
                .iter()
                .filter(|m| m.status == Status::Active && Some(&m.device) != new.as_ref())
                .map(|m| m.device.clone())
                .collect();
        }
        Change::RecoverySet { .. } if immediate => version.cosig = Some(cosig),
        _ => {}
    }
    if !matches!(version.change, Change::Genesis) && version.v < 2 {
        version.v = 2;
    }
}

fn valid_records() -> Vec<Vec<u8>> {
    let (chains, cases) = committed();
    let mut out: Vec<Vec<u8>> = chains
        .into_iter()
        .flat_map(|(_, records)| records)
        .collect();
    out.extend(
        cases
            .into_iter()
            .filter(|(_, _, _, expect)| expect == "valid" || expect.starts_with("not-judged"))
            .map(|(_, _, record, _)| record),
    );
    out.sort();
    out.dedup();
    out
}

/// A version and what it signs, computed once.
struct Signed {
    version: GroupVersion,
    input: Vec<u8>,
}

impl Signed {
    fn of(record: &[u8]) -> Signed {
        let version = decode(record).expect("valid record decodes");
        Signed {
            input: version.signature_input(&Hash::EMPTY),
            version,
        }
    }
}

/// A one-byte change that decodes must change what is signed. The two exceptions are
/// the fields outside the signature input: `sig` itself, and a re-founding's `parent` and
/// `v`, which the relay fills in; those change the record's bytes and so its hash.
fn assert_mutant_differs(original: &Signed, mutated: &[u8]) {
    let Ok(changed) = decode(mutated) else {
        return;
    };
    let original_version = &original.version;
    assert_ne!(&changed, original_version);
    if changed.signature_input(&Hash::EMPTY) == original.input {
        let refound = matches!(original_version.change, Change::Refound { .. });
        let outside = changed.sig != original_version.sig
            || (refound
                && (changed.parent != original_version.parent || changed.v != original_version.v));
        assert!(outside, "{}", String::from_utf8_lossy(mutated));
    }
}

/// The genesis, a removal with a cascade and freeze, and a re-founding that brings a device
/// and new recovery keys: between them every field type of the kinds the rules cover.
fn picked() -> Vec<Vec<u8>> {
    let kinds: [fn(&Change) -> bool; 3] = [
        |c| matches!(c, Change::Genesis),
        |c| matches!(c, Change::Remove { cascade, .. } if !cascade.is_empty()),
        |c| {
            matches!(
                c,
                Change::Refound {
                    new: Some(_),
                    recovery: Some(_),
                    ..
                }
            )
        },
    ];
    let records = valid_records();
    // The shortest record of each kind.
    kinds
        .iter()
        .filter_map(|kind| {
            records
                .iter()
                .filter(|r| kind(&decode(r).expect("valid").change))
                .min_by_key(|r| r.len())
                .cloned()
        })
        .collect()
}

// Every position of three records gets one changed byte: a bit flip at even positions and a
// printable replacement at odd ones, both varied by position. The decoder accepts only
// canonical bytes (the properties below), so two accepted byte strings never decode to one
// record; this checks that the record a changed byte yields differs where it is signed.
#[test]
fn a_changed_byte_in_a_signed_record_fails_or_changes_what_is_signed() {
    let pick = picked();
    assert!(pick.len() >= 3, "{}", pick.len());
    for record in &pick {
        let original = Signed::of(record);
        let mut mutated = record.clone();
        for i in 0..record.len() {
            let byte = record[i];
            let replacement = if i % 2 == 0 {
                byte ^ (1 << ((i / 2) % 8))
            } else {
                let printable = 0x20 + ((usize::from(byte) + i * 7) % 95) as u8;
                if printable == byte {
                    printable + 1
                } else {
                    printable
                }
            };
            mutated[i] = replacement;
            assert_mutant_differs(&original, &mutated);
            mutated[i] = byte;
        }
    }
}

// The same for every record of the fixture under 8 KB (all but the two large adoptions),
// every position, and every printable byte, 0x20 to 0x7E (the only bytes that can decode). A
// few minutes; run by hand when the format changes.
#[test]
#[ignore = "exhaustive; run by hand when the record format changes"]
fn every_printable_byte_at_every_position_of_every_valid_record() {
    for record in valid_records().into_iter().filter(|r| r.len() < 8192) {
        let original = Signed::of(&record);
        let mut mutated = record.clone();
        for i in 0..record.len() {
            let byte = record[i];
            for replacement in 0x20u8..=0x7e {
                if replacement != byte {
                    mutated[i] = replacement;
                    assert_mutant_differs(&original, &mutated);
                }
            }
            mutated[i] = byte;
        }
    }
}

// A control byte, DEL, or a byte that starts a UTF-8 sequence is never part of a record, and
// a space, which strings admit, is accepted by none of this record's fields and refused as
// whitespace between tokens. Checked at every position of the genesis.
#[test]
fn whitespace_control_and_non_ascii_bytes_never_decode() {
    let record = &picked()[0];
    for i in 0..record.len() {
        for byte in [0x00, 0x09, 0x20, 0x7f, 0xc3] {
            let mut mutated = record.clone();
            mutated[i] = byte;
            assert!(decode_unguarded(&mutated).is_err());
        }
    }
}

fn valid_record() -> impl Strategy<Value = Vec<u8>> {
    let records = valid_records();
    (0..records.len()).prop_map(move |i| records[i].clone())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn decode_reads_back_what_encode_writes(version in record()) {
        let bytes = version.encode();
        prop_assert_eq!(decode_unguarded(&bytes), Ok(version.clone()));
        prop_assert_eq!(decode(&bytes), Ok(version));
    }

    // Without the final comparison, so the property holds by the rules themselves.
    #[test]
    fn accepted_bytes_are_their_own_encoding(
        version in record(),
        edits in vec((any::<prop::sample::Index>(), any::<u8>()), 1..4),
    ) {
        let mut bytes = version.encode();
        for (at, byte) in edits {
            let i = at.index(bytes.len());
            bytes[i] = byte;
        }
        if let Ok(decoded) = decode_unguarded(&bytes) {
            prop_assert_eq!(decoded.encode(), bytes);
        }
    }

    // Any record of the fixture, any position, any byte.
    #[test]
    fn any_changed_byte_of_a_valid_record_fails_or_changes_what_is_signed(
        record in valid_record(),
        at in any::<prop::sample::Index>(),
        byte in any::<u8>(),
    ) {
        let original = Signed::of(&record);
        let mut mutated = record.clone();
        let i = at.index(record.len());
        prop_assume!(mutated[i] != byte);
        mutated[i] = byte;
        assert_mutant_differs(&original, &mutated);
    }

    #[test]
    fn arbitrary_bytes_never_panic(bytes in vec(any::<u8>(), 0..512)) {
        let _ = decode(&bytes);
    }

    #[test]
    fn spliced_records_never_panic(
        a in record(),
        b in record(),
        cut in any::<prop::sample::Index>(),
        cut2 in any::<prop::sample::Index>(),
    ) {
        let (a, b) = (a.encode(), b.encode());
        let mut bytes = a[..cut.index(a.len())].to_vec();
        bytes.extend_from_slice(&b[cut2.index(b.len())..]);
        if let Ok(decoded) = decode_unguarded(&bytes) {
            prop_assert_eq!(decoded.encode(), bytes);
        }
    }
}
