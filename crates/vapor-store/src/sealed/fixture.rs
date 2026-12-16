// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Synthetic authors for test builds. Never reuse these public test seeds.
use super::{Advertisement, DeviceKeys, Writer};
use vapor_device::{Cap, Chain, Hash, Hlc, HostId, JoinVia, RecoveryKeys, ServedAt};

pub fn clock(n: u64) -> Hlc {
    Hlc::parse(&format!("{n:013}0000-1111111111111111")).unwrap()
}

/// Wire packets for the client and Wasm verifier. Only the signed legacy
/// cutoff requires the previous head's capability statements in this fixture.
pub fn packets(chain: &Chain, cutoff: &[Advertisement]) -> Vec<Vec<u8>> {
    chain
        .versions()
        .iter()
        .map(|v| {
            let record = String::from_utf8(v.version().encode()).unwrap();
            let ads = if matches!(v.version().change, vapor_device::Change::LegacyOff) {
                cutoff
            } else {
                &[]
            };
            serde_json::to_vec(&serde_json::json!({
                "record":record, "advertisements":ads
            }))
            .unwrap()
        })
        .collect()
}

pub fn pair() -> (Chain, DeviceKeys, DeviceKeys) {
    let first = DeviceKeys::from_seeds(&[1; 32], &[2; 32]).unwrap();
    let second = DeviceKeys::from_seeds(&[3; 32], &[4; 32]).unwrap();
    let recovery = DeviceKeys::from_seeds(&[5; 32], &[6; 32]).unwrap();
    let group = first
        .found(
            HostId::parse("host_11111111111111111111111111111111").unwrap(),
            RecoveryKeys {
                sign: recovery.sign_key(),
                boxk: recovery.box_key(),
            },
            clock(1),
            ServedAt(1),
        )
        .unwrap();
    let peer = second.participant(
        HostId::parse("host_22222222222222222222222222222222").unwrap(),
        vec![Cap::Approves, Cap::FullReplica],
    );
    let chain = Writer::new(&group, &first)
        .unwrap()
        .enroll(
            peer,
            JoinVia::Qr,
            Hash::of(b"verified synthetic join"),
            clock(2),
            ServedAt(2),
        )
        .unwrap();
    (chain, first, second)
}

pub fn cutover_pair() -> (Chain, DeviceKeys, DeviceKeys) {
    let (chain, a, b) = pair();
    let leader = Writer::new(&chain, &a).unwrap();
    let peer = Writer::new(&chain, &b).unwrap();
    let ads = [leader.advertise(), peer.advertise()];
    let cutoff = leader.end_legacy(&ads, clock(3), ServedAt(3)).unwrap();
    (cutoff, a, b)
}

/// With --nocapture this prints one JSON line for the isolated relay test.
/// Each run generates fresh X-Wing ciphertexts. No private key leaves the test.
#[test]
fn sealed_group_wire_for_relay() {
    use serde_json::json;
    use vapor_device::{Change, Freeze, GroupVersion};
    fn wire(v: &GroupVersion) -> String {
        String::from_utf8(v.encode()).unwrap()
    }
    let (pair, a, b) = pair();
    let leader = Writer::new(&pair, &a).unwrap();
    let peer = Writer::new(&pair, &b).unwrap();
    let ads = [leader.advertise(), peer.advertise()];
    let cutoff = leader.end_legacy(&ads, clock(3), ServedAt(3)).unwrap();
    let signer = Writer::new(&cutoff, &a).unwrap();
    let rotate = signer.rotate(clock(4), ServedAt(4)).unwrap();
    let writer = Writer::new(&rotate, &a).unwrap();
    let remove = |writer: &Writer<'_>, t| {
        writer
            .remove(
                b.device(),
                vec![Freeze {
                    device: b.device(),
                    ictr: 0,
                    ihash: Hash::EMPTY,
                }],
                clock(t),
                ServedAt(t),
            )
            .unwrap()
    };
    let removed = remove(&writer, 5);
    let extra = DeviceKeys::from_seeds(&[7; 32], &[8; 32]).unwrap();
    let added = signer
        .enroll(
            extra.participant(
                HostId::parse("host_33333333333333333333333333333333").unwrap(),
                vec![Cap::PartialReplica],
            ),
            JoinVia::Qr,
            Hash::of(b"join"),
            clock(4),
            ServedAt(4),
        )
        .unwrap();
    let approvals = [&a, &b, &extra].map(|dev| Writer::new(&added, dev).unwrap().advertise());
    let first_cut = remove(&Writer::new(&added, &a).unwrap(), 5);
    let last_cut = Writer::new(&first_cut, &a)
        .unwrap()
        .remove(
            extra.device(),
            vec![Freeze {
                device: extra.device(),
                ictr: 0,
                ihash: Hash::EMPTY,
            }],
            clock(6),
            ServedAt(6),
        )
        .unwrap();
    let change = |mut record: GroupVersion, change: Change| {
        record.change = change;
        record.sig = a.sign(&record.signature_input(&pair.group_id()));
        wire(&record)
    };
    let mut readd = pair.head().version().clone();
    readd.v = 6;
    readd.parent = Some(removed.head().hash());
    readd.epoch.eid = Some(removed.head().epoch_id());
    readd.epoch.commit = removed.head().version().epoch.commit;
    readd
        .members
        .iter_mut()
        .find(|m| m.device == b.device())
        .unwrap()
        .added_at = 6;
    readd.sig = a.sign(&readd.signature_input(&pair.group_id()));
    let mut changed = cutoff.head().version().clone();
    changed
        .members
        .iter_mut()
        .find(|m| m.device == b.device())
        .unwrap()
        .caps
        .push(Cap::PartialReplica);
    let unsupported = change(
        changed,
        Change::Caps {
            device: b.device(),
            grant: vec![Cap::PartialReplica],
            revoke: vec![],
        },
    );
    let recovery = change(
        cutoff.head().version().clone(),
        Change::RecoveryCancel {
            proposal: Hash::of(b"proposal"),
        },
    );
    let mut full = rotate.clone();
    let mut rounds = vec![];
    for n in 5..=31 {
        full = Writer::new(&full, &a)
            .unwrap()
            .rotate(clock(n), ServedAt(n))
            .unwrap();
        rounds.push(wire(full.head().version()));
    }
    let end = Writer::new(&full, &a).unwrap();
    let overflow = end.rotate(clock(32), ServedAt(32)).unwrap();
    let last = remove(&end, 32);
    let output = json!({
        "genesis":wire(pair.versions()[0].version()),
        "join":wire(pair.head().version()), "cutoff":wire(cutoff.head().version()), "ads":ads,
        "add":wire(added.head().version()), "approvals":approvals,
        "firstCut":wire(first_cut.head().version()), "lastCut":wire(last_cut.head().version()),
        "rotate":wire(rotate.head().version()), "remove":wire(removed.head().version()),
        "readd":wire(&readd), "unsupported":unsupported, "recovery":recovery,
        "rotations":rounds, "overflow":wire(overflow.head().version()), "last":wire(last.head().version()),
        "group":leader.group_id(),"pairHead":leader.head(), "postHead":signer.head(),
        "epoch":writer.key_epoch(), "stamp":leader.stamp_suffix()
    });
    println!("group-fixture {output}");
}
