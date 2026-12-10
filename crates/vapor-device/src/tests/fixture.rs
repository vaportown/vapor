// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The shared fixture `crates/vapor-proto/fixtures/group-v1.json`: chains of valid versions
//! and cases judged after them, each with its expected outcome. The relay's repository reads
//! the same bytes. This module generates the file, checks the committed copy is exactly what
//! it generates and carries the pinned digest, runs every case, and turns each check off in
//! turn to show some case notices (the mutation check).

use super::build::*;
use crate::canon::Value;
use crate::check::{Check, OFF};
use crate::record::hex;
use crate::*;

const FIXTURE: &[u8] = include_bytes!("../../../vapor-proto/fixtures/group-v1.json");
const FIXTURE_SHA256: &str = "a9f3cd14e7557f85940262c87a40b924244974fd3a14eff5e7255a36230a2660";
const FIXTURE_PATH: &str = "../vapor-proto/fixtures/group-v1.json";
const ENCODING_ONLY: &str = "encoding only, rules not implemented";

pub(crate) struct Chain {
    pub(crate) name: &'static str,
    pub(crate) versions: Vec<GroupVersion>,
}

pub(crate) struct Case {
    pub(crate) name: String,
    pub(crate) chain: &'static str,
    pub(crate) record: Vec<u8>,
    pub(crate) expect: String,
    pub(crate) note: Option<&'static str>,
    /// For a valid case, the active devices it leaves frozen at counter 0, as ids.
    pub(crate) frozen: Vec<String>,
}

fn text(version: &GroupVersion) -> Vec<u8> {
    version.encode()
}

/// The record's text with one top-level field's value replaced by `with`, written as is.
fn with_field(version: &GroupVersion, field: &str, with: &str) -> Vec<u8> {
    let Value::Obj(pairs) = version.value(&[]) else {
        unreachable!()
    };
    let mut out = b"{".to_vec();
    for (i, (key, value)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.extend_from_slice(format!("\"{key}\":").as_bytes());
        if key == field {
            out.extend_from_slice(with.as_bytes());
        } else {
            value.write(&mut out);
        }
    }
    out.push(b'}');
    out
}

fn top_pairs(version: &GroupVersion) -> Vec<(String, Value)> {
    match version.value(&[]) {
        Value::Obj(pairs) => pairs,
        _ => unreachable!(),
    }
}

fn replace_once(bytes: &[u8], from: &str, to: &str) -> Vec<u8> {
    let text = String::from_utf8(bytes.to_vec()).expect("ascii");
    assert_eq!(text.matches(from).count(), 1, "{from}");
    text.replacen(from, to, 1).into_bytes()
}

pub(crate) fn chains_and_cases() -> (Vec<Chain>, Vec<Case>) {
    let cast = Cast::new();
    let c = &cast;
    let phone_caps = [Cap::AppKeys, Cap::Approves];

    // base: Mac 1 founds the group, adds the phone by code, and the phone adds Mac 2 by QR.
    let g = genesis(c);
    let v2 = add(&g, &c.mac1, &c.phone, &phone_caps, JoinVia::Code);
    let v3 = add(&v2, &c.phone, &c.mac2, &[Cap::Approves], JoinVia::Qr);
    // base4: Mac 1 adds a Linux host without approval rights.
    let v4l = add(
        &v3,
        &c.mac1,
        &c.linux,
        &[Cap::FullReplica, Cap::RunsSessions],
        JoinVia::Code,
    );
    // removed: the phone removes Mac 1 (the design's first case).
    let v4r = remove(&v3, &c.phone, &c.mac1.id, &[], &[]);
    // rotated: Mac 1 rotates instead; a device here has not seen the removal.
    let v4o = rotate(&v3, &c.mac1);
    // refounded: on the removed chain, the recovery key re-founds naming the phone and Mac 2.
    let v5f = refound(
        &v4r,
        &v4r,
        &c.recovery,
        &[&c.phone.id, &c.mac2.id],
        None,
        None,
    );
    // replaced: the phone restored from a backup comes back as a new incarnation.
    let v4p = replace(&v3, &c.mac1, &c.phone.id, &c.phone2, &phone_caps);
    // deep: Mac 2 (added by the phone) adds the Linux host, so removing the phone cascades
    // through two adders.
    let v4d = add(&v3, &c.mac2, &c.linux, &[Cap::Approves], JoinVia::Code);
    // adopted: two copies that each adopt 256 trail ids of the longest length.
    let adopting = |parent: &GroupVersion, by: &Dev, new: &Dev, tag: &str| {
        let mut v = add(parent, by, new, &[Cap::FullReplica], JoinVia::Code);
        if let Change::Add { adopts, .. } = &mut v.change {
            *adopts = (0..MAX_ADOPTS)
                .map(|i| TrailId::parse(&format!("{tag}{i:04}{}", "t".repeat(123))).unwrap())
                .collect();
        }
        sign(v, &by.key)
    };
    let v4a = adopting(&v3, &c.mac1, &c.linux, "a");
    let v5a = adopting(&v4a, &c.mac1, &c.fresh, "b");
    // skipped: the device held the rotated chain and accepted the relay's re-founding across
    // the fork, so it holds no version between the genesis stretch and the re-founding.
    // forgot: the device held the Linux host; the re-founding it accepted across the fork
    // does not list it, so the Linux host's id is forgotten.
    let v5x = refound(
        &v4o,
        &v4o,
        &c.recovery,
        &[&c.phone.id, &c.mac2.id],
        None,
        None,
    );
    // forgot-later: one more version after the forgetting.
    let v6x = legacy_off(&v5x, &c.phone);
    // forgot-across: the relay's chain rotated after the forgetting and was re-founded from
    // it; this device meets that across the fork with `seen` held.
    let b6x = rotate(&v5x, &c.mac2);
    let v7x = refound(
        &b6x,
        &v5x,
        &c.recovery,
        &[&c.phone.id, &c.mac2.id],
        None,
        None,
    );
    // revoked: Mac 1 revokes the phone's app keys after version 3.
    let v4c = caps(&v3, &c.mac1, &c.phone.id, &[], &[Cap::AppKeys]);
    // The relay's other fork, where the Linux host stayed and Mac 1 rotated.
    let v5l = rotate(&v4l, &c.mac1);

    let chains = vec![
        Chain {
            name: "empty",
            versions: vec![],
        },
        Chain {
            name: "base",
            versions: vec![g.clone(), v2.clone(), v3.clone()],
        },
        Chain {
            name: "base-linux",
            versions: vec![g.clone(), v2.clone(), v3.clone(), v4l.clone()],
        },
        Chain {
            name: "removed",
            versions: vec![g.clone(), v2.clone(), v3.clone(), v4r.clone()],
        },
        Chain {
            name: "rotated",
            versions: vec![g.clone(), v2.clone(), v3.clone(), v4o.clone()],
        },
        Chain {
            name: "refounded",
            versions: vec![g.clone(), v2.clone(), v3.clone(), v4r.clone(), v5f.clone()],
        },
        Chain {
            name: "replaced",
            versions: vec![g.clone(), v2.clone(), v3.clone(), v4p.clone()],
        },
        Chain {
            name: "deep",
            versions: vec![g.clone(), v2.clone(), v3.clone(), v4d.clone()],
        },
        Chain {
            name: "adopted",
            versions: vec![g.clone(), v2.clone(), v3.clone(), v4a.clone(), v5a.clone()],
        },
        Chain {
            name: "skipped",
            versions: vec![g.clone(), v2.clone(), v3.clone(), v4o.clone(), v5f.clone()],
        },
        Chain {
            name: "forgot-later",
            versions: vec![
                g.clone(),
                v2.clone(),
                v3.clone(),
                v4l.clone(),
                v5x.clone(),
                v6x.clone(),
            ],
        },
        Chain {
            name: "forgot-across",
            versions: vec![
                g.clone(),
                v2.clone(),
                v3.clone(),
                v4l.clone(),
                v5x.clone(),
                v6x.clone(),
                v7x.clone(),
            ],
        },
        Chain {
            name: "revoked",
            versions: vec![g.clone(), v2.clone(), v3.clone(), v4c.clone()],
        },
        Chain {
            name: "forgot",
            versions: vec![g.clone(), v2.clone(), v3.clone(), v4l.clone(), v5x.clone()],
        },
    ];

    let mut cases = Vec::new();
    let mut case = |name: &str, chain: &'static str, record: Vec<u8>, expect: &str| {
        cases.push(Case {
            name: name.to_owned(),
            chain,
            record,
            expect: expect.to_owned(),
            note: None,
            frozen: Vec::new(),
        });
    };

    // Valid versions of every kind the rules cover.
    case("genesis/valid", "empty", text(&g), "valid");
    case(
        "add/code",
        "base",
        text(&add(
            &v3,
            &c.mac1,
            &c.linux,
            &[Cap::FullReplica],
            JoinVia::Code,
        )),
        "valid",
    );
    {
        let mut copy = add(&v3, &c.mac1, &c.linux, &[Cap::FullReplica], JoinVia::Qr);
        if let Change::Add { adopts, .. } = &mut copy.change {
            *adopts = vec![
                TrailId::parse("trl_01a").unwrap(),
                TrailId::parse("trl_01b").unwrap(),
            ];
        }
        let entry = copy
            .members
            .iter_mut()
            .find(|m| m.device == c.linux.id)
            .unwrap();
        entry.presence = Some(PresenceKey([2; 33]));
        case(
            "add/a-copy-that-adopts-trails",
            "base",
            text(&sign(copy, &c.mac1.key)),
            "valid",
        );
    }
    case("remove/target-only", "base", text(&v4r), "valid");
    case(
        "remove/cascade",
        "base",
        text(&remove(&v3, &c.mac1, &c.phone.id, &[&c.mac2.id], &[])),
        "valid",
    );
    case(
        "remove/cascade-kept",
        "base",
        text(&remove(
            &v3,
            &c.mac1,
            &c.phone.id,
            &[&c.mac2.id],
            &[&c.mac2.id],
        )),
        "valid",
    );
    case(
        "remove/leaving-without-approval",
        "base-linux",
        text(&remove(&v4l, &c.linux, &c.linux.id, &[], &[])),
        "valid",
    );
    case("rotate/valid", "base", text(&rotate(&v3, &c.mac2)), "valid");
    case(
        "caps/grant",
        "base",
        text(&caps(&v3, &c.mac1, &c.mac2.id, &[Cap::FullReplica], &[])),
        "valid",
    );
    case(
        "caps/revoke",
        "base",
        text(&caps(&v3, &c.mac1, &c.mac2.id, &[], &[Cap::Approves])),
        "valid",
    );
    case("replace/new-epoch", "base", text(&v4p), "valid");
    {
        // Every replacement starts an epoch: nothing in the record shows where the old key
        // lived.
        let mut carried_on = replace(&v3, &c.mac1, &c.phone.id, &c.phone2, &phone_caps);
        carried_on.epoch = carried(&v3, &[&c.phone2.id]);
        case(
            "replace/epoch-carried",
            "base",
            text(&sign(carried_on, &c.mac1.key)),
            "invalid:epoch-start",
        );
        let mut unfrozen = replace(&v3, &c.mac1, &c.phone.id, &c.phone2, &phone_caps);
        if let Change::Replace { freeze, .. } = &mut unfrozen.change {
            freeze.clear();
        }
        case(
            "replace/freeze-left-out",
            "base",
            text(&sign(unfrozen, &c.mac1.key)),
            "invalid:freeze-differs",
        );
        case(
            "replace/the-signer-itself",
            "base",
            text(&replace(
                &v3,
                &c.mac1,
                &c.mac1.id,
                &c.mac1.incarnation("mac1 restored"),
                &[Cap::Approves],
            )),
            "invalid:replaces-signer",
        );
        // The restored device's entry must keep the old entry's host.
        case(
            "replace/takes-another-host",
            "base",
            text(&replace(&v3, &c.mac1, &c.phone.id, &c.fresh, &phone_caps)),
            "invalid:members-differ",
        );
    }
    // A device leaving on its own takes nothing with it: the phone added Mac 2, which stays.
    case(
        "remove/leaving-keeps-what-it-added",
        "base",
        text(&remove(&v3, &c.phone, &c.phone.id, &[], &[])),
        "valid",
    );
    case(
        "remove/leaving-with-a-cascade",
        "base",
        text(&remove(&v3, &c.phone, &c.phone.id, &[&c.mac2.id], &[])),
        "invalid:cascade-differs",
    );
    // The cascade follows the line of adders through more than one step.
    case(
        "remove/cascade-through-two-adders",
        "deep",
        text(&remove(
            &v4d,
            &c.mac1,
            &c.phone.id,
            &[&c.mac2.id, &c.linux.id],
            &[],
        )),
        "valid",
    );
    case(
        "remove/cascade-of-direct-additions-only",
        "deep",
        text(&remove(&v4d, &c.mac1, &c.phone.id, &[&c.mac2.id], &[])),
        "invalid:cascade-differs",
    );
    // Adopted trail ids live in the change that records them, so two large adoptions leave
    // room for any later version.
    case(
        "size/remove-after-two-large-adoptions",
        "adopted",
        text(&remove(&v5a, &c.mac1, &c.linux.id, &[], &[])),
        "valid",
    );
    case(
        "size/rotate-after-two-large-adoptions",
        "adopted",
        text(&rotate(&v5a, &c.mac1)),
        "valid",
    );
    case(
        "size/refound-after-two-large-adoptions",
        "adopted",
        text(&refound(&v5a, &v5a, &c.recovery, &[&c.mac1.id], None, None)),
        "valid",
    );
    case(
        "clock-repair/valid",
        "base",
        text(&clock_repair(&v3, &c.mac1)),
        "valid",
    );
    case(
        "legacy-off/valid",
        "base",
        text(&legacy_off(&v3, &c.mac1)),
        "valid",
    );
    case("refound/valid", "removed", text(&v5f), "valid");
    case(
        "refound/new-device-and-recovery-keys",
        "removed",
        text(&refound(
            &v4r,
            &v4r,
            &c.recovery,
            &[&c.mac2.id],
            Some(&c.fresh),
            Some(c.recovery2_keys()),
        )),
        "valid",
    );
    case(
        "refound/names-a-removed-device",
        "removed",
        text(&refound(
            &v4r,
            &v4r,
            &c.recovery,
            &[&c.mac1.id, &c.phone.id, &c.mac2.id],
            None,
            None,
        )),
        "valid",
    );
    // Step 1's exception: the device holds the rotated chain; the relay's chain removed Mac 1
    // and was re-founded. The re-founding does not extend this device's head and is accepted.
    case(
        "refound/across-a-different-chain",
        "rotated",
        text(&v5f),
        "valid",
    );
    case("refound/replayed", "refounded", text(&v5f), "invalid:count");
    // The count is exactly one more than the parent's in order, and at most 64 above the
    // highest accepted across a fork.
    {
        let counted = |count: u64| {
            let mut r = v5f.clone();
            r.refound = count;
            text(&sign(r, &c.recovery))
        };
        case(
            "refound/count-two-ahead",
            "removed",
            counted(2),
            "invalid:count",
        );
        case(
            "refound/count-at-the-largest-integer",
            "removed",
            counted(MAX_INTEGER),
            "invalid:count",
        );
        case(
            "refound/across-count-sixty-four-ahead",
            "rotated",
            counted(64),
            "valid",
        );
        case(
            "refound/across-count-sixty-five-ahead",
            "rotated",
            counted(65),
            "invalid:count",
        );
    }
    {
        // `seen` names version 3 by a hash this chain does not have there.
        let mut off = refound(&v4r, &v4r, &c.recovery, &[&c.phone.id], None, None);
        off.seen = Some(Head {
            v: 3,
            hash: Hash([3; 32]),
        });
        case(
            "refound/seen-off-the-chain",
            "removed",
            text(&sign(off, &c.recovery)),
            "invalid:seen-off-chain",
        );
        // Across a fork the head's version never goes back.
        let mut back = v5f.clone();
        back.v = 4;
        back.parent = Some(Hash([4; 32]));
        case(
            "refound/across-not-forward",
            "rotated",
            text(&back),
            "invalid:not-forward",
        );
        // Made at version 2, which this device holds, and put after a head it does not
        // hold: the record must keep every entry this device has, and it leaves out Mac 2.
        let mut stale = refound(&v2, &v2, &c.recovery, &[&c.phone.id], None, None);
        stale.v = 5;
        stale.parent = Some(Hash([5; 32]));
        case(
            "refound/across-erases-an-entry",
            "removed",
            text(&stale),
            "invalid:members-differ",
        );
        // `seen` is not on this device's chain, and the record names Mac 1, which this
        // device holds as removed, active again.
        case(
            "refound/across-names-a-removed-device-back",
            "removed",
            text(&refound(
                &v4o,
                &v4o,
                &c.recovery,
                &[&c.mac1.id, &c.phone.id, &c.mac2.id],
                None,
                None,
            )),
            "invalid:members-differ",
        );
        // `seen` is not on this device's chain and the record does not list the Linux host
        // this device added: accepted, and the entry is returned to the caller as forgotten.
        case(
            "refound/across-forgets-an-entry-it-does-not-list",
            "base-linux",
            text(&refound(
                &v4o,
                &v4o,
                &c.recovery,
                &[&c.phone.id, &c.mac2.id],
                None,
                None,
            )),
            "valid",
        );
        // Across a fork the new device's entry is checked as in order: here its added_at.
        let mut late = refound(&v4r, &v4r, &c.recovery, &[&c.mac2.id], Some(&c.fresh), None);
        if let Some(m) = late.members.iter_mut().find(|m| m.device == c.fresh.id) {
            m.added_at = 9;
        }
        case(
            "refound/across-new-device-entry",
            "rotated",
            text(&sign(late, &c.recovery)),
            "invalid:members-differ",
        );
        // A re-founding clears a pending recovery key change.
        let mut pending = refound(&v4r, &v4r, &c.recovery, &[&c.phone.id], None, None);
        pending.recovery_pending = Some(RecoveryPending {
            proposal: None,
            v: 5,
            by: c.phone.id.clone(),
            recovery: c.recovery2_keys(),
        });
        case(
            "refound/leaves-a-pending-change",
            "removed",
            text(&sign(pending, &c.recovery)),
            "invalid:recovery-differs",
        );
    }
    {
        // Across a fork with `seen` held: made at version 3, which the rotated chain holds,
        // and put after the removal this device never saw.
        let held = refound(
            &v4r,
            &v3,
            &c.recovery,
            &[&c.phone.id, &c.mac2.id],
            None,
            None,
        );
        case("refound/across-seen-held", "rotated", text(&held), "valid");
        let edited = |record: &GroupVersion, id: &DeviceId, edit: &dyn Fn(&mut Member)| {
            let mut r = record.clone();
            edit(r.members.iter_mut().find(|m| &m.device == id).unwrap());
            text(&sign(r, &c.recovery))
        };
        // A re-founding never grants a capability, on any path.
        let grant = |m: &mut Member| m.caps = vec![Cap::AppKeys, Cap::Approves, Cap::RunsSessions];
        case(
            "refound/across-seen-held-grants-a-capability",
            "rotated",
            edited(&held, &c.mac2.id, &grant),
            "invalid:members-differ",
        );
        case(
            "refound/across-grants-a-capability",
            "rotated",
            edited(&v5f, &c.mac2.id, &grant),
            "invalid:members-differ",
        );
        // Every entry keeps its host, named or not.
        let moved = |m: &mut Member| m.host = HostId::parse(&format!("host_{:032x}", 7)).unwrap();
        case(
            "refound/across-moves-a-named-host",
            "rotated",
            edited(&v5f, &c.phone.id, &moved),
            "invalid:members-differ",
        );
        case(
            "refound/across-moves-an-unnamed-host",
            "rotated",
            edited(&v5f, &c.mac1.id, &moved),
            "invalid:members-differ",
        );
        // With `seen` held the freeze is judged against it, across as in order.
        let mut unfrozen = held.clone();
        if let Change::Refound { freeze, .. } = &mut unfrozen.change {
            freeze.clear();
        }
        case(
            "refound/across-seen-held-freeze-left-out",
            "rotated",
            text(&sign(unfrozen, &c.recovery)),
            "invalid:freeze-differs",
        );
        // A named device this device holds in no state is not the newcomer: a split.
        let mut stranger = refound(
            &v4r,
            &v4r,
            &c.recovery,
            &[&c.phone.id, &c.mac2.id],
            Some(&c.fresh),
            None,
        );
        if let Change::Refound { names, new, .. } = &mut stranger.change {
            *names = vec![c.fresh.id.clone(), c.mac2.id.clone(), c.phone.id.clone()];
            names.sort();
            *new = None;
        }
        if let Some(m) = stranger.members.iter_mut().find(|m| m.device == c.fresh.id) {
            m.via = Via::Code;
            m.added_by = Some(c.phone.id.clone());
        }
        case(
            "refound/across-names-a-device-it-never-held",
            "rotated",
            text(&sign(stranger, &c.recovery)),
            "invalid:refound-not-member",
        );
        // In order, the freeze is judged against `seen`, not the parent: the Linux host
        // joined after `seen` and needs no freeze entry; Mac 1, active at `seen` and removed
        // before the parent, needs one.
        case(
            "refound/over-a-device-added-after-seen",
            "base-linux",
            text(&refound(
                &v4l,
                &v3,
                &c.recovery,
                &[&c.phone.id, &c.mac2.id],
                None,
                None,
            )),
            "valid",
        );
        case(
            "refound/over-a-removal-after-seen",
            "removed",
            text(&refound(
                &v4r,
                &v3,
                &c.recovery,
                &[&c.phone.id, &c.mac2.id],
                None,
                None,
            )),
            "valid",
        );
        // In order with `seen` in a stretch this device skipped: `members` is recomputed
        // from the parent as usual, and only the freeze is relaxed.
        let skipped = refound(
            &v5f,
            &v3,
            &c.recovery,
            &[&c.phone.id, &c.mac2.id],
            None,
            None,
        );
        case("refound/seen-skipped", "skipped", text(&skipped), "valid");
        let mut erased = skipped.clone();
        erased.members.retain(|m| m.device != c.mac1.id);
        erased.epoch = new_epoch(erased.v, &erased.members, false);
        case(
            "refound/seen-skipped-erases-an-entry",
            "skipped",
            text(&sign(erased, &c.recovery)),
            "invalid:members-differ",
        );
        // A version after a re-founding carries the re-founding's epoch id, which is the
        // hash of its signature input, not its own hash.
        case(
            "refound/next-carries-its-epoch-id",
            "refounded",
            text(&legacy_off(&v5f, &c.phone)),
            "valid",
        );
        let mut by_hash = legacy_off(&v5f, &c.phone);
        by_hash.epoch.eid = Some(v5f.hash());
        case(
            "refound/next-carries-its-hash",
            "refounded",
            text(&sign(by_hash, &c.phone.key)),
            "invalid:epoch-carried",
        );
        // A forgotten id is never added again, by any kind.
        case(
            "add/a-forgotten-device",
            "forgot",
            text(&add(
                &v5x,
                &c.phone,
                &c.linux,
                &[Cap::Approves],
                JoinVia::Code,
            )),
            "invalid:device-known",
        );
        case(
            "refound/new-device-forgotten",
            "forgot",
            text(&refound(
                &v5x,
                &v5x,
                &c.recovery,
                &[&c.phone.id],
                Some(&c.linux),
                None,
            )),
            "invalid:device-known",
        );
        // The list outlasts the version that made it.
        case(
            "add/a-forgotten-device-versions-later",
            "forgot-later",
            text(&add(
                &v6x,
                &c.phone,
                &c.linux,
                &[Cap::Approves],
                JoinVia::Code,
            )),
            "invalid:device-known",
        );
        // Any version listing a forgotten id is invalid, in any status: here a re-founding
        // from the relay's other fork lists the Linux host as removed.
        let mut relisted = refound(
            &v5l,
            &v5l,
            &c.recovery,
            &[&c.phone.id, &c.mac2.id],
            None,
            None,
        );
        relisted.refound = 2;
        case(
            "refound/across-lists-a-forgotten-device",
            "forgot",
            text(&sign(relisted.clone(), &c.recovery)),
            "invalid:device-known",
        );
        // The same re-founding without the Linux host's entry is accepted: the list is what
        // refuses it.
        relisted.members.retain(|m| m.device != c.linux.id);
        case(
            "refound/across-after-forgetting",
            "forgot",
            text(&sign(relisted, &c.recovery)),
            "valid",
        );
        // Across a fork, an entry this device holds that the record lists but does not name
        // keeps every field but its status: a removed device gains no capability to carry
        // into a later version that names it.
        let over_removal = refound(
            &v4o,
            &v3,
            &c.recovery,
            &[&c.phone.id, &c.mac2.id],
            None,
            None,
        );
        case(
            "refound/across-seen-held-over-a-removal",
            "removed",
            text(&over_removal),
            "valid",
        );
        let all = |m: &mut Member| {
            m.caps = vec![Cap::AppKeys, Cap::Approves, Cap::RunsSessions];
        };
        case(
            "refound/across-seen-held-changes-an-unnamed-entry",
            "removed",
            edited(&over_removal, &c.mac1.id, &all),
            "invalid:members-differ",
        );
        case(
            "refound/across-changes-an-unnamed-entry",
            "rotated",
            edited(&v5f, &c.mac1.id, &all),
            "invalid:members-differ",
        );
        // An across re-founding with `seen` held after the forgetting keeps the list.
        case(
            "add/a-forgotten-device-after-an-across-refounding",
            "forgot-across",
            text(&add(
                &v7x,
                &c.phone,
                &c.linux,
                &[Cap::Approves],
                JoinVia::Code,
            )),
            "invalid:device-known",
        );
        // This device revoked the phone's app keys after `seen`. A re-founding across the
        // fork that lists the phone unnamed may not restore them (at `seen`'s capabilities),
        // and must still equal the state at `seen` (at the device's own).
        let restoring = refound(&v4r, &v3, &c.recovery, &[&c.mac2.id], None, None);
        case(
            "refound/across-restores-a-revoked-capability",
            "revoked",
            text(&restoring),
            "invalid:caps-restored",
        );
        // Named, the phone is held to the same: at `seen`'s capabilities it is refused.
        case(
            "refound/across-names-a-device-with-a-revoked-capability",
            "revoked",
            text(&refound(
                &v4r,
                &v3,
                &c.recovery,
                &[&c.phone.id, &c.mac2.id],
                None,
                None,
            )),
            "invalid:caps-restored",
        );
        // The way through: a re-founding whose `seen` is this device's own head, after the
        // revocation, lists the narrower set.
        let past_revocation = rotate(&v4c, &c.mac1);
        case(
            "refound/across-seen-after-the-revocation",
            "revoked",
            text(&refound(
                &past_revocation,
                &v4c,
                &c.recovery,
                &[&c.phone.id, &c.mac2.id],
                None,
                None,
            )),
            "valid",
        );
        let narrowed = |m: &mut Member| m.caps = vec![Cap::Approves];
        case(
            "refound/across-lists-the-revocation-not-seen",
            "revoked",
            edited(&restoring, &c.phone.id, &narrowed),
            "invalid:members-differ",
        );
        // In order every listed entry is compared with the parent's state, the newest this
        // device holds: the phone's app keys were revoked after `seen`, and a re-founding
        // listing it at `seen`'s wider set is invalid.
        let in_order = refound(
            &v4c,
            &v3,
            &c.recovery,
            &[&c.phone.id, &c.mac2.id],
            None,
            None,
        );
        case(
            "refound/after-a-revocation-since-seen",
            "revoked",
            text(&in_order),
            "valid",
        );
        let wider = |m: &mut Member| m.caps = vec![Cap::AppKeys, Cap::Approves];
        case(
            "refound/restores-a-capability-revoked-since-seen",
            "revoked",
            edited(&in_order, &c.phone.id, &wider),
            "invalid:members-differ",
        );
        // A recovery kind is not judged, but its form is: one carrying `seen` is refused.
        let mut malformed = recovery_kind(
            c,
            &v3,
            &c.mac1,
            Change::RecoveryCancel {
                proposal: Hash([7; 32]),
            },
            false,
        );
        malformed.seen = Some(v3.head());
        case(
            "decode/recovery-kind-with-seen",
            "base",
            text(&sign(malformed, &c.mac1.key)),
            "decode:recovery-form",
        );
    }
    case(
        "refound/count-not-higher",
        "removed",
        text(&{
            let mut r = refound(&v4r, &v4r, &c.recovery, &[&c.phone.id], None, None);
            r.refound = 0;
            sign(r, &c.recovery)
        }),
        "invalid:count",
    );

    // Refused at decode: not the canonical form.
    let gt = text(&g);
    case(
        "decode/whitespace",
        "empty",
        replace_once(&gt, "{\"change\":", "{ \"change\":"),
        "decode:whitespace",
    );
    case(
        "decode/trailing-newline",
        "empty",
        [gt.as_slice(), b"\n"].concat(),
        "decode:whitespace",
    );
    case(
        "decode/trailing-bytes",
        "empty",
        [gt.as_slice(), b"{}"].concat(),
        "decode:trailing-bytes",
    );
    case(
        "decode/truncated",
        "empty",
        gt[..gt.len() - 1].to_vec(),
        "decode:syntax",
    );
    case(
        "decode/too-large",
        "empty",
        [gt.as_slice(), &vec![b' '; MAX_RECORD_BYTES]].concat(),
        "decode:too-large",
    );
    {
        let mut pairs = top_pairs(&g);
        pairs.swap(0, 1);
        case(
            "decode/key-order",
            "empty",
            Value::Obj(pairs).to_bytes(),
            "decode:key-order",
        );
    }
    case(
        "decode/duplicate-key",
        "empty",
        replace_once(&gt, ",\"v\":1}", ",\"v\":1,\"v\":1}"),
        "decode:duplicate-key",
    );
    {
        let mut pairs = top_pairs(&g);
        pairs.push(("vapor".to_owned(), Value::Int(1)));
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
        case(
            "decode/unknown-field",
            "empty",
            Value::Obj(pairs).to_bytes(),
            "decode:unknown-field",
        );
    }
    {
        let mut pairs = top_pairs(&g);
        pairs.retain(|(k, _)| k != "hlc");
        case(
            "decode/missing-field",
            "empty",
            Value::Obj(pairs).to_bytes(),
            "decode:missing-field",
        );
    }
    case(
        "decode/unknown-kind",
        "base",
        replace_once(
            &text(&rotate(&v3, &c.mac1)),
            "\"kind\":\"rotate\"",
            "\"kind\":\"promote\"",
        ),
        "decode:unknown-kind",
    );
    case(
        "decode/suite",
        "empty",
        replace_once(&gt, "vapor-group-v1", "vapor-group-v2"),
        "decode:suite",
    );
    case(
        "decode/leading-zero",
        "base",
        replace_once(&text(&rotate(&v3, &c.mac1)), ",\"v\":4}", ",\"v\":04}"),
        "decode:number-form",
    );
    case(
        "decode/negative",
        "empty",
        replace_once(&gt, "\"refound\":0", "\"refound\":-1"),
        "decode:number-form",
    );
    case(
        "decode/fraction",
        "empty",
        replace_once(&gt, "\"refound\":0", "\"refound\":0.0"),
        "decode:number-form",
    );
    case(
        "decode/beyond-safe-integer",
        "empty",
        replace_once(&gt, "\"refound\":0", "\"refound\":9007199254740992"),
        "decode:number-range",
    );
    case(
        "decode/escape",
        "empty",
        replace_once(&gt, "\"status\":\"active\"", "\"status\":\"\\u0061ctive\""),
        "decode:string-character",
    );
    case(
        "decode/space-in-string",
        "empty",
        replace_once(&gt, "\"status\":\"active\"", "\"status\":\"act ive\""),
        "decode:value",
    );
    case(
        "decode/control-byte-in-string",
        "empty",
        replace_once(&gt, "\"status\":\"active\"", "\"status\":\"act\tive\""),
        "decode:string-character",
    );
    case(
        "decode/non-ascii",
        "empty",
        replace_once(&gt, "\"status\":\"active\"", "\"status\":\"activ\u{e9}\""),
        "decode:string-character",
    );
    case(
        "decode/uppercase-hex",
        "empty",
        with_field(&g, "sig", &format!("\"{}\"", hex(&g.sig.0).to_uppercase())),
        "decode:value",
    );
    case(
        "decode/device-id-padding",
        "empty",
        with_field(&g, "signer", &format!("\"{}1\"", &c.mac1.id.as_str()[..29])),
        "decode:value",
    );
    case(
        "decode/unknown-cap",
        "empty",
        replace_once(&gt, "\"approves\",", "\"approves\",\"admin\","),
        "decode:value",
    );
    {
        let long = format!("\"{}\"", "t".repeat(crate::canon::MAX_STRING + 1));
        case(
            "decode/string-too-long",
            "empty",
            replace_once(
                &gt,
                &format!("\"hlc\":\"{}\"", g.hlc.as_str()),
                &format!("\"hlc\":{long}"),
            ),
            "decode:string-length",
        );
        case(
            "decode/too-deep",
            "empty",
            replace_once(&gt, "\"caps\":[", "\"caps\":[[[\"t\"]],"),
            "decode:too-deep",
        );
    }
    {
        let mut many = add(&v3, &c.mac1, &c.linux, &[Cap::FullReplica], JoinVia::Code);
        if let Change::Add { adopts, .. } = &mut many.change {
            *adopts = (0..=MAX_ADOPTS)
                .map(|i| TrailId::parse(&format!("t{i:04}")).unwrap())
                .collect();
        }
        case(
            "decode/too-many-adopted-trails",
            "base",
            text(&sign(many, &c.mac1.key)),
            "decode:too-many",
        );
    }
    {
        // Entries are never compacted: the 257th entry ever, and a 65th active device, are
        // refused.
        let filler = |count: usize, status: Status| {
            let mut v = g.clone();
            for i in 0..count {
                let sign = SignKey(Hash::of(format!("filler sign {i}").as_bytes()).0);
                let boxk = BoxKey::x25519(Hash::of(format!("filler box {i}").as_bytes()).0);
                v.members.push(Member {
                    device: DeviceId::from_keys(&sign, &boxk),
                    host: HostId::parse(&format!("host_{i:032x}")).unwrap(),
                    sign,
                    boxk,
                    presence: None,
                    caps: Vec::new(),
                    status,
                    via: Via::Code,
                    added_by: Some(c.mac1.id.clone()),
                    added_at: 1,
                });
            }
            v.members = sort(v.members);
            text(&sign(v, &c.mac1.key))
        };
        case(
            "decode/a-257th-entry",
            "empty",
            filler(MAX_MEMBERS, Status::Removed),
            "decode:too-many",
        );
        case(
            "decode/a-65th-active-device",
            "empty",
            filler(MAX_ACTIVE, Status::Active),
            "decode:too-many",
        );
    }
    {
        let mut unsorted = v3.clone();
        unsorted.members.swap(0, 1);
        case(
            "decode/members-not-sorted",
            "base",
            text(&unsorted),
            "decode:not-sorted",
        );
        let mut repeated = g.clone();
        repeated.members[0].caps.insert(0, Cap::AppKeys);
        case(
            "decode/repeated-cap",
            "empty",
            text(&repeated),
            "decode:repeated",
        );
    }
    {
        let mut with_parent = g.clone();
        with_parent.parent = Some(Hash([7; 32]));
        case(
            "genesis/with-parent",
            "empty",
            text(&sign(with_parent, &c.mac1.key)),
            "invalid:genesis-shape",
        );
        let mut v_one = rotate(&v3, &c.mac1);
        v_one.v = 1;
        case(
            "genesis/version-one-of-another-kind",
            "base",
            text(&sign(v_one, &c.mac1.key)),
            "invalid:genesis-shape",
        );
    }
    {
        let mut seen = rotate(&v3, &c.mac1);
        seen.seen = Some(v3.head());
        case(
            "form/seen-on-a-rotation",
            "base",
            text(&sign(seen, &c.mac1.key)),
            "invalid:optional-field",
        );
        let mut cosig = rotate(&v3, &c.mac1);
        cosig.cosig = Some(c.recovery.sign(b"x"));
        case(
            "form/cosig-on-a-rotation",
            "base",
            text(&sign(cosig, &c.mac1.key)),
            "invalid:optional-field",
        );
        let mut by_recovery = rotate(&v3, &c.mac1);
        by_recovery.signer = Signer::Recovery;
        case(
            "form/rotation-signed-by-recovery",
            "base",
            text(&sign(by_recovery, &c.recovery)),
            "invalid:optional-field",
        );
    }
    {
        // A re-founding that names the phone's old incarnation, whose entry says replaced.
        let mut r = refound(
            &v4p,
            &v4p,
            &c.recovery,
            &[&c.mac1.id, &c.mac2.id, &c.phone2.id],
            None,
            None,
        );
        if let Change::Refound { names, .. } = &mut r.change {
            names.push(c.phone.id.clone());
            names.sort();
        }
        case(
            "form/refound-names-a-replaced-id",
            "replaced",
            text(&sign(r, &c.recovery)),
            "invalid:refound-names-replaced",
        );
        // The same name with its entry made active: the record agrees with itself, and the
        // parent says the id was replaced.
        let mut r = refound(
            &v4p,
            &v4p,
            &c.recovery,
            &[&c.mac1.id, &c.mac2.id, &c.phone.id, &c.phone2.id],
            None,
            None,
        );
        if let Some(m) = r.members.iter_mut().find(|m| m.device == c.phone.id) {
            m.status = Status::Active;
        }
        case(
            "refound/names-a-replaced-id",
            "replaced",
            text(&sign(r, &c.recovery)),
            "invalid:refound-names-replaced",
        );
        let mut r = refound(
            &v4r,
            &v4r,
            &c.recovery,
            &[&c.phone.id, &c.mac2.id],
            None,
            None,
        );
        if let Change::Refound { names, .. } = &mut r.change {
            names.retain(|n| n != &c.mac2.id);
        }
        case(
            "form/refound-names-disagree-with-members",
            "removed",
            text(&sign(r, &c.recovery)),
            "invalid:refound-names",
        );
    }

    // Refused by verification steps 1 to 5.
    {
        let mut skip = rotate(&v3, &c.mac1);
        skip.v = 5;
        case(
            "extend/skips-a-version",
            "base",
            text(&sign(skip, &c.mac1.key)),
            "invalid:not-next",
        );
        let mut old = rotate(&v3, &c.mac1);
        old.parent = Some(v2.hash());
        case(
            "extend/old-parent",
            "base",
            text(&sign(old, &c.mac1.key)),
            "invalid:wrong-parent",
        );
        case(
            "extend/signed-on-a-head-since-replaced",
            "removed",
            text(&rotate(&v3, &c.mac1)),
            "invalid:not-next",
        );
        let mut ahead = refound(&v4r, &v4r, &c.recovery, &[&c.phone.id], None, None);
        ahead.seen = Some(Head {
            v: 9,
            hash: v4r.hash(),
        });
        case(
            "refound/seen-ahead-of-its-parent",
            "removed",
            text(&sign(ahead, &c.recovery)),
            "invalid:seen-ahead",
        );
    }
    case(
        "signer/removed-device",
        "removed",
        text(&rotate(&v4r, &c.mac1)),
        "invalid:signer-not-member",
    );
    case(
        "signer/not-a-member",
        "base",
        text(&rotate(&v3, &c.stranger)),
        "invalid:signer-not-member",
    );
    case(
        "signer/no-approval",
        "base-linux",
        text(&rotate(&v4l, &c.linux)),
        "invalid:signer-not-entitled",
    );
    case(
        "signer/removes-another-without-approval",
        "base-linux",
        text(&remove(&v4l, &c.linux, &c.mac2.id, &[], &[])),
        "invalid:signer-not-entitled",
    );
    {
        let mut bad = rotate(&v3, &c.mac1);
        bad.sig.0[0] ^= 1;
        case(
            "signature/altered",
            "base",
            text(&bad),
            "invalid:bad-signature",
        );
        let mut other = rotate(&v3, &c.mac1);
        other = sign(other, &c.mac2.key);
        case(
            "signature/another-devices-key",
            "base",
            text(&other),
            "invalid:bad-signature",
        );
        let mut tagless = rotate(&v3, &c.mac1);
        tagless.sig = c
            .mac1
            .key
            .sign(&tagless.signature_input(&group_of(&tagless))[SUITE.len()..]);
        case(
            "signature/without-the-tag",
            "base",
            text(&tagless),
            "invalid:bad-signature",
        );
        // Signed as a version of another group: here, without the group id.
        let mut other_group = rotate(&v3, &c.mac1);
        other_group.sig = c.mac1.key.sign(&other_group.signature_input(&Hash::EMPTY));
        case(
            "signature/another-group",
            "base",
            text(&other_group),
            "invalid:bad-signature",
        );
        case(
            "refound/another-recovery-key",
            "removed",
            text(&refound(
                &v4r,
                &v4r,
                &c.recovery2,
                &[&c.phone.id],
                None,
                None,
            )),
            "invalid:bad-signature",
        );
        let gbad = sign(g.clone(), &c.mac2.key);
        case(
            "genesis/signed-by-another-key",
            "empty",
            text(&gbad),
            "invalid:bad-signature",
        );
    }
    {
        let mut wrong = add(&v3, &c.mac1, &c.linux, &[Cap::FullReplica], JoinVia::Code);
        let e = wrong
            .members
            .iter_mut()
            .find(|m| m.device == c.linux.id)
            .unwrap();
        e.boxk = box_key("other");
        case(
            "decode/add-id-not-from-keys",
            "base",
            text(&sign(wrong, &c.mac1.key)),
            "decode:device-keys",
        );
        let mut wrong_g = g.clone();
        wrong_g.members[0].sign = c.mac2.key.public();
        case(
            "decode/genesis-id-not-from-keys",
            "empty",
            text(&sign(wrong_g, &c.mac2.key)),
            "decode:device-keys",
        );
    }
    {
        let mut by = add(&v3, &c.mac1, &c.linux, &[Cap::FullReplica], JoinVia::Code);
        by.members
            .iter_mut()
            .find(|m| m.device == c.linux.id)
            .unwrap()
            .added_by = Some(c.mac2.id.clone());
        case(
            "add/added-by-not-the-signer",
            "base",
            text(&sign(by, &c.mac1.key)),
            "invalid:members-differ",
        );
        let mut drift = rotate(&v3, &c.mac1);
        drift.members[0].caps.retain(|cap| *cap != Cap::Approves);
        case(
            "rotate/changes-a-member",
            "base",
            text(&sign(drift, &c.mac1.key)),
            "invalid:members-differ",
        );
        let mut late = add(&v3, &c.mac1, &c.linux, &[Cap::FullReplica], JoinVia::Code);
        late.members
            .iter_mut()
            .find(|m| m.device == c.linux.id)
            .unwrap()
            .added_at = 9;
        case(
            "add/added-at-not-its-version",
            "base",
            text(&sign(late, &c.mac1.key)),
            "invalid:members-differ",
        );
        let genesis_with = |edit: &dyn Fn(&mut GroupVersion)| {
            let mut v = g.clone();
            edit(&mut v);
            text(&sign(v, &c.mac1.key))
        };
        case(
            "genesis/added-at-two",
            "empty",
            genesis_with(&|v| v.members[0].added_at = 2),
            "invalid:members-differ",
        );
        case(
            "genesis/via-code",
            "empty",
            genesis_with(&|v| v.members[0].via = Via::Code),
            "invalid:members-differ",
        );
        case(
            "genesis/added-by-itself",
            "empty",
            genesis_with(&|v| v.members[0].added_by = Some(c.mac1.id.clone())),
            "invalid:members-differ",
        );
        case(
            "genesis/names-an-epoch",
            "empty",
            genesis_with(&|v| v.epoch.eid = Some(Hash([1; 32]))),
            "invalid:epoch-start",
        );
        let mut two = g.clone();
        two.members
            .push(c.mac2.member(&[Cap::Approves], Via::Genesis, None, 1));
        two.members = sort(two.members);
        two.epoch = new_epoch(1, &two.members, false);
        case(
            "genesis/two-members",
            "empty",
            text(&sign(two, &c.mac1.key)),
            "invalid:members-differ",
        );
    }
    case(
        "add/caps-beyond-the-signer",
        "base",
        text(&add(
            &v3,
            &c.phone,
            &c.linux,
            &[Cap::RunsSessions],
            JoinVia::Code,
        )),
        "invalid:caps-not-subset",
    );
    case(
        "add/host-of-an-active-device",
        "base",
        text(&add(
            &v3,
            &c.mac1,
            &c.mac2.incarnation("mac2 copy"),
            &[Cap::Approves],
            JoinVia::Code,
        )),
        "invalid:host-taken",
    );
    {
        // The removed Mac 1 joined again with the same keys: its entry made active again.
        let mut again = add(&v4r, &c.phone, &c.linux, &[Cap::Approves], JoinVia::Code);
        again.members = v4r.members.clone();
        let e = again
            .members
            .iter_mut()
            .find(|m| m.device == c.mac1.id)
            .unwrap();
        *e = c
            .mac1
            .member(&[Cap::Approves], Via::Code, Some(&c.phone), 5);
        again.change = Change::Add {
            device: c.mac1.id.clone(),
            via: JoinVia::Code,
            transcript: Hash::of(b"join transcript again"),
            adopts: Vec::new(),
        };
        again.epoch = carried(&v4r, &[&c.mac1.id]);
        case(
            "add/a-removed-device-again",
            "removed",
            text(&sign(again, &c.phone.key)),
            "invalid:device-known",
        );
    }
    case(
        "remove/already-removed",
        "removed",
        text(&remove(&v4r, &c.phone, &c.mac1.id, &[], &[])),
        "invalid:target",
    );
    case(
        "caps/on-itself",
        "base",
        text(&caps(&v3, &c.mac1, &c.mac1.id, &[], &[Cap::RelayAgent])),
        "invalid:target",
    );
    case(
        "replace/a-removed-device",
        "removed",
        text(&replace(
            &v4r,
            &c.phone,
            &c.mac1.id,
            &c.mac1.incarnation("mac1 restored"),
            &[Cap::Approves],
        )),
        "invalid:target",
    );
    case(
        "caps/grant-held-already",
        "base",
        text(&caps(&v3, &c.mac1, &c.phone.id, &[Cap::Approves], &[])),
        "invalid:caps-change",
    );
    case(
        "caps/grant-beyond-the-signer",
        "base",
        text(&caps(&v3, &c.phone, &c.mac2.id, &[Cap::RunsSessions], &[])),
        "invalid:caps-not-subset",
    );
    {
        let mut short = remove(&v3, &c.mac1, &c.phone.id, &[], &[]);
        short = sign(short, &c.mac1.key);
        case(
            "remove/cascade-left-out",
            "base",
            text(&short),
            "invalid:cascade-differs",
        );
        case(
            "remove/signer-in-its-own-cascade",
            "base",
            text(&remove(
                &v3,
                &c.phone,
                &c.mac1.id,
                &[&c.phone.id],
                &[&c.phone.id],
            )),
            "invalid:cascade-differs",
        );
        let mut keep = remove(&v3, &c.mac1, &c.phone.id, &[&c.mac2.id], &[&c.mac2.id]);
        if let Change::Remove { keep: k, .. } = &mut keep.change {
            k.push(c.mac1.id.clone());
            k.sort();
        }
        case(
            "remove/keeps-a-device-outside-the-cascade",
            "base",
            text(&sign(keep, &c.mac1.key)),
            "invalid:keep-not-in-cascade",
        );
        let mut no_freeze = remove(&v3, &c.mac1, &c.phone.id, &[&c.mac2.id], &[]);
        if let Change::Remove { freeze, .. } = &mut no_freeze.change {
            freeze.retain(|f| f.device != c.mac2.id);
        }
        case(
            "remove/freeze-left-out",
            "base",
            text(&sign(no_freeze, &c.mac1.key)),
            "invalid:freeze-differs",
        );
        let mut empty = remove(&v3, &c.phone, &c.mac1.id, &[], &[]);
        if let Change::Remove { freeze, .. } = &mut empty.change {
            freeze[0].ictr = 0;
        }
        case(
            "remove/freeze-at-zero-with-a-hash",
            "base",
            text(&sign(empty, &c.phone.key)),
            "invalid:freeze-empty-hash",
        );
    }
    {
        let mut keys = rotate(&v3, &c.mac1);
        keys.recovery = c.recovery2_keys();
        case(
            "rotate/changes-the-recovery-key",
            "base",
            text(&sign(keys, &c.mac1.key)),
            "invalid:recovery-differs",
        );
        let mut count = rotate(&v3, &c.mac1);
        count.refound = 1;
        case(
            "rotate/changes-the-count",
            "base",
            text(&sign(count, &c.mac1.key)),
            "invalid:count",
        );
        let mut eid = rotate(&v3, &c.mac1);
        eid.epoch.eid = Some(v3.epoch.eid.unwrap_or(v3.hash()));
        case(
            "rotate/names-an-old-epoch",
            "base",
            text(&sign(eid, &c.mac1.key)),
            "invalid:epoch-start",
        );
        let mut missing = rotate(&v3, &c.mac1);
        missing
            .epoch
            .boxes
            .retain(|(name, _)| *name != BoxName::Device(c.mac2.id.clone()));
        case(
            "rotate/box-left-out",
            "base",
            text(&sign(missing, &c.mac1.key)),
            "invalid:epoch-boxes",
        );
        let mut kept = remove(&v3, &c.phone, &c.mac1.id, &[], &[]);
        kept.epoch = new_epoch(4, &v3.members, false);
        case(
            "remove/boxes-the-removed-device",
            "base",
            text(&sign(kept, &c.phone.key)),
            "invalid:epoch-boxes",
        );
        let mut extra = add(&v3, &c.mac1, &c.linux, &[Cap::FullReplica], JoinVia::Code);
        extra.epoch = carried(&v3, &[&c.linux.id, &c.mac2.id]);
        case(
            "add/boxes-another-device",
            "base",
            text(&sign(extra, &c.mac1.key)),
            "invalid:epoch-boxes",
        );
        let mut commit = add(&v3, &c.mac1, &c.linux, &[Cap::FullReplica], JoinVia::Code);
        commit.epoch.commit = Hash([9; 32]);
        case(
            "add/another-commitment",
            "base",
            text(&sign(commit, &c.mac1.key)),
            "invalid:epoch-carried",
        );
        let mut fresh = add(&v3, &c.mac1, &c.linux, &[Cap::FullReplica], JoinVia::Code);
        fresh.epoch.eid = None;
        case(
            "add/starts-an-epoch",
            "base",
            text(&sign(fresh, &c.mac1.key)),
            "invalid:epoch-start",
        );
    }
    {
        let mut counters = clock_repair(&v3, &c.mac1);
        if let Change::ClockRepair { counters, .. } = &mut counters.change {
            counters.pop();
        }
        case(
            "clock-repair/a-device-left-out",
            "base",
            text(&sign(counters, &c.mac1.key)),
            "invalid:counters-differ",
        );
    }
    {
        // Names a device this chain never had, listed active with its own keys.
        let mut stranger = refound(&v4r, &v4r, &c.recovery, &[&c.phone.id], None, None);
        stranger.members.push(
            c.stranger
                .member(&[Cap::Approves], Via::Code, Some(&c.phone), 2),
        );
        stranger.members = sort(stranger.members);
        if let Change::Refound { names, .. } = &mut stranger.change {
            names.push(c.stranger.id.clone());
            names.sort();
        }
        stranger.epoch = new_epoch(5, &stranger.members, false);
        case(
            "refound/names-a-device-never-a-member",
            "removed",
            text(&sign(stranger, &c.recovery)),
            "invalid:refound-not-member",
        );
        let mut dropped = refound(&v4r, &v4r, &c.recovery, &[&c.phone.id], None, None);
        if let Change::Refound { freeze, .. } = &mut dropped.change {
            freeze.clear();
        }
        case(
            "refound/freeze-left-out",
            "removed",
            text(&sign(dropped, &c.recovery)),
            "invalid:freeze-differs",
        );
        let copy = c.mac2.incarnation("mac2 copy two");
        let on_host = refound(&v4r, &v4r, &c.recovery, &[&c.mac2.id], Some(&copy), None);
        case(
            "refound/new-device-on-a-named-host",
            "removed",
            text(&on_host),
            "invalid:host-taken",
        );
    }

    // Encoding only: the four recovery kinds decode and are never judged.
    let recovery_cases = [
        (
            "recovery/set-pending",
            recovery_kind(
                c,
                &v3,
                &c.mac1,
                Change::RecoverySet {
                    recovery: c.recovery2_keys(),
                },
                false,
            ),
            "not-judged:recovery_set",
        ),
        (
            "recovery/set-immediate",
            recovery_kind(
                c,
                &v3,
                &c.mac1,
                Change::RecoverySet {
                    recovery: c.recovery2_keys(),
                },
                true,
            ),
            "not-judged:recovery_set",
        ),
        (
            "recovery/confirm",
            recovery_kind(
                c,
                &v3,
                &c.mac1,
                Change::RecoveryConfirm {
                    proposal: Hash::of(b"proposal"),
                    proposed_at: 1_765_000_000_000,
                    ends_at: 1_765_604_800_000,
                },
                false,
            ),
            "not-judged:recovery_confirm",
        ),
        (
            "recovery/final",
            recovery_kind(
                c,
                &v3,
                &c.mac1,
                Change::RecoveryFinal {
                    confirm: Hash::of(b"confirmation"),
                    reports: vec![WaitReport {
                        device: c.mac2.id.clone(),
                        v: 3,
                        hash: v3.hash(),
                        rw: Some(Hash::of(b"confirmation")),
                        sig: c.mac2.key.sign(&report_input(&c.mac2.id, &v3)),
                    }],
                },
                false,
            ),
            "not-judged:recovery_final",
        ),
        (
            "recovery/cancel",
            recovery_kind(
                c,
                &v3,
                &c.phone,
                Change::RecoveryCancel {
                    proposal: Hash::of(b"proposal"),
                },
                false,
            ),
            "not-judged:recovery_cancel",
        ),
    ];
    for (name, version, expect) in recovery_cases {
        cases.push(Case {
            name: name.to_owned(),
            chain: "base",
            record: text(&version),
            expect: expect.to_owned(),
            note: Some(ENCODING_ONLY),
            frozen: Vec::new(),
        });
    }

    // The valid cases that leave active devices frozen at counter 0: what the re-founding
    // neither names nor freezes, of this device's own state.
    for (name, frozen) in [
        ("refound/across-a-different-chain", &c.mac1.id),
        ("refound/across-count-sixty-four-ahead", &c.mac1.id),
        (
            "refound/across-forgets-an-entry-it-does-not-list",
            &c.linux.id,
        ),
        ("refound/over-a-device-added-after-seen", &c.linux.id),
    ] {
        let case = cases.iter_mut().find(|k| k.name == name).expect("case");
        case.frozen = vec![frozen.as_str().to_owned()];
    }
    (chains, cases)
}

/// Judges one case the way a device does: verify the chain from genesis, then fetch the
/// case's version after its head.
pub(crate) fn judge(chain: &[Vec<u8>], record: &[u8]) -> String {
    match head_of(chain) {
        Ok(head) => judge_after(head.as_ref(), record),
        Err(e) => e,
    }
}

fn at(i: usize) -> ServedAt {
    ServedAt(1_765_000_000_000 + i as u64)
}

/// The verified chain of records, `None` for the empty chain.
pub(crate) fn head_of(chain: &[Vec<u8>]) -> Result<Option<crate::Chain>, String> {
    let Some((first, rest)) = chain.split_first() else {
        return Ok(None);
    };
    let Ok(head) = crate::Chain::start(ServedVersion {
        record: first,
        at: at(0),
    }) else {
        return Err("chain:genesis".to_owned());
    };
    let served: Vec<ServedVersion<'_>> = rest
        .iter()
        .enumerate()
        .map(|(i, r)| ServedVersion {
            record: r,
            at: at(i + 1),
        })
        .collect();
    let fetched = verify_fetch(&head, &served);
    match fetched.stopped {
        None => Ok(Some(fetched.chain)),
        Some(_) => Err("chain:invalid".to_owned()),
    }
}

/// Judges `record` after `head`, or as a genesis with no head.
pub(crate) fn judge_after(head: Option<&crate::Chain>, record: &[u8]) -> String {
    let served = ServedVersion { record, at: at(9) };
    match head {
        None => verify_genesis(served).code(),
        Some(head) => {
            let fetched = verify_fetch(head, &[served]);
            match fetched.stopped {
                Some(j) => j.code(),
                None => {
                    let frozen: Vec<&str> = fetched
                        .chain
                        .head()
                        .frozen_at_zero()
                        .iter()
                        .map(DeviceId::as_str)
                        .collect();
                    if frozen.is_empty() {
                        "valid".to_owned()
                    } else {
                        format!("valid frozen_at_zero={}", frozen.join(","))
                    }
                }
            }
        }
    }
}

fn esc(bytes: &[u8]) -> String {
    let text = String::from_utf8(bytes.to_vec()).expect("fixture text is UTF-8");
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Example byte strings for a second implementation: each input in hex and what it yields.
fn inputs() -> Vec<(&'static str, Vec<u8>, String)> {
    let cast = Cast::new();
    let c = &cast;
    let g = genesis(c);
    let group = g.hash();
    let v2 = add(
        &g,
        &c.mac1,
        &c.phone,
        &[Cap::AppKeys, Cap::Approves],
        JoinVia::Code,
    );
    let v3 = add(&v2, &c.phone, &c.mac2, &[Cap::Approves], JoinVia::Qr);
    let v4r = remove(&v3, &c.phone, &c.mac1.id, &[], &[]);
    let r = refound(
        &v4r,
        &v4r,
        &c.recovery,
        &[&c.phone.id, &c.mac2.id],
        None,
        None,
    );
    let set = recovery_kind(
        c,
        &v3,
        &c.mac1,
        Change::RecoverySet {
            recovery: c.recovery2_keys(),
        },
        true,
    );
    let mut id_input = DEVICE_ID_TAG.as_bytes().to_vec();
    id_input.extend_from_slice(&c.mac1.key.public().0);
    id_input.extend_from_slice(c.mac1.boxk.as_bytes());
    let sig = |s: &Signature| hex(&s.0);
    vec![
        (
            "device-id: the first 16 bytes of SHA-256 of this, in Crockford base32",
            id_input,
            c.mac1.id.as_str().to_owned(),
        ),
        (
            "signature input of chains.base[0], the genesis: group id 32 zero bytes; yields its sig",
            g.signature_input(&Hash::EMPTY),
            sig(&g.sig),
        ),
        (
            "signature input of chains.base[1]: group id chains.base[0].hash; yields its sig",
            v2.signature_input(&group),
            sig(&v2.sig),
        ),
        (
            "signature input of chains.refounded[4], without parent and v; yields its sig",
            r.signature_input(&group),
            sig(&r.sig),
        ),
        (
            "epoch id of chains.refounded[4]: SHA-256 of its signature input",
            r.signature_input(&group),
            hex(&r.started_epoch_id(&group).0),
        ),
        (
            "cosignature input of cases recovery/set-immediate, without sig and cosig; yields its cosig",
            set.cosignature_input(&group),
            sig(&set.cosig.unwrap_or(Signature([0; 64]))),
        ),
        (
            "signature input of cases recovery/set-immediate, cosig included; yields its sig",
            set.signature_input(&group),
            sig(&set.sig),
        ),
        (
            "wait report input of cases recovery/final: each field after its length, 4 bytes big-endian; yields the report's sig",
            report_input(&c.mac2.id, &v3),
            sig(&c.mac2.key.sign(&report_input(&c.mac2.id, &v3))),
        ),
    ]
}

pub(crate) fn generate() -> Vec<u8> {
    let (chains, cases) = chains_and_cases();
    let mut out = String::new();
    out.push_str("{\n  \"format\": \"vapor-group-v1-cases\",\n");
    out.push_str("  \"about\": [\n");
    let about = [
        "Generated by crates/vapor-device (tests::fixture::generate); do not edit by hand.",
        "Each record is the canonical text of one group version. A chain's records verify in order from genesis.",
        "A case judges its record after the named chain's last version, as a device fetching it would; with the empty chain it is judged as a genesis.",
        "expect is valid, decode:<reason>, invalid:<reason>, or not-judged:<kind>. not-judged means encoding only, rules not implemented: never valid, never invalid. It applies only to a well-formed recovery kind; one that breaks a form rule (the rules a refused-at-decode or form case shows) is decode:recovery-form, never not-judged.",
        "The class before the colon (valid, decode, invalid, not-judged) is normative: a second implementation must reach the same class for every case. The reason after it is informative: it names the first check that refused, in the order below, and depends on that order.",
        "Classes. decode is the record's form and bounds, judged from its bytes before any chain: canonical text, sizes, list bounds, sets, hex, ids bound to their keys, kinds and fields. invalid is every rule of the kind table and of verification, even one readable from the bytes alone (the genesis shape, which kinds carry seen, cosig, and the recovery signer, a refound's names against its own entries), except in a recovery kind, whose form is refused at decode.",
        "Check order. Decode: size and nesting, text form (whitespace, numbers, strings, key order, trailing bytes), fields and kinds, value forms and each entry's id against its keys, list bounds and sets, room for the largest next version (a redundant guard no record within the bounds reaches), canonical bytes. Verify: kind not judged, form (genesis shape, optional fields, a refound's names), extension (v, parent), then a refound's count, place, signature, seen, names, new device and the forgotten list, recovery fields, entries, and freeze; other kinds' signer, entitlement, signature, count, recovery fields, the change's own checks (a new device against the forgotten list included), members, freeze, and epoch.",
        "A re-founding verified across a fork may forget entries this device held and does not list, and leaves unnamed, unfrozen active devices frozen at counter 0. A valid case that leaves any device frozen at counter 0 states their ids in frozen_at_zero, and a second implementation must reach the same list. The forgotten list is kept with the chain for every later version, and any version listing a forgotten id in any status is invalid (chains forgot and forgot-later).",
        "hash is SHA-256 of the record's bytes; fingerprint is the head as the Devices screen shows it.",
        "The signature input is \"vapor-group-v1\", the group id (the genesis version's hash; 32 zero bytes in the genesis itself), and the record without sig; a refound also leaves out parent and v. inputs lists example inputs in hex.",
        "Every key in this file was made by the test from a fixed label; none is a key any device uses.",
    ];
    for (i, line) in about.iter().enumerate() {
        out.push_str(&format!(
            "    {}{}\n",
            esc(line.as_bytes()),
            if i + 1 < about.len() { "," } else { "" }
        ));
    }
    out.push_str("  ],\n  \"chains\": {\n");
    for (i, chain) in chains.iter().enumerate() {
        out.push_str(&format!("    {}: [", esc(chain.name.as_bytes())));
        for (j, version) in chain.versions.iter().enumerate() {
            let head = version.head();
            out.push_str(&format!(
                "{}\n      {{\"fingerprint\": {}, \"hash\": \"{}\", \"record\": {}}}",
                if j > 0 { "," } else { "" },
                esc(head.fingerprint().as_bytes()),
                hex(&head.hash.0),
                esc(&version.encode()),
            ));
        }
        if !chain.versions.is_empty() {
            out.push_str("\n    ");
        }
        out.push_str(&format!(
            "]{}\n",
            if i + 1 < chains.len() { "," } else { "" }
        ));
    }
    out.push_str("  },\n  \"inputs\": [\n");
    let inputs = inputs();
    for (i, (name, input, yields)) in inputs.iter().enumerate() {
        out.push_str(&format!(
            "    {{\"name\": {}, \"input\": \"{}\", \"yields\": {}}}{}\n",
            esc(name.as_bytes()),
            hex(input),
            esc(yields.as_bytes()),
            if i + 1 < inputs.len() { "," } else { "" }
        ));
    }
    out.push_str("  ],\n  \"cases\": [\n");
    for (i, case) in cases.iter().enumerate() {
        let note = case
            .note
            .map(|n| format!(", \"note\": {}", esc(n.as_bytes())))
            .unwrap_or_default();
        let frozen = if case.frozen.is_empty() {
            String::new()
        } else {
            let ids: Vec<String> = case.frozen.iter().map(|id| esc(id.as_bytes())).collect();
            format!(", \"frozen_at_zero\": [{}]", ids.join(", "))
        };
        let hash = if case.expect == "valid" {
            format!(", \"hash\": \"{}\"", hex(&Hash::of(&case.record).0))
        } else {
            String::new()
        };
        out.push_str(&format!(
            "    {{\"name\": {}, \"chain\": {}, \"expect\": {}{hash}{frozen}{note}, \"record\": {}}}{}\n",
            esc(case.name.as_bytes()),
            esc(case.chain.as_bytes()),
            esc(case.expect.as_bytes()),
            esc(&case.record),
            if i + 1 < cases.len() { "," } else { "" }
        ));
    }
    out.push_str("  ]\n}\n");
    out.into_bytes()
}

/// Reads the committed fixture: the chains by name, and each case's name, chain, record, and
/// expected outcome.
/// A chain's name and its records.
pub(crate) type NamedChain = (String, Vec<Vec<u8>>);
/// A case's name, chain, record, and expected outcome.
pub(crate) type CommittedCase = (String, String, Vec<u8>, String);

pub(crate) fn committed() -> (Vec<NamedChain>, Vec<CommittedCase>) {
    let json: serde_json::Value = serde_json::from_slice(FIXTURE).expect("fixture JSON");
    let chains = json["chains"]
        .as_object()
        .expect("chains")
        .iter()
        .map(|(name, records)| {
            let records = records
                .as_array()
                .expect("records")
                .iter()
                .map(|r| r["record"].as_str().expect("record").as_bytes().to_vec())
                .collect();
            (name.clone(), records)
        })
        .collect();
    let cases = json["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .map(|c| {
            (
                c["name"].as_str().expect("name").to_owned(),
                c["chain"].as_str().expect("chain").to_owned(),
                c["record"].as_str().expect("record").as_bytes().to_vec(),
                expected(c),
            )
        })
        .collect();
    (chains, cases)
}

/// A case's outcome as `judge` states it: the class and reason, and for a valid case that
/// leaves devices frozen at counter 0, their ids.
fn expected(case: &serde_json::Value) -> String {
    let expect = case["expect"].as_str().expect("expect").to_owned();
    match case["frozen_at_zero"].as_array() {
        None => expect,
        Some(ids) => {
            let ids: Vec<&str> = ids.iter().map(|id| id.as_str().expect("id")).collect();
            format!("{expect} frozen_at_zero={}", ids.join(","))
        }
    }
}

fn run_committed() -> Vec<(String, String, String)> {
    let (chains, cases) = committed();
    cases
        .into_iter()
        .map(|(name, chain, record, expect)| {
            let chain = &chains.iter().find(|(n, _)| *n == chain).expect("chain").1;
            (name, expect, judge(chain, &record))
        })
        .collect()
}

#[test]
#[ignore = "writes the fixture file; run by hand after changing the cases"]
fn write_group_fixture() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE_PATH);
    std::fs::write(path, generate()).expect("write fixture");
}

#[test]
fn the_group_fixture_is_generated_from_these_cases() {
    assert!(
        generate() == FIXTURE,
        "run: cargo test -p vapor-device write_group_fixture -- --ignored"
    );
}

#[test]
fn the_group_fixture_is_the_pinned_copy() {
    assert_eq!(hex(&Hash::of(FIXTURE).0), FIXTURE_SHA256);
}

#[test]
fn every_group_fixture_case_gets_its_outcome() {
    let outcomes = run_committed();
    assert!(outcomes.len() > 90, "{}", outcomes.len());
    let wrong: Vec<String> = outcomes
        .iter()
        .filter(|(_, expect, got)| got != expect)
        .map(|(name, expect, got)| format!("{name}: expected {expect}, got {got}"))
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
    let (chains, _) = committed();
    for (name, records) in &chains {
        if let Some((last, before)) = records.split_last() {
            let got = judge(before, last);
            assert!(
                got.split(" ").next() == Some("valid"),
                "chain {name}: {got}"
            );
        }
    }
}

// Each check, turned off alone, changes the outcome of at least one case, so no rule in the
// decoder or the verifier goes unexercised by the shared fixture.
#[test]
fn every_check_turned_off_changes_some_case() {
    let (chains, mut cases) = committed();
    // A check that only refuses can change only a refused case, so those go first, the
    // shortest first; the valid cases, which a check that changes a value can change, last.
    cases.sort_by_key(|(_, _, record, expect)| (expect.starts_with("valid"), record.len()));
    // Turning a check off only lets more through, so a valid chain stays valid with the
    // same state and its head is verified once. A check that changes how the chain is kept
    // (not only what it accepts) has its chains verified again with the check off, so the
    // cases after them exercise it.
    const KEEPING: [Check; 1] = [Check::ForgottenKept];
    let heads: Vec<Option<crate::Chain>> = chains
        .iter()
        .map(|(_, records)| head_of(records).expect("chain verifies"))
        .collect();
    // Each thread turns its own check off: the switch is per thread.
    let survivors: Vec<Check> = std::thread::scope(|scope| {
        let runs: Vec<_> = Check::ALL
            .chunks(Check::ALL.len().div_ceil(8))
            .map(|checks| {
                let (cases, chains, heads) = (&cases, &chains, &heads);
                scope.spawn(move || {
                    let mut survivors = Vec::new();
                    for &check in checks {
                        OFF.with(|off| off.set(Some(check)));
                        type Head = Result<Option<crate::Chain>, String>;
                        let again: Vec<std::cell::OnceCell<Head>> =
                            chains.iter().map(|_| std::cell::OnceCell::new()).collect();
                        let killed = cases.iter().any(|(_, chain, record, expect)| {
                            let at = chains.iter().position(|(n, _)| n == chain).expect("chain");
                            let head = if KEEPING.contains(&check) {
                                again[at].get_or_init(|| head_of(&chains[at].1)).as_ref()
                            } else {
                                Ok(&heads[at])
                            };
                            match head {
                                Ok(head) => judge_after(head.as_ref(), record) != *expect,
                                Err(_) => true,
                            }
                        });
                        OFF.with(|off| off.set(None));
                        if !killed {
                            survivors.push(check);
                        }
                    }
                    survivors
                })
            })
            .collect();
        runs.into_iter()
            .flat_map(|run| run.join().expect("mutation run"))
            .collect()
    });
    assert!(
        survivors.is_empty(),
        "checks no case notices: {survivors:?}"
    );
}
