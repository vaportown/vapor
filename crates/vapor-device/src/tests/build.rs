// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Test devices and valid versions of every kind. Every key here is made in the test from a
//! fixed label, so the fixture is the same on every run; none is a key any device uses.

use crate::record::hex;
use crate::*;
use ring::signature::{Ed25519KeyPair, KeyPair};

pub(crate) struct Key {
    pair: Ed25519KeyPair,
}

impl Key {
    pub(crate) fn new(label: &str) -> Key {
        let seed = Hash::of(format!("vapor-device test signing key {label}").as_bytes());
        Key {
            pair: Ed25519KeyPair::from_seed_unchecked(&seed.0).expect("seed"),
        }
    }

    pub(crate) fn public(&self) -> SignKey {
        SignKey(
            self.pair
                .public_key()
                .as_ref()
                .try_into()
                .expect("32 bytes"),
        )
    }

    pub(crate) fn sign(&self, message: &[u8]) -> Signature {
        Signature(
            self.pair
                .sign(message)
                .as_ref()
                .try_into()
                .expect("64 bytes"),
        )
    }
}

pub(crate) fn box_key(label: &str) -> BoxKey {
    BoxKey::x25519(Hash::of(format!("vapor-device test box key {label}").as_bytes()).0)
}

pub(crate) struct Dev {
    pub(crate) host: HostId,
    pub(crate) key: Key,
    pub(crate) id: DeviceId,
    pub(crate) boxk: BoxKey,
}

impl Dev {
    pub(crate) fn new(label: &str) -> Dev {
        let key = Key::new(label);
        let boxk = box_key(label);
        let id = DeviceId::from_keys(&key.public(), &boxk);
        let host_hash = Hash::of(format!("vapor-device test host {label}").as_bytes());
        let host = HostId::parse(&format!("host_{}", hex(&host_hash.0[..16]))).expect("host");
        Dev {
            key,
            boxk,
            id,
            host,
        }
    }

    /// A restored copy of this device: new keys, the same host.
    pub(crate) fn incarnation(&self, label: &str) -> Dev {
        Dev {
            host: self.host.clone(),
            ..Dev::new(label)
        }
    }

    pub(crate) fn member(&self, caps: &[Cap], via: Via, added_by: Option<&Dev>, at: u64) -> Member {
        let mut caps = caps.to_vec();
        caps.sort();
        Member {
            device: self.id.clone(),
            host: self.host.clone(),
            sign: self.key.public(),
            boxk: self.boxk.clone(),
            presence: None,
            caps,
            status: Status::Active,
            via,
            added_by: added_by.map(|d| d.id.clone()),
            added_at: at,
        }
    }
}

/// The people and keys of the fixture.
pub(crate) struct Cast {
    pub(crate) recovery2: Key,
    pub(crate) linux: Dev,
    pub(crate) stranger: Dev,
    pub(crate) phone2: Dev,
    pub(crate) phone: Dev,
    pub(crate) recovery_box: BoxKey,
    pub(crate) recovery2_box: BoxKey,
    pub(crate) fresh: Dev,
    pub(crate) mac2: Dev,
    pub(crate) mac1: Dev,
    pub(crate) recovery: Key,
}

impl Cast {
    pub(crate) fn new() -> Cast {
        let phone = Dev::new("phone");
        Cast {
            mac1: Dev::new("mac1"),
            phone2: phone.incarnation("phone restored"),
            phone,
            mac2: Dev::new("mac2"),
            linux: Dev::new("linux"),
            fresh: Dev::new("fresh"),
            stranger: Dev::new("stranger"),
            recovery: Key::new("recovery"),
            recovery_box: box_key("recovery"),
            recovery2: Key::new("recovery two"),
            recovery2_box: box_key("recovery two"),
        }
    }

    pub(crate) fn recovery_keys(&self) -> RecoveryKeys {
        RecoveryKeys {
            sign: self.recovery.public(),
            boxk: self.recovery_box.clone(),
        }
    }

    pub(crate) fn recovery2_keys(&self) -> RecoveryKeys {
        RecoveryKeys {
            sign: self.recovery2.public(),
            boxk: self.recovery2_box.clone(),
        }
    }
}

pub(crate) fn hlc(v: u64) -> Hlc {
    Hlc::parse(&format!(
        "{:013}0000-000000000000000a",
        1_765_000_000_000 + v * 1000
    ))
    .expect("hlc")
}

fn sealed(label: &str) -> SealedBox {
    // 80 bytes stand in for a sealed 32-byte key; nothing here opens them.
    let a = Hash::of(format!("sealed {label} a").as_bytes()).0;
    let b = Hash::of(format!("sealed {label} b").as_bytes()).0;
    let mut bytes = a.to_vec();
    bytes.extend_from_slice(&b);
    bytes.extend_from_slice(&a[..16]);
    SealedBox(bytes)
}

/// A new epoch for the active members of `members`, the recovery key, and a held previous
/// one if `prev`.
pub(crate) fn new_epoch(v: u64, members: &[Member], prev: bool) -> Epoch {
    let mut boxes: Vec<(BoxName, SealedBox)> = members
        .iter()
        .filter(|m| m.status == Status::Active)
        .map(|m| {
            (
                BoxName::Device(m.device.clone()),
                sealed(&format!("{v} {}", m.device.as_str())),
            )
        })
        .collect();
    boxes.push((BoxName::Recovery, sealed(&format!("{v} recovery"))));
    if prev {
        boxes.push((BoxName::RecoveryPrev, sealed(&format!("{v} recovery prev"))));
    }
    Epoch {
        eid: None,
        commit: Hash::of(format!("epoch commit {v}").as_bytes()),
        boxes,
    }
}

/// The parent's epoch, carried, with boxes only for the devices named.
pub(crate) fn carried(parent: &GroupVersion, to: &[&DeviceId]) -> Epoch {
    let mut to = to.to_vec();
    to.sort();
    Epoch {
        eid: Some(
            parent
                .epoch
                .eid
                .unwrap_or_else(|| parent.started_epoch_id(&group_of(parent))),
        ),
        commit: parent.epoch.commit,
        boxes: to
            .iter()
            .map(|id| {
                (
                    BoxName::Device((*id).clone()),
                    sealed(&format!("{} {}", parent.v + 1, id.as_str())),
                )
            })
            .collect(),
    }
}

pub(crate) fn sort(mut members: Vec<Member>) -> Vec<Member> {
    members.sort_by(|a, b| a.device.cmp(&b.device));
    members
}

thread_local! {
    /// The group id the versions built here sign under: the last genesis built.
    static GROUP: std::cell::Cell<Hash> = const { std::cell::Cell::new(Hash::EMPTY) };
}

/// The group id a version signs under: 32 zero bytes in a genesis, the last genesis
/// built's hash otherwise.
pub(crate) fn group_of(version: &GroupVersion) -> Hash {
    if matches!(version.change, Change::Genesis) {
        Hash::EMPTY
    } else {
        GROUP.with(|g| g.get())
    }
}

pub(crate) fn sign(mut version: GroupVersion, key: &Key) -> GroupVersion {
    version.sig = key.sign(&version.signature_input(&group_of(&version)));
    version
}

pub(crate) fn genesis(cast: &Cast) -> GroupVersion {
    let members = vec![cast.mac1.member(
        &[
            Cap::AppKeys,
            Cap::Approves,
            Cap::FullReplica,
            Cap::RelayAgent,
            Cap::RunsSessions,
        ],
        Via::Genesis,
        None,
        1,
    )];
    let version = GroupVersion {
        v: 1,
        parent: None,
        refound: 0,
        hlc: hlc(1),
        epoch: new_epoch(1, &members, false),
        members,
        recovery: cast.recovery_keys(),
        recovery_pending: None,
        recovery_prev: None,
        change: Change::Genesis,
        seen: None,
        signer: Signer::Device(cast.mac1.id.clone()),
        cosig: None,
        sig: Signature([0; 64]),
    };
    let genesis = sign(version, &cast.mac1.key);
    let group = genesis.hash();
    GROUP.with(|g| g.set(group));
    genesis
}

/// The version after `parent` with the given change, members, and epoch, signed by `by`.
pub(crate) fn next(
    parent: &GroupVersion,
    change: Change,
    members: Vec<Member>,
    epoch: Epoch,
    by: &Dev,
) -> GroupVersion {
    let version = GroupVersion {
        v: parent.v + 1,
        parent: Some(parent.hash()),
        refound: parent.refound,
        hlc: hlc(parent.v + 1),
        members: sort(members),
        recovery: parent.recovery.clone(),
        recovery_pending: parent.recovery_pending.clone(),
        recovery_prev: parent.recovery_prev.clone(),
        epoch,
        change,
        seen: None,
        signer: Signer::Device(by.id.clone()),
        cosig: None,
        sig: Signature([0; 64]),
    };
    sign(version, &by.key)
}

pub(crate) fn add(
    parent: &GroupVersion,
    by: &Dev,
    new: &Dev,
    caps: &[Cap],
    via: JoinVia,
) -> GroupVersion {
    let mut members = parent.members.clone();
    members.push(new.member(caps, via.via(), Some(by), parent.v + 1));
    let change = Change::Add {
        device: new.id.clone(),
        via,
        transcript: Hash::of(format!("join transcript {}", new.id.as_str()).as_bytes()),
        adopts: Vec::new(),
    };
    let epoch = carried(parent, &[&new.id]);
    next(parent, change, members, epoch, by)
}

pub(crate) fn set_status(members: &[Member], ids: &[&DeviceId], status: Status) -> Vec<Member> {
    members
        .iter()
        .map(|m| {
            let mut m = m.clone();
            if ids.contains(&&m.device) {
                m.status = status;
            }
            m
        })
        .collect()
}

pub(crate) fn freeze_for(ids: &[&DeviceId]) -> Vec<Freeze> {
    let mut freeze: Vec<Freeze> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| Freeze {
            device: (*id).clone(),
            ictr: 40 + i as u64,
            ihash: Hash::of(format!("item head {}", id.as_str()).as_bytes()),
        })
        .collect();
    freeze.sort_by(|a, b| a.device.cmp(&b.device));
    freeze
}

pub(crate) fn remove(
    parent: &GroupVersion,
    by: &Dev,
    target: &DeviceId,
    cascade: &[&DeviceId],
    keep: &[&DeviceId],
) -> GroupVersion {
    let mut leaving: Vec<&DeviceId> = cascade
        .iter()
        .filter(|c| !keep.contains(c))
        .copied()
        .collect();
    leaving.push(target);
    let members = set_status(&parent.members, &leaving, Status::Removed);
    let mut cascade: Vec<DeviceId> = cascade.iter().map(|c| (*c).clone()).collect();
    cascade.sort();
    let mut keep: Vec<DeviceId> = keep.iter().map(|c| (*c).clone()).collect();
    keep.sort();
    let epoch = new_epoch(parent.v + 1, &members, parent.recovery_prev.is_some());
    let change = Change::Remove {
        device: target.clone(),
        cascade,
        keep,
        freeze: freeze_for(&leaving),
    };
    next(parent, change, members, epoch, by)
}

pub(crate) fn rotate(parent: &GroupVersion, by: &Dev) -> GroupVersion {
    let epoch = new_epoch(parent.v + 1, &parent.members, false);
    next(parent, Change::Rotate, parent.members.clone(), epoch, by)
}

pub(crate) fn caps(
    parent: &GroupVersion,
    by: &Dev,
    target: &DeviceId,
    grant: &[Cap],
    revoke: &[Cap],
) -> GroupVersion {
    let members = parent
        .members
        .iter()
        .map(|m| {
            let mut m = m.clone();
            if &m.device == target {
                m.caps.extend_from_slice(grant);
                m.caps.retain(|c| !revoke.contains(c));
                m.caps.sort();
                m.caps.dedup();
            }
            m
        })
        .collect();
    let change = Change::Caps {
        device: target.clone(),
        grant: grant.to_vec(),
        revoke: revoke.to_vec(),
    };
    let epoch = carried(parent, &[]);
    next(parent, change, members, epoch, by)
}

pub(crate) fn replace(
    parent: &GroupVersion,
    by: &Dev,
    old: &DeviceId,
    new: &Dev,
    caps: &[Cap],
) -> GroupVersion {
    let mut members = set_status(&parent.members, &[old], Status::Replaced);
    members.push(new.member(caps, Via::Code, Some(by), parent.v + 1));
    let members = sort(members);
    let epoch = new_epoch(parent.v + 1, &members, false);
    let change = Change::Replace {
        device: new.id.clone(),
        old: old.clone(),
        via: JoinVia::Code,
        transcript: Hash::of(format!("join transcript {}", new.id.as_str()).as_bytes()),
        freeze: freeze_for(&[old]),
    };
    next(parent, change, members, epoch, by)
}

pub(crate) fn clock_repair(parent: &GroupVersion, by: &Dev) -> GroupVersion {
    let counters = parent
        .members
        .iter()
        .filter(|m| m.status == Status::Active)
        .enumerate()
        .map(|(i, m)| Counter {
            device: m.device.clone(),
            ictr: 100 * (i as u64 + 1),
        })
        .collect();
    let change = Change::ClockRepair {
        r: 1_765_000_100_000,
        counters,
    };
    next(
        parent,
        change,
        parent.members.clone(),
        carried(parent, &[]),
        by,
    )
}

pub(crate) fn legacy_off(parent: &GroupVersion, by: &Dev) -> GroupVersion {
    next(
        parent,
        Change::LegacyOff,
        parent.members.clone(),
        carried(parent, &[]),
        by,
    )
}

/// A re-founding with the recovery key `key`, appended after `parent`, made from `seen`.
pub(crate) fn refound(
    parent: &GroupVersion,
    seen: &GroupVersion,
    key: &Key,
    names: &[&DeviceId],
    new: Option<&Dev>,
    recovery: Option<RecoveryKeys>,
) -> GroupVersion {
    let mut members: Vec<Member> = parent
        .members
        .iter()
        .map(|m| {
            let mut m = m.clone();
            if names.contains(&&m.device) {
                m.status = Status::Active;
            } else if m.status == Status::Active {
                m.status = Status::Removed;
            }
            m
        })
        .collect();
    if let Some(new) = new {
        let mut entry = new.member(
            &[Cap::Approves, Cap::AppKeys],
            Via::Recovery,
            None,
            seen.v + 1,
        );
        entry.added_by = None;
        members.push(entry);
    }
    // The freeze covers the devices active at `seen` that are not named.
    let dropped: Vec<&DeviceId> = seen
        .members
        .iter()
        .filter(|m| m.status == Status::Active && !names.contains(&&m.device))
        .map(|m| &m.device)
        .collect();
    let mut names: Vec<DeviceId> = names.iter().map(|n| (*n).clone()).collect();
    names.sort();
    let members = sort(members);
    let version = GroupVersion {
        v: parent.v + 1,
        parent: Some(parent.hash()),
        refound: parent.refound + 1,
        hlc: hlc(parent.v + 1),
        epoch: new_epoch(parent.v + 1, &members, false),
        members,
        recovery: recovery.clone().unwrap_or_else(|| parent.recovery.clone()),
        recovery_pending: None,
        recovery_prev: parent.recovery_prev.clone(),
        change: Change::Refound {
            names,
            new: new.map(|d| d.id.clone()),
            recovery,
            freeze: freeze_for(&dropped),
        },
        seen: Some(seen.head()),
        signer: Signer::Recovery,
        cosig: None,
        sig: Signature([0; 64]),
    };
    sign(version, key)
}

/// Encoding only: a version of a recovery kind, as the design states the shape today.
pub(crate) fn recovery_kind(
    cast: &Cast,
    parent: &GroupVersion,
    by: &Dev,
    change: Change,
    immediate: bool,
) -> GroupVersion {
    let mut version = next(
        parent,
        change,
        parent.members.clone(),
        carried(parent, &[]),
        by,
    );
    if let Change::RecoverySet { recovery } = &version.change {
        let recovery = recovery.clone();
        if immediate {
            version.recovery = recovery;
            version.epoch = new_epoch(version.v, &version.members, false);
            version.cosig = Some(
                cast.recovery
                    .sign(&version.cosignature_input(&group_of(&version))),
            );
        } else {
            version.recovery_pending = Some(RecoveryPending {
                // Null in the proposing version, which cannot hold its own hash.
                proposal: None,
                v: version.v,
                by: by.id.clone(),
                recovery,
            });
        }
    }
    sign(version, &by.key)
}

/// Encoding only: what a device signs in a wait report on `head`, naming the confirmation
/// "confirmation".
pub(crate) fn report_input(device: &DeviceId, head: &GroupVersion) -> Vec<u8> {
    WaitReport {
        device: device.clone(),
        v: head.v,
        hash: head.hash(),
        rw: Some(Hash::of(b"confirmation")),
        sig: Signature([0; 64]),
    }
    .signature_input()
}
