//! Verification steps 1 to 5 of a fetched group version, as pure functions of the version
//! and the state its parent left: extension, signer, state, epoch, and freeze.
//!
//! Not here: the served-time check and everything a served time ends (they land with the
//! recovery wait), the hold of a re-founding that names a device a removal already took out,
//! whether a box opens to the key `commit` names (only the box's holder can tell), and the
//! rules of the four recovery kinds, which return [`Judgement::NotJudged`].

use crate::check::{Check, on};
use crate::record::decode;
use crate::{
    BoxName, Cap, Change, DecodeError, DeviceId, Freeze, GroupVersion, Hash, Head, Member, SignKey,
    Signature, Signer, Status, Via,
};
use ring::signature::{ED25519, UnparsedPublicKey};

/// The relay's clock when it appended a version, in milliseconds, served beside the record
/// and outside its signature. Carried as data: nothing here reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ServedAt(pub u64);

/// One version as the relay serves it.
#[derive(Clone, Copy, Debug)]
pub struct ServedVersion<'a> {
    pub record: &'a [u8],
    pub at: ServedAt,
}

/// A version this device verified, with its hash. Only verification makes one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verified {
    version: GroupVersion,
    hash: Hash,
    at: ServedAt,
}

impl Verified {
    pub fn version(&self) -> &GroupVersion {
        &self.version
    }

    pub fn hash(&self) -> Hash {
        self.hash
    }

    pub fn head(&self) -> Head {
        Head {
            v: self.version.v,
            hash: self.hash,
        }
    }

    pub fn served_at(&self) -> ServedAt {
        self.at
    }

    /// The current epoch's id: this version's own hash when it started the epoch.
    pub fn epoch_id(&self) -> Hash {
        self.version.epoch.eid.unwrap_or(self.hash)
    }

    /// The members listed active.
    pub fn active(&self) -> impl Iterator<Item = &Member> {
        self.version
            .members
            .iter()
            .filter(|m| m.status == Status::Active)
    }
}

/// Why a version that decodes is not valid at its parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invalid {
    NotGenesis,
    NotNext,
    WrongParent,
    SeenAhead,
    SignerNotMember,
    SignerNotEntitled,
    BadSignature,
    DeviceKeys,
    Members,
    CapsNotSubset,
    HostTaken,
    DeviceKnown,
    Target,
    CapsChange,
    Cascade,
    Keep,
    RecoveryState,
    Count,
    EpochStart,
    EpochBoxes,
    EpochCarried,
    Freeze,
    FreezeEmptyHash,
    Counters,
    RefoundNotMember,
    RefoundNamesReplaced,
}

impl Invalid {
    pub fn code(self) -> &'static str {
        match self {
            Invalid::NotGenesis => "not-genesis",
            Invalid::NotNext => "not-next",
            Invalid::WrongParent => "wrong-parent",
            Invalid::SeenAhead => "seen-ahead",
            Invalid::SignerNotMember => "signer-not-member",
            Invalid::SignerNotEntitled => "signer-not-entitled",
            Invalid::BadSignature => "bad-signature",
            Invalid::DeviceKeys => "device-keys",
            Invalid::Members => "members-differ",
            Invalid::CapsNotSubset => "caps-not-subset",
            Invalid::HostTaken => "host-taken",
            Invalid::DeviceKnown => "device-known",
            Invalid::Target => "target",
            Invalid::CapsChange => "caps-change",
            Invalid::Cascade => "cascade-differs",
            Invalid::Keep => "keep-not-in-cascade",
            Invalid::RecoveryState => "recovery-differs",
            Invalid::Count => "count",
            Invalid::EpochStart => "epoch-start",
            Invalid::EpochBoxes => "epoch-boxes",
            Invalid::EpochCarried => "epoch-carried",
            Invalid::Freeze => "freeze-differs",
            Invalid::FreezeEmptyHash => "freeze-empty-hash",
            Invalid::Counters => "counters-differ",
            Invalid::RefoundNotMember => "refound-not-member",
            Invalid::RefoundNamesReplaced => "refound-names-replaced",
        }
    }
}

/// A version whose rules are not implemented. Never a verdict either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotJudged {
    /// One of the four recovery kinds, named.
    RecoveryKind(&'static str),
    /// A parent with a pending or held recovery key change.
    RecoveryState,
}

impl NotJudged {
    pub fn code(self) -> &'static str {
        match self {
            NotJudged::RecoveryKind(kind) => kind,
            NotJudged::RecoveryState => "recovery-state",
        }
    }
}

/// The outcome of judging one version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Judgement {
    Valid(Box<Verified>),
    Decode(DecodeError),
    Invalid(Invalid),
    /// Encoding only: the rules that would judge this are not implemented.
    NotJudged(NotJudged),
}

impl Judgement {
    /// `valid`, `decode:<reason>`, `invalid:<reason>`, or `not-judged:<what>`, as the shared
    /// fixture states outcomes.
    pub fn code(&self) -> String {
        match self {
            Judgement::Valid(_) => "valid".to_owned(),
            Judgement::Decode(e) => format!("decode:{}", e.code()),
            Judgement::Invalid(i) => format!("invalid:{}", i.code()),
            Judgement::NotJudged(n) => format!("not-judged:{}", n.code()),
        }
    }
}

/// What a fetch left: the last version that verified, how many of the served versions it
/// applied, and why it stopped, if it did. A version that fails is never the head.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fetch {
    pub head: Verified,
    pub applied: usize,
    pub stopped: Option<Judgement>,
}

enum Stop {
    Invalid(Invalid),
    NotJudged(NotJudged),
}

type Step = Result<(), Stop>;

fn require(check: Check, ok: bool, why: Invalid) -> Step {
    if on(check) && !ok {
        Err(Stop::Invalid(why))
    } else {
        Ok(())
    }
}

fn finish(version: GroupVersion, at: ServedAt, judged: Step) -> Judgement {
    match judged {
        Ok(()) => Judgement::Valid(Box::new(Verified {
            hash: version.hash(),
            version,
            at,
        })),
        Err(Stop::Invalid(why)) => Judgement::Invalid(why),
        Err(Stop::NotJudged(what)) => Judgement::NotJudged(what),
    }
}

/// Judges the first version of a chain.
pub fn verify_genesis(served: ServedVersion<'_>) -> Judgement {
    let version = match decode(served.record) {
        Ok(version) => version,
        Err(e) => return Judgement::Decode(e),
    };
    let judged = judge_genesis(&version);
    finish(version, served.at, judged)
}

fn judge_genesis(version: &GroupVersion) -> Step {
    if version.change.is_recovery_kind() {
        return Err(Stop::NotJudged(NotJudged::RecoveryKind(
            version.change.kind(),
        )));
    }
    require(
        Check::Extends,
        matches!(version.change, Change::Genesis),
        Invalid::NotGenesis,
    )?;
    let Some(first) = version.members.first() else {
        return Err(Stop::Invalid(Invalid::Members));
    };
    require(
        Check::Members,
        version.members.len() == 1
            && first.status == Status::Active
            && first.via == Via::Genesis
            && first.added_by.is_none()
            && first.added_at == 1
            && first.adopts.is_empty(),
        Invalid::Members,
    )?;
    require(
        Check::DeviceKeys,
        keys_derive_id(first),
        Invalid::DeviceKeys,
    )?;
    require(
        Check::SignerMember,
        version.signer == Signer::Device(first.device.clone()),
        Invalid::SignerNotMember,
    )?;
    signature(&first.sign, version)?;
    require(Check::Count, version.refound == 0, Invalid::Count)?;
    require(
        Check::RecoveryState,
        version.recovery_pending.is_none() && version.recovery_prev.is_none(),
        Invalid::RecoveryState,
    )?;
    epoch_starts(version)
}

/// Judges `served` as the version after `parent` (verification steps 1 to 5).
pub fn verify_next(parent: &Verified, served: ServedVersion<'_>) -> Judgement {
    let version = match decode(served.record) {
        Ok(version) => version,
        Err(e) => return Judgement::Decode(e),
    };
    let judged = judge_next(parent, &version);
    finish(version, served.at, judged)
}

fn judge_next(parent: &Verified, version: &GroupVersion) -> Step {
    not_judged(parent, version)?;
    require(
        Check::Extends,
        version.v == parent.version.v + 1,
        Invalid::NotNext,
    )?;
    require(
        Check::Extends,
        version.parent == Some(parent.hash),
        Invalid::WrongParent,
    )?;
    judge_change(parent, version)
}

fn not_judged(parent: &Verified, version: &GroupVersion) -> Step {
    if version.change.is_recovery_kind() {
        return Err(Stop::NotJudged(NotJudged::RecoveryKind(
            version.change.kind(),
        )));
    }
    if parent.version.recovery_pending.is_some() || parent.version.recovery_prev.is_some() {
        return Err(Stop::NotJudged(NotJudged::RecoveryState));
    }
    Ok(())
}

/// Judges served versions in order from `head`, step 1's way: each must extend the last one
/// verified, except a re-founding signed with the current recovery key whose count is higher
/// than any accepted. The first version that fails stops the fetch and leaves the head where
/// it was.
pub fn verify_fetch(head: &Verified, served: &[ServedVersion<'_>]) -> Fetch {
    let mut current = head.clone();
    for (applied, item) in served.iter().enumerate() {
        let judgement = match decode(item.record) {
            Err(e) => Judgement::Decode(e),
            Ok(version) => {
                let across = matches!(version.change, Change::Refound { .. })
                    && version.parent != Some(current.hash);
                let judged = if across {
                    not_judged(&current, &version)
                        .and_then(|()| judge_refound(&current, &version, true))
                } else {
                    judge_next(&current, &version)
                };
                finish(version, item.at, judged)
            }
        };
        match judgement {
            Judgement::Valid(next) => current = *next,
            stopped => {
                return Fetch {
                    head: current,
                    applied,
                    stopped: Some(stopped),
                };
            }
        }
    }
    Fetch {
        applied: served.len(),
        head: current,
        stopped: None,
    }
}

fn judge_change(parent: &Verified, version: &GroupVersion) -> Step {
    let state = &parent.version;
    if let Change::Refound { .. } = version.change {
        return judge_refound(parent, version, false);
    }
    let Signer::Device(signer_id) = &version.signer else {
        return Err(Stop::Invalid(Invalid::SignerNotMember));
    };
    // Without the membership check (a test's mutant) a listed but inactive signer passes.
    let Some(signer) = entry(&state.members, signer_id) else {
        return Err(Stop::Invalid(Invalid::SignerNotMember));
    };
    require(
        Check::SignerMember,
        signer.status == Status::Active,
        Invalid::SignerNotMember,
    )?;
    let approves = signer.caps.contains(&Cap::Approves);
    let entitled = match &version.change {
        Change::Remove { device, .. } => approves || device == signer_id,
        _ => approves,
    };
    require(Check::SignerEntitled, entitled, Invalid::SignerNotEntitled)?;
    signature(&signer.sign, version)?;
    require(
        Check::Count,
        version.refound == state.refound,
        Invalid::Count,
    )?;
    require(
        Check::RecoveryState,
        version.recovery == state.recovery
            && version.recovery_pending == state.recovery_pending
            && version.recovery_prev == state.recovery_prev,
        Invalid::RecoveryState,
    )?;
    match &version.change {
        Change::Add { device, via, .. } => {
            require(
                Check::NewDevice,
                entry(&state.members, device).is_none(),
                Invalid::DeviceKnown,
            )?;
            let new = new_entry(version, device)?;
            require(
                Check::CapsSubset,
                subset(&new.caps, &signer.caps),
                Invalid::CapsNotSubset,
            )?;
            require(
                Check::HostFree,
                !state
                    .members
                    .iter()
                    .any(|m| m.status == Status::Active && m.host == new.host),
                Invalid::HostTaken,
            )?;
            let expected = Member {
                status: Status::Active,
                via: via.via(),
                added_by: Some(signer_id.clone()),
                added_at: version.v,
                ..new.clone()
            };
            let mut members = state.members.clone();
            members.push(expected);
            members_equal(version, members)?;
            epoch_carried(parent, version, vec![BoxName::Device(device.clone())])
        }
        Change::Replace {
            device, old, via, ..
        } => {
            let old_entry = entry(&state.members, old).filter(|m| m.status == Status::Active);
            require(Check::Target, old_entry.is_some(), Invalid::Target)?;
            let Some(old_entry) = entry(&state.members, old) else {
                return Err(Stop::Invalid(Invalid::Target));
            };
            require(
                Check::NewDevice,
                entry(&state.members, device).is_none(),
                Invalid::DeviceKnown,
            )?;
            let new = new_entry(version, device)?;
            require(
                Check::CapsSubset,
                subset(&new.caps, &signer.caps),
                Invalid::CapsNotSubset,
            )?;
            let expected = Member {
                host: old_entry.host.clone(),
                status: Status::Active,
                via: via.via(),
                added_by: Some(signer_id.clone()),
                added_at: version.v,
                adopts: Vec::new(),
                ..new.clone()
            };
            let mut members = with_status(&state.members, |m| {
                (&m.device == old).then_some(Status::Replaced)
            });
            members.push(expected);
            members_equal(version, members)?;
            // A restored device whose old key lived in a copyable store needs a new epoch;
            // the record says which by starting one or not.
            if version.epoch.eid.is_none() {
                epoch_starts(version)
            } else {
                epoch_carried(parent, version, vec![BoxName::Device(device.clone())])
            }
        }
        Change::Remove {
            device,
            cascade,
            keep,
            freeze,
        } => {
            require(
                Check::Target,
                entry(&state.members, device).is_some_and(|m| m.status == Status::Active),
                Invalid::Target,
            )?;
            require(
                Check::Cascade,
                *cascade == cascade_of(&state.members, device, signer_id),
                Invalid::Cascade,
            )?;
            require(
                Check::Keep,
                keep.iter().all(|k| cascade.contains(k)),
                Invalid::Keep,
            )?;
            let mut leaving: Vec<DeviceId> = cascade
                .iter()
                .filter(|c| !keep.contains(c))
                .cloned()
                .collect();
            leaving.push(device.clone());
            leaving.sort();
            let members = with_status(&state.members, |m| {
                leaving.contains(&m.device).then_some(Status::Removed)
            });
            members_equal(version, members)?;
            freeze_covers(freeze, &leaving)?;
            epoch_starts(version)
        }
        Change::Rotate => {
            members_equal(version, state.members.clone())?;
            epoch_starts(version)
        }
        Change::Caps {
            device,
            grant,
            revoke,
        } => {
            let target = entry(&state.members, device)
                .filter(|m| m.status == Status::Active && &m.device != signer_id);
            require(Check::Target, target.is_some(), Invalid::Target)?;
            let Some(target) = entry(&state.members, device) else {
                return Err(Stop::Invalid(Invalid::Target));
            };
            require(
                Check::CapsSubset,
                subset(grant, &signer.caps),
                Invalid::CapsNotSubset,
            )?;
            require(
                Check::CapsChange,
                !(grant.is_empty() && revoke.is_empty())
                    && grant.iter().all(|c| !target.caps.contains(c))
                    && subset(revoke, &target.caps),
                Invalid::CapsChange,
            )?;
            let mut caps: Vec<Cap> = target
                .caps
                .iter()
                .chain(grant)
                .filter(|c| !revoke.contains(c))
                .copied()
                .collect();
            caps.sort();
            caps.dedup();
            let members = state
                .members
                .iter()
                .map(|m| {
                    if &m.device == device {
                        Member {
                            caps: caps.clone(),
                            ..m.clone()
                        }
                    } else {
                        m.clone()
                    }
                })
                .collect();
            members_equal(version, members)?;
            epoch_carried(parent, version, Vec::new())
        }
        Change::ClockRepair { counters, .. } => {
            let named: Vec<&DeviceId> = counters.iter().map(|c| &c.device).collect();
            let active: Vec<&DeviceId> = state
                .members
                .iter()
                .filter(|m| m.status == Status::Active)
                .map(|m| &m.device)
                .collect();
            require(Check::Counters, named == active, Invalid::Counters)?;
            members_equal(version, state.members.clone())?;
            epoch_carried(parent, version, Vec::new())
        }
        Change::LegacyOff => {
            members_equal(version, state.members.clone())?;
            epoch_carried(parent, version, Vec::new())
        }
        // Genesis has no parent, and decode refuses one with a parent; the other kinds are
        // handled before this match.
        Change::Genesis
        | Change::Refound { .. }
        | Change::RecoverySet { .. }
        | Change::RecoveryConfirm { .. }
        | Change::RecoveryFinal { .. }
        | Change::RecoveryCancel { .. } => Err(Stop::Invalid(Invalid::NotNext)),
    }
}

/// A re-founding, judged at the state it was appended after. `across` is step 1's exception:
/// the version does not extend this device's head, so only what this device can know is
/// judged (the devices it names against its own chain, the new device, the recovery key,
/// the count, and the epoch); entries for devices it does not name come from a chain this
/// device never verified and are not compared.
fn judge_refound(parent: &Verified, version: &GroupVersion, across: bool) -> Step {
    let state = &parent.version;
    let Change::Refound {
        names,
        new,
        recovery,
        freeze,
    } = &version.change
    else {
        return Err(Stop::Invalid(Invalid::NotNext));
    };
    if !across {
        require(
            Check::Extends,
            version.v == state.v + 1 && version.parent == Some(parent.hash),
            Invalid::NotNext,
        )?;
        require(
            Check::Extends,
            version.seen.is_some_and(|seen| seen.v <= state.v),
            Invalid::SeenAhead,
        )?;
    }
    require(
        Check::Count,
        version.refound > state.refound,
        Invalid::Count,
    )?;
    signature(&state.recovery.sign, version)?;
    for name in names {
        match entry(&state.members, name) {
            None => require(Check::RefoundNamed, false, Invalid::RefoundNotMember)?,
            Some(m) => require(
                Check::RefoundNamed,
                m.status != Status::Replaced,
                Invalid::RefoundNamesReplaced,
            )?,
        }
    }
    let new_member = match new {
        None => None,
        Some(id) => {
            require(
                Check::NewDevice,
                entry(&state.members, id).is_none(),
                Invalid::DeviceKnown,
            )?;
            let new = new_entry(version, id)?;
            require(
                Check::HostFree,
                !state
                    .members
                    .iter()
                    .any(|m| names.contains(&m.device) && m.host == new.host),
                Invalid::HostTaken,
            )?;
            Some(Member {
                status: Status::Active,
                via: Via::Recovery,
                added_by: None,
                added_at: version.seen.map_or(0, |seen| seen.v + 1),
                adopts: Vec::new(),
                ..new.clone()
            })
        }
    };
    require(
        Check::RecoveryState,
        version.recovery == recovery.clone().unwrap_or_else(|| state.recovery.clone())
            && version.recovery_pending.is_none()
            && version.recovery_prev == state.recovery_prev,
        Invalid::RecoveryState,
    )?;
    if across {
        // Each named entry is this device's own record of it, made active again.
        let named_agree = names.iter().all(|name| {
            entry(&state.members, name).map(|m| Member {
                status: Status::Active,
                ..m.clone()
            }) == entry(&version.members, name).cloned()
        });
        let new_agrees = new_member
            .as_ref()
            .is_none_or(|m| entry(&version.members, &m.device) == Some(m));
        require(Check::Members, named_agree && new_agrees, Invalid::Members)?;
        require(
            Check::Freeze,
            freeze.iter().all(|f| !names.contains(&f.device)) && empty_hash_rule(freeze),
            Invalid::Freeze,
        )?;
    } else {
        let mut members = with_status(&state.members, |m| {
            if names.contains(&m.device) {
                Some(Status::Active)
            } else if m.status == Status::Active {
                Some(Status::Removed)
            } else {
                None
            }
        });
        members.extend(new_member);
        members_equal(version, members)?;
        let dropped: Vec<DeviceId> = state
            .members
            .iter()
            .filter(|m| m.status == Status::Active && !names.contains(&m.device))
            .map(|m| m.device.clone())
            .collect();
        freeze_covers(freeze, &dropped)?;
    }
    epoch_starts(version)
}

fn entry<'a>(members: &'a [Member], id: &DeviceId) -> Option<&'a Member> {
    members.iter().find(|m| &m.device == id)
}

/// The record's entry for a device the version brings in; its id must be its keys' id.
fn new_entry<'a>(version: &'a GroupVersion, id: &DeviceId) -> Result<&'a Member, Stop> {
    let Some(new) = entry(&version.members, id) else {
        return Err(Stop::Invalid(Invalid::Members));
    };
    require(Check::DeviceKeys, keys_derive_id(new), Invalid::DeviceKeys)?;
    Ok(new)
}

fn keys_derive_id(member: &Member) -> bool {
    DeviceId::from_keys(&member.sign, &member.boxk) == member.device
}

fn subset(caps: &[Cap], of: &[Cap]) -> bool {
    caps.iter().all(|c| of.contains(c))
}

fn with_status(members: &[Member], change: impl Fn(&Member) -> Option<Status>) -> Vec<Member> {
    members
        .iter()
        .map(|m| Member {
            status: change(m).unwrap_or(m.status),
            ..m.clone()
        })
        .collect()
}

fn members_equal(version: &GroupVersion, mut expected: Vec<Member>) -> Step {
    expected.sort_by(|a, b| a.device.cmp(&b.device));
    require(
        Check::Members,
        version.members == expected,
        Invalid::Members,
    )
}

/// Every active device, other than the signer, whose line of adders reaches the target
/// before it reaches the signer. The line passes through removed and replaced entries.
fn cascade_of(members: &[Member], target: &DeviceId, signer: &DeviceId) -> Vec<DeviceId> {
    let mut out: Vec<DeviceId> = members
        .iter()
        .filter(|m| m.status == Status::Active && &m.device != signer && &m.device != target)
        .filter(|m| {
            let mut adder = m.added_by.as_ref();
            // A line is at most as long as the list; a longer one is a cycle.
            for _ in 0..members.len() {
                match adder {
                    None => return false,
                    Some(a) if a == signer => return false,
                    Some(a) if a == target => return true,
                    Some(a) => adder = entry(members, a).and_then(|m| m.added_by.as_ref()),
                }
            }
            false
        })
        .map(|m| m.device.clone())
        .collect();
    out.sort();
    out
}

/// One freeze entry for each device that leaves, and no other.
fn freeze_covers(freeze: &[Freeze], leaving: &[DeviceId]) -> Step {
    let named: Vec<&DeviceId> = freeze.iter().map(|f| &f.device).collect();
    let leaving: Vec<&DeviceId> = leaving.iter().collect();
    require(Check::Freeze, named == leaving, Invalid::Freeze)?;
    require(
        Check::Freeze,
        empty_hash_rule(freeze),
        Invalid::FreezeEmptyHash,
    )
}

/// A device that signed no item freezes at counter 0, whose hash is the empty hash; a device
/// that signed one never freezes at the empty hash.
fn empty_hash_rule(freeze: &[Freeze]) -> bool {
    freeze
        .iter()
        .all(|f| (f.ictr == 0) == (f.ihash == Hash::EMPTY))
}

fn signature(key: &SignKey, version: &GroupVersion) -> Step {
    require(
        Check::Signature,
        verify_ed25519(key, &version.signature_input(), &version.sig),
        Invalid::BadSignature,
    )
}

fn verify_ed25519(key: &SignKey, message: &[u8], sig: &Signature) -> bool {
    UnparsedPublicKey::new(&ED25519, &key.0)
        .verify(message, &sig.0)
        .is_ok()
}

/// A version that starts an epoch leaves its id empty (its own hash is the id) and boxes the
/// key to exactly the members it leaves active, the recovery key, and the previous recovery
/// key while one is held.
fn epoch_starts(version: &GroupVersion) -> Step {
    require(
        Check::EpochStart,
        version.epoch.eid.is_none(),
        Invalid::EpochStart,
    )?;
    let mut expected: Vec<BoxName> = version
        .members
        .iter()
        .filter(|m| m.status == Status::Active)
        .map(|m| BoxName::Device(m.device.clone()))
        .collect();
    expected.push(BoxName::Recovery);
    if version.recovery_prev.is_some() {
        expected.push(BoxName::RecoveryPrev);
    }
    boxes_named(version, &expected)
}

/// A version that does not start an epoch names the parent's epoch and commitment, and boxes
/// the key only to a device it brings in.
fn epoch_carried(parent: &Verified, version: &GroupVersion, expected: Vec<BoxName>) -> Step {
    require(
        Check::EpochStart,
        version.epoch.eid.is_some(),
        Invalid::EpochStart,
    )?;
    require(
        Check::EpochCarried,
        version.epoch.eid == Some(parent.epoch_id())
            && version.epoch.commit == parent.version.epoch.commit,
        Invalid::EpochCarried,
    )?;
    boxes_named(version, &expected)
}

fn boxes_named(version: &GroupVersion, expected: &[BoxName]) -> Step {
    let named: Vec<&BoxName> = version.epoch.boxes.iter().map(|(name, _)| name).collect();
    let expected: Vec<&BoxName> = expected.iter().collect();
    require(Check::EpochBoxes, named == expected, Invalid::EpochBoxes)
}
