// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Verification steps 1 to 5 of a fetched group version, as pure functions of the version
//! and the chain this device verified: extension, signer, state, epoch, and freeze.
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

/// How far above the highest count a device accepted a re-founding met across a fork may
/// go. In order the count is exactly one more than the parent's.
pub const ACROSS_COUNT_STEP: u64 = 64;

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
    group: Hash,
    forgotten: Vec<Member>,
    frozen_at_zero: Vec<DeviceId>,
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

    /// The group id: the genesis version's hash.
    pub fn group_id(&self) -> Hash {
        self.group
    }

    /// The current epoch's id. A version that starts an epoch names none; the id is then its
    /// own hash, or for a re-founding the hash of its signature input.
    pub fn epoch_id(&self) -> Hash {
        match self.version.epoch.eid {
            Some(eid) => eid,
            None if on(Check::RefoundEpochId)
                && matches!(self.version.change, Change::Refound { .. }) =>
            {
                Hash::of(&self.version.signature_input(&self.group))
            }
            None => self.hash,
        }
    }

    /// The members listed active.
    pub fn active(&self) -> impl Iterator<Item = &Member> {
        self.version
            .members
            .iter()
            .filter(|m| m.status == Status::Active)
    }

    /// A re-founding met across a fork whose `seen` this device could not find: the entries
    /// this device held that the record does not list. The caller keeps them apart from the
    /// compared state, as removed, with a freeze at counter 0; their keys are never added
    /// again and none of their items is accepted.
    pub fn forgotten(&self) -> &[Member] {
        &self.forgotten
    }

    /// A re-founding: the devices that were active before it, that it neither names nor
    /// freezes, and that are therefore frozen at counter 0 (none of their items is accepted).
    pub fn frozen_at_zero(&self) -> &[DeviceId] {
        &self.frozen_at_zero
    }
}

/// Why a version that decodes is not valid at its parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invalid {
    NotGenesis,
    NotNext,
    WrongParent,
    NotForward,
    SeenAhead,
    SeenOffChain,
    SignerNotMember,
    SignerNotEntitled,
    BadSignature,
    GenesisShape,
    OptionalField,
    RefoundNames,
    Members,
    CapsRestored,
    CapsNotSubset,
    HostTaken,
    DeviceKnown,
    Target,
    ReplacesSigner,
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
            Invalid::NotForward => "not-forward",
            Invalid::SeenAhead => "seen-ahead",
            Invalid::SeenOffChain => "seen-off-chain",
            Invalid::SignerNotMember => "signer-not-member",
            Invalid::SignerNotEntitled => "signer-not-entitled",
            Invalid::BadSignature => "bad-signature",
            Invalid::GenesisShape => "genesis-shape",
            Invalid::OptionalField => "optional-field",
            Invalid::RefoundNames => "refound-names",
            Invalid::Members => "members-differ",
            Invalid::CapsRestored => "caps-restored",
            Invalid::CapsNotSubset => "caps-not-subset",
            Invalid::HostTaken => "host-taken",
            Invalid::DeviceKnown => "device-known",
            Invalid::Target => "target",
            Invalid::ReplacesSigner => "replaces-signer",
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

/// The outcome of judging one version. The class (valid, invalid, refused at decode, not
/// judged) is what a second implementation must match; the reason inside depends on the
/// order checks run in and is informative.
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

/// The versions this device verified that it knows lie on the way to its head, ascending,
/// and the group id. After a re-founding met across a fork, only what the re-founding binds
/// is kept: the versions up to its `seen`, when this device held `seen`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chain {
    group: Hash,
    versions: Vec<Verified>,
    forgotten: Vec<Member>,
}

/// Where a re-founding's `seen` is, seen from this device's chain.
enum Located<'a> {
    /// A version this device verified, on the way to its head.
    On(&'a Verified),
    /// This device holds another version at that number.
    Off,
    /// This device holds no version at that number.
    Unknown,
}

impl Chain {
    /// A chain of one verified genesis.
    pub fn start(served: ServedVersion<'_>) -> Result<Chain, Judgement> {
        match verify_genesis(served) {
            Judgement::Valid(genesis) => Ok(Chain {
                group: genesis.hash,
                versions: vec![*genesis],
                forgotten: Vec::new(),
            }),
            other => Err(other),
        }
    }

    pub fn head(&self) -> &Verified {
        // A chain is never empty: it starts at a genesis and only grows or keeps its head.
        &self.versions[self.versions.len() - 1]
    }

    pub fn group_id(&self) -> Hash {
        self.group
    }

    pub fn versions(&self) -> &[Verified] {
        &self.versions
    }

    /// Every entry this device held that a re-founding met across a fork did not list. The
    /// caller keeps them apart from the compared state, as removed with a freeze at counter
    /// 0. Any later version that lists one of their ids, in any status, is invalid. The list
    /// has no bound of its own: each re-founding met across a fork adds at most the 256
    /// entries a record can hold, and it lives beside the chain, not in any record.
    pub fn forgotten(&self) -> &[Member] {
        &self.forgotten
    }

    /// Any version that lists a forgotten id, in any status, is invalid, for good.
    fn lists_none_forgotten(&self, version: &GroupVersion) -> Step {
        require(
            Check::Forgotten,
            !version
                .members
                .iter()
                .any(|m| entry(&self.forgotten, &m.device).is_some()),
            Invalid::DeviceKnown,
        )
    }

    fn locate(&self, seen: Head) -> Located<'_> {
        match self.versions.iter().find(|known| known.version.v == seen.v) {
            Some(known) if known.hash == seen.hash => Located::On(known),
            Some(_) => Located::Off,
            None if seen.v > self.head().version.v => Located::Off,
            None => Located::Unknown,
        }
    }

    /// The chain with `next` as its head: appended in order, or after a re-founding met
    /// across a fork, the versions up to the `seen` it binds and then the re-founding.
    fn extended(&self, next: Verified, across: bool) -> Chain {
        let mut versions = if across {
            match next.version.seen.map(|seen| self.locate(seen)) {
                Some(Located::On(at)) => {
                    let v = at.version.v;
                    self.versions
                        .iter()
                        .filter(|known| known.version.v <= v)
                        .cloned()
                        .collect()
                }
                _ => Vec::new(),
            }
        } else {
            self.versions.clone()
        };
        // A test's mutant keeps the list for one version only.
        let mut forgotten = if on(Check::ForgottenKept) {
            self.forgotten.clone()
        } else {
            Vec::new()
        };
        for gone in next.forgotten() {
            if entry(&forgotten, &gone.device).is_none() {
                forgotten.push(gone.clone());
            }
        }
        forgotten.sort_by(|a, b| a.device.cmp(&b.device));
        versions.push(next);
        Chain {
            group: self.group,
            versions,
            forgotten,
        }
    }
}

/// What a fetch left: the chain up to the last version that verified, how many of the
/// served versions it applied, and why it stopped, if it did. A version that fails is never
/// the head.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fetch {
    pub chain: Chain,
    pub applied: usize,
    pub stopped: Option<Judgement>,
}

enum Stop {
    Invalid(Invalid),
    NotJudged(NotJudged),
}

type Step<T = ()> = Result<T, Stop>;

/// What judging a re-founding learned beyond its verdict.
#[derive(Default)]
struct Learned {
    forgotten: Vec<Member>,
    frozen_at_zero: Vec<DeviceId>,
}

fn require(check: Check, ok: bool, why: Invalid) -> Step {
    if on(check) && !ok {
        Err(Stop::Invalid(why))
    } else {
        Ok(())
    }
}

fn finish(version: GroupVersion, at: ServedAt, group: Hash, judged: Step<Learned>) -> Judgement {
    match judged {
        Ok(learned) => {
            let hash = version.hash();
            Judgement::Valid(Box::new(Verified {
                // The genesis version is its own group.
                group: if matches!(version.change, Change::Genesis) {
                    hash
                } else {
                    group
                },
                hash,
                version,
                at,
                forgotten: learned.forgotten,
                frozen_at_zero: learned.frozen_at_zero,
            }))
        }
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
    let judged = judge_genesis(&version).map(|()| Learned::default());
    finish(version, served.at, Hash::EMPTY, judged)
}

fn judge_genesis(version: &GroupVersion) -> Step {
    if version.change.is_recovery_kind() {
        return Err(Stop::NotJudged(NotJudged::RecoveryKind(
            version.change.kind(),
        )));
    }
    form(version)?;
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
            && first.added_by.is_none(),
        Invalid::Members,
    )?;
    require(Check::AddedAt, first.added_at == 1, Invalid::Members)?;
    require(
        Check::SignerMember,
        version.signer == Signer::Device(first.device.clone()),
        Invalid::SignerNotMember,
    )?;
    // The genesis version's group id is 32 zero bytes: it cannot hold its own hash.
    signature(&first.sign, version, &Hash::EMPTY)?;
    require(Check::Count, version.refound == 0, Invalid::Count)?;
    require(
        Check::RecoveryState,
        version.recovery_pending.is_none() && version.recovery_prev.is_none(),
        Invalid::RecoveryState,
    )?;
    epoch_starts(version)
}

/// Judges `served` as the version after the chain's head (verification steps 1 to 5).
pub fn verify_next(chain: &Chain, served: ServedVersion<'_>) -> Judgement {
    let version = match decode(served.record) {
        Ok(version) => version,
        Err(e) => return Judgement::Decode(e),
    };
    let judged = judge_next(chain, &version);
    finish(version, served.at, chain.group, judged)
}

fn judge_next(chain: &Chain, version: &GroupVersion) -> Step<Learned> {
    let parent = chain.head();
    not_judged(parent, version)?;
    form(version)?;
    chain.lists_none_forgotten(version)?;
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
    if matches!(version.change, Change::Refound { .. }) {
        judge_refound(chain, version, false)
    } else {
        judge_change(chain, version).map(|()| Learned::default())
    }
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

/// Judges served versions in order from the chain's head, step 1's way: each must extend
/// the last one verified, except a re-founding signed with the current recovery key whose
/// count is above any accepted (met across a fork). The first version that fails stops the
/// fetch and leaves the head where it was.
pub fn verify_fetch(chain: &Chain, served: &[ServedVersion<'_>]) -> Fetch {
    let mut current = chain.clone();
    for (applied, item) in served.iter().enumerate() {
        let (judgement, across) = match decode(item.record) {
            Err(e) => (Judgement::Decode(e), false),
            Ok(version) => {
                let across = matches!(version.change, Change::Refound { .. })
                    && version.parent != Some(current.head().hash);
                let judged = if across {
                    not_judged(current.head(), &version)
                        .and_then(|()| form(&version))
                        .and_then(|()| current.lists_none_forgotten(&version))
                        .and_then(|()| judge_refound(&current, &version, true))
                } else {
                    judge_next(&current, &version)
                };
                (finish(version, item.at, current.group, judged), across)
            }
        };
        match judgement {
            Judgement::Valid(next) => current = current.extended(*next, across),
            stopped => {
                return Fetch {
                    chain: current,
                    applied,
                    stopped: Some(stopped),
                };
            }
        }
    }
    Fetch {
        applied: served.len(),
        chain: current,
        stopped: None,
    }
}

fn judge_change(chain: &Chain, version: &GroupVersion) -> Step {
    let parent = chain.head();
    let group = &chain.group;
    let state = &parent.version;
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
    signature(&signer.sign, version, group)?;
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
                added_at: added_at(version.v, new),
                ..new.clone()
            };
            let mut members = state.members.clone();
            members.push(expected);
            members_equal(version, members)?;
            epoch_carried(parent, version, vec![BoxName::Device(device.clone())])
        }
        Change::Replace {
            device,
            old,
            via,
            freeze,
            ..
        } => {
            let old_entry = entry(&state.members, old).filter(|m| m.status == Status::Active);
            require(Check::Target, old_entry.is_some(), Invalid::Target)?;
            let Some(old_entry) = entry(&state.members, old) else {
                return Err(Stop::Invalid(Invalid::Target));
            };
            require(
                Check::ReplaceSelf,
                old != signer_id,
                Invalid::ReplacesSigner,
            )?;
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
                host: if on(Check::ReplaceHost) {
                    old_entry.host.clone()
                } else {
                    new.host.clone()
                },
                status: Status::Active,
                via: via.via(),
                added_by: Some(signer_id.clone()),
                added_at: added_at(version.v, new),
                ..new.clone()
            };
            let mut members = with_status(&state.members, |m| {
                (&m.device == old).then_some(Status::Replaced)
            });
            members.push(expected);
            members_equal(version, members)?;
            if on(Check::ReplaceFreeze) {
                freeze_covers(freeze, std::slice::from_ref(old))?;
            }
            // Nothing in the record can show where the old key lived, so every replacement
            // starts an epoch.
            epoch_starts(version)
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

/// A new entry's `added_at` is its version's `v`. A test's mutant takes the record's word.
fn added_at(v: u64, new: &Member) -> u64 {
    if on(Check::AddedAt) { v } else { new.added_at }
}

/// The count rule. In order, a re-founding's count is exactly one more than the parent's
/// (the highest on the chain, since counts never fall). Across a fork this device cannot see
/// the chain's count: it takes one above the highest it accepted by 1 to 64.
fn count_holds(accepted: u64, count: u64, across: bool) -> bool {
    if across {
        let limit = if on(Check::CountAcross) {
            ACROSS_COUNT_STEP
        } else {
            u64::MAX
        };
        count > accepted && count - accepted <= limit
    } else {
        count == accepted + 1
    }
}

/// A re-founding. In order (`across` false) it extends the head; across a fork (step 1's
/// exception) the relay put it after a head this device does not hold. Either way it is
/// judged against the state at its `seen` when this device holds `seen`, and otherwise by
/// what this device can know: its own entries are kept and none is named back to life.
fn judge_refound(chain: &Chain, version: &GroupVersion, across: bool) -> Step<Learned> {
    let head = chain.head();
    let state = &head.version;
    let Change::Refound {
        names,
        new,
        recovery,
        freeze,
    } = &version.change
    else {
        return Err(Stop::Invalid(Invalid::NotNext));
    };
    // Decode makes every re-founding carry `seen`.
    let Some(seen) = version.seen else {
        return Err(Stop::Invalid(Invalid::SeenAhead));
    };
    require(
        Check::Count,
        count_holds(state.refound, version.refound, across),
        Invalid::Count,
    )?;
    if across {
        require(Check::HeadForward, version.v > state.v, Invalid::NotForward)?;
    } else {
        require(Check::Extends, seen.v <= state.v, Invalid::SeenAhead)?;
    }
    signature(&state.recovery.sign, version, &chain.group)?;
    let located = chain.locate(seen);
    if !across && matches!(located, Located::Off) {
        require(Check::SeenOnChain, false, Invalid::SeenOffChain)?;
    }
    let base = match located {
        Located::On(at) => Some(&at.version),
        Located::Off | Located::Unknown => None,
    };
    // What the named set and the recovery fields are judged against: the state at `seen`,
    // or this device's own state when it does not hold `seen`.
    let known = base.unwrap_or(state);
    for name in names {
        match entry(&known.members, name) {
            // In order the parent holds every entry; with `seen` held, so does its state.
            None if base.is_some() || !across => {
                require(Check::RefoundNamed, false, Invalid::RefoundNotMember)?;
            }
            // Across without `seen` held: a named device this device holds in neither state
            // could only be the newcomer, which is not named. Any other shows a split.
            None => require(Check::AcrossNamed, false, Invalid::RefoundNotMember)?,
            Some(m) => {
                let now = entry(&state.members, name).map_or(m.status, |n| n.status);
                require(
                    Check::RefoundNamed,
                    m.status != Status::Replaced && now != Status::Replaced,
                    Invalid::RefoundNamesReplaced,
                )?;
            }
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
                !version
                    .members
                    .iter()
                    .any(|m| names.contains(&m.device) && m.host == new.host),
                Invalid::HostTaken,
            )?;
            Some(Member {
                status: Status::Active,
                via: Via::Recovery,
                added_by: None,
                added_at: seen.v + 1,
                ..new.clone()
            })
        }
    };
    require(
        Check::RecoveryState,
        version.recovery == recovery.clone().unwrap_or_else(|| known.recovery.clone())
            && version.recovery_prev == known.recovery_prev,
        Invalid::RecoveryState,
    )?;
    require(
        Check::RefoundPending,
        version.recovery_pending.is_none(),
        Invalid::RecoveryState,
    )?;
    let mut learned = Learned::default();
    if !across {
        // In order the whole list is recomputed from the parent, whether or not this device
        // holds `seen`; only the freeze needs `seen`.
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
    } else {
        // Across a fork: every entry this device holds is kept, and none is named back from
        // `replaced`, or from `removed` unless the state at `seen` listed it. The new device
        // is exactly as derived.
        if on(Check::AcrossNew)
            && let Some(expected) = &new_member
        {
            require(
                Check::Members,
                entry(&version.members, &expected.device) == Some(expected),
                Invalid::Members,
            )?;
        }
        for own in &state.members {
            let Some(listed) = entry(&version.members, &own.device) else {
                if base.is_some() {
                    // `seen` is on this device's chain, so the record holds every entry.
                    require(Check::AcrossEntries, false, Invalid::Members)?;
                } else {
                    learned.forgotten.push(own.clone());
                }
                continue;
            };
            // Every listed entry, named or not, equals in every field but its status the
            // entry at `seen` when this device holds `seen`, else its own: so no entry gains
            // a capability, a key, or a host here to carry into a later version. Decode bound
            // each id to its keys.
            let named = names.contains(&own.device);
            let at_seen = base.and_then(|b| entry(&b.members, &own.device));
            let reference = at_seen.unwrap_or(own);
            require(
                Check::AcrossFields,
                Member {
                    status: listed.status,
                    ..reference.clone()
                } == *listed,
                Invalid::Members,
            )?;
            // Nor does it restore a capability this device has since seen revoked: the
            // listed capabilities are also within this device's own entry's. Otherwise the
            // person resolves the split by re-founding with the narrower set.
            require(
                Check::AcrossCapsOwn,
                subset(&listed.caps, &own.caps),
                Invalid::CapsRestored,
            )?;
            let status_kept = match own.status {
                Status::Replaced => listed.status == Status::Replaced,
                // A removed entry comes back only when the state at `seen` had it.
                Status::Removed => listed.status == Status::Removed || (named && at_seen.is_some()),
                Status::Active => {
                    listed.status
                        == if named {
                            Status::Active
                        } else {
                            Status::Removed
                        }
                }
            };
            require(Check::AcrossEntries, status_kept, Invalid::Members)?;
        }
    }
    // The freeze: one entry for each device active at `seen` that is not named. Devices
    // active at the parent but not at `seen`, and not named, are dropped at counter 0.
    // A test's mutant judges the freeze against the parent in order, or by the weaker rule
    // across a fork with `seen` held.
    let base = match base {
        Some(_) if across && !on(Check::FreezeHeld) => None,
        Some(_) if !on(Check::FreezeAtSeen) => Some(state),
        base => base,
    };
    match base {
        Some(at_seen) => {
            let dropped: Vec<DeviceId> = at_seen
                .members
                .iter()
                .filter(|m| m.status == Status::Active && !names.contains(&m.device))
                .map(|m| m.device.clone())
                .collect();
            freeze_covers(freeze, &dropped)?;
        }
        None => require(
            Check::Freeze,
            freeze.iter().all(|f| !names.contains(&f.device)) && empty_hash_rule(freeze),
            Invalid::Freeze,
        )?,
    }
    learned.frozen_at_zero = state
        .members
        .iter()
        .filter(|m| {
            m.status == Status::Active
                && !names.contains(&m.device)
                && !(on(Check::FrozenFreeze) && freeze.iter().any(|f| f.device == m.device))
        })
        .map(|m| m.device.clone())
        .collect();
    epoch_starts(version)?;
    Ok(learned)
}

/// The kind table's form rules, read from the record alone: the genesis shape, which kinds
/// carry `seen`, `cosig`, and the recovery signer, and a re-founding's names against its own
/// entries. They are invalid, not refused at decode, like every rule of the kind table, except
/// in a recovery kind: its rules are not judged, so decode refuses a malformed one.
fn form(version: &GroupVersion) -> Step {
    let is_genesis = matches!(version.change, Change::Genesis);
    let is_refound = matches!(version.change, Change::Refound { .. });
    require(
        Check::GenesisShape,
        is_genesis == version.parent.is_none() && is_genesis == (version.v == 1),
        Invalid::GenesisShape,
    )?;
    require(
        Check::OptionalFields,
        version.seen.is_some() == is_refound
            && (version.cosig.is_none() || matches!(version.change, Change::RecoverySet { .. }))
            && matches!(version.signer, Signer::Recovery) == is_refound,
        Invalid::OptionalField,
    )?;
    if let Change::Refound { names, new, .. } = &version.change
        && on(Check::RefoundNames)
    {
        refound_names_agree(names, new.as_ref(), &version.members)?;
    }
    Ok(())
}

/// Within one re-founding: each named device is listed active, the one new device (if any)
/// is listed active and came by recovery, and no other device is active. A name whose entry
/// says `replaced` is refused by name.
fn refound_names_agree(names: &[DeviceId], new: Option<&DeviceId>, members: &[Member]) -> Step {
    let entry = |id: &DeviceId| members.iter().find(|m| &m.device == id);
    for name in names {
        match entry(name) {
            Some(m) if m.status == Status::Replaced => {
                return Err(Stop::Invalid(Invalid::RefoundNamesReplaced));
            }
            Some(m) if m.status == Status::Active => {}
            _ => return Err(Stop::Invalid(Invalid::RefoundNames)),
        }
    }
    if let Some(new) = new {
        let fits = !names.contains(new)
            && entry(new).is_some_and(|m| m.status == Status::Active && m.via == Via::Recovery);
        if !fits {
            return Err(Stop::Invalid(Invalid::RefoundNames));
        }
    }
    let active = members
        .iter()
        .filter(|m| m.status == Status::Active)
        .count();
    if active != names.len() + usize::from(new.is_some()) {
        return Err(Stop::Invalid(Invalid::RefoundNames));
    }
    Ok(())
}

/// Whether a record keeps the kind table's form rules, for decode to refuse a malformed
/// recovery kind.
pub(crate) fn well_formed(version: &GroupVersion) -> bool {
    form(version).is_ok()
}

fn entry<'a>(members: &'a [Member], id: &DeviceId) -> Option<&'a Member> {
    members.iter().find(|m| &m.device == id)
}

/// The record's entry for a device the version brings in. Decode bound its id to its keys.
fn new_entry<'a>(version: &'a GroupVersion, id: &DeviceId) -> Result<&'a Member, Stop> {
    let Some(new) = entry(&version.members, id) else {
        return Err(Stop::Invalid(Invalid::Members));
    };
    Ok(new)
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
/// before it reaches the signer. The line passes through removed and replaced entries. A
/// device leaving on its own (target and signer the same) has no cascade.
fn cascade_of(members: &[Member], target: &DeviceId, signer: &DeviceId) -> Vec<DeviceId> {
    if on(Check::Leaving) && target == signer {
        return Vec::new();
    }
    // A test's mutant takes only the target's own additions.
    let steps = if on(Check::CascadeLine) {
        members.len()
    } else {
        1
    };
    let mut out: Vec<DeviceId> = members
        .iter()
        .filter(|m| m.status == Status::Active && &m.device != signer && &m.device != target)
        .filter(|m| {
            let mut adder = m.added_by.as_ref();
            // A line is at most as long as the list; a longer one is a cycle.
            for _ in 0..steps {
                match adder {
                    None => return false,
                    Some(a) if a == target => return true,
                    Some(a) if a == signer => return false,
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

/// A device that signed no item freezes at counter 0, whose hash is the empty hash (32 zero
/// bytes); a device that signed one never freezes at the empty hash.
fn empty_hash_rule(freeze: &[Freeze]) -> bool {
    freeze
        .iter()
        .all(|f| (f.ictr == 0) == (f.ihash == Hash::EMPTY))
}

fn signature(key: &SignKey, version: &GroupVersion, group: &Hash) -> Step {
    // A test's mutant signs without the group id.
    let group = if on(Check::GroupId) {
        group
    } else {
        &Hash::EMPTY
    };
    require(
        Check::Signature,
        verify_ed25519(key, &version.signature_input(group), &version.sig),
        Invalid::BadSignature,
    )
}

fn verify_ed25519(key: &SignKey, message: &[u8], sig: &Signature) -> bool {
    UnparsedPublicKey::new(&ED25519, &key.0)
        .verify(message, &sig.0)
        .is_ok()
}

/// A version that starts an epoch leaves its id empty (the id is its own hash, or for a
/// re-founding the hash of its signature input) and boxes the key to exactly the members it
/// leaves active, the recovery key, and the previous recovery key while one is held.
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
