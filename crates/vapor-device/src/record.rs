// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The group version record: its types, its canonical bytes, what is signed, its hash, and
//! the head fingerprint.

use crate::DecodeError;
use crate::canon::{MAX_INTEGER, Value, parse};
use crate::check::{Check, on};
use ring::digest::{SHA256, digest};

/// The suite every version names, and the tag its signature input starts with.
pub const SUITE: &str = "vapor-group-v1";
/// The tag the co-signature input of an immediate recovery key replacement starts with.
pub const COSIG_TAG: &str = "vapor-group-cosig-v1";

/// The tag a device id's hash input starts with.
pub const DEVICE_ID_TAG: &str = "vapor-device-id-v1";
/// The tag a wait report's signature input starts with: the signature a device puts on its
/// verified head (`gh`) everywhere.
pub const HEAD_TAG: &str = "vapor-head-v1";

/// The most entries a version lists, removed and replaced ones included. Entries are kept
/// for the life of the group and never compacted, so this bounds the devices a group ever has.
pub const MAX_MEMBERS: usize = 256;
/// The most entries a version lists as active.
pub const MAX_ACTIVE: usize = 64;
/// The most trail ids one `add` adopts.
pub const MAX_ADOPTS: usize = 256;
/// The most bytes one sealed epoch box holds (accommodates hybrid X-Wing ciphertext
/// `1120 B` plus wrapped 32-byte epoch key, AEAD tag, and framing with headroom).
pub const MAX_BOX_BYTES: usize = 2048;
/// Byte length of a classical X25519 box public key.
pub const X25519_BOX_KEY_BYTES: usize = 32;
/// Byte length of a hybrid X-Wing (`ML-KEM-768 || X25519`) box encapsulation key.
pub const XWING_BOX_KEY_BYTES: usize = 1216;
/// The largest millisecond an HLC stamp can carry, and so the largest repair stamp.
pub const MAX_STAMP_MS: u64 = 9_999_999_999_999;

const CROCKFORD: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

macro_rules! bytes_type {
    ($(#[$doc:meta])* $name:ident, $len:expr) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub [u8; $len]);

        impl $name {
            fn read(value: Value, field: &'static str) -> Result<Self, DecodeError> {
                let bytes = hex_value(value, field)?;
                Ok(Self(bytes.try_into().map_err(|_| DecodeError::Value(field))?))
            }

            fn value(&self) -> Value {
                Value::Str(hex(&self.0))
            }
        }
    };
}

bytes_type!(
    /// A SHA-256 digest, written as 64 lowercase hex digits.
    Hash,
    32
);
bytes_type!(
    /// An Ed25519 public key.
    SignKey,
    32
);
/// A device or recovery encapsulation key: either a 32-byte classical X25519 public key
/// or a 1,216-byte hybrid X-Wing (`ML-KEM-768 || X25519`) encapsulation key.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BoxKey(Vec<u8>);

impl BoxKey {
    /// Creates a classical 32-byte X25519 box key.
    pub fn x25519(bytes: [u8; X25519_BOX_KEY_BYTES]) -> Self {
        Self(bytes.to_vec())
    }

    /// Creates a hybrid 1,216-byte X-Wing (`ML-KEM-768 || X25519`) box encapsulation key.
    pub fn xwing(bytes: [u8; XWING_BOX_KEY_BYTES]) -> Self {
        Self(bytes.to_vec())
    }

    /// Validates and wraps a raw box key byte slice (must be 32 or 1,216 bytes).
    pub fn from_bytes(bytes: Vec<u8>) -> Option<Self> {
        matches!(bytes.len(), X25519_BOX_KEY_BYTES | XWING_BOX_KEY_BYTES).then_some(Self(bytes))
    }

    /// Raw public key bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Returns `true` when this key is a hybrid post-quantum X-Wing encapsulation key.
    pub fn is_post_quantum(&self) -> bool {
        self.0.len() == XWING_BOX_KEY_BYTES
    }

    fn read(value: Value, field: &'static str) -> Result<Self, DecodeError> {
        let bytes = hex_value(value, field)?;
        Self::from_bytes(bytes).ok_or(DecodeError::Value(field))
    }

    fn value(&self) -> Value {
        Value::Str(hex(&self.0))
    }
}
bytes_type!(
    /// A P-256 public key in SEC1 compressed form, which design 16 creates and uses.
    PresenceKey,
    33
);
bytes_type!(
    /// An Ed25519 signature.
    Signature,
    64
);

impl Hash {
    /// SHA-256 of `bytes`.
    pub fn of(bytes: &[u8]) -> Hash {
        let mut out = [0; 32];
        out.copy_from_slice(digest(&SHA256, bytes).as_ref());
        Hash(out)
    }

    /// The hash an empty item chain ends at: 32 zero bytes.
    pub const EMPTY: Hash = Hash([0; 32]);
}

/// A device id: `dev_` and 26 lowercase Crockford base32 digits holding the first 16 bytes
/// of SHA-256 over `"vapor-device-id-v1"`, the device's signing key, and then its box key.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId(String);

impl DeviceId {
    /// The id the keys derive.
    pub fn from_keys(sign: &SignKey, boxk: &BoxKey) -> DeviceId {
        let mut input = DEVICE_ID_TAG.as_bytes().to_vec();
        input.extend_from_slice(&sign.0);
        input.extend_from_slice(boxk.as_bytes());
        let digest = Hash::of(&input);
        DeviceId(format!("dev_{}", base32(&digest.0[..16], 26)))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Reads a device id written in canonical form: the last digit carries two zero bits.
    pub fn parse(text: &str) -> Option<DeviceId> {
        let digits = text.strip_prefix("dev_")?.as_bytes();
        let canonical = digits.len() == 26
            && digits.iter().all(|d| CROCKFORD.contains(d))
            && CROCKFORD.iter().position(|c| c == &digits[25])? % 4 == 0;
        canonical.then(|| DeviceId(text.to_owned()))
    }

    fn read(value: Value, field: &'static str) -> Result<DeviceId, DecodeError> {
        DeviceId::parse(&string(value, field)?).ok_or(DecodeError::Value(field))
    }

    fn value(&self) -> Value {
        Value::str(self.0.clone())
    }
}

/// A host id: `host_` and 32 lowercase hex digits.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HostId(String);

impl HostId {
    pub fn parse(text: &str) -> Option<HostId> {
        let digits = text.strip_prefix("host_")?;
        (digits.len() == 32 && is_lower_hex(digits)).then(|| HostId(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The signer's HLC stamp, `<ms:13><counter:4>-<device:16 hex>`. Carried as data; nothing in
/// this crate orders by it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Hlc(String);

impl Hlc {
    pub fn parse(text: &str) -> Option<Hlc> {
        let (clock, device) = text.split_once('-')?;
        let ok = clock.len() == 17
            && clock.bytes().all(|b| b.is_ascii_digit())
            && device.len() == 16
            && is_lower_hex(device);
        ok.then(|| Hlc(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A trail id a copied host adopts: 1 to 128 characters of the canonical string set.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TrailId(String);

impl TrailId {
    pub fn parse(text: &str) -> Option<TrailId> {
        let ok = (1..=128).contains(&text.len())
            && text
                .bytes()
                .all(|b| (0x21..=0x7e).contains(&b) && b != b'"' && b != b'\\');
        ok.then(|| TrailId(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What a device can do. The wire names sort in the order of the variants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Cap {
    AppKeys,
    Approves,
    Browser,
    FullReplica,
    PartialReplica,
    Push,
    RelayAgent,
    RunsSessions,
}

impl Cap {
    pub const ALL: [Cap; 8] = [
        Cap::AppKeys,
        Cap::Approves,
        Cap::Browser,
        Cap::FullReplica,
        Cap::PartialReplica,
        Cap::Push,
        Cap::RelayAgent,
        Cap::RunsSessions,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Cap::AppKeys => "app_keys",
            Cap::Approves => "approves",
            Cap::Browser => "browser",
            Cap::FullReplica => "full_replica",
            Cap::PartialReplica => "partial_replica",
            Cap::Push => "push",
            Cap::RelayAgent => "relay_agent",
            Cap::RunsSessions => "runs_sessions",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Status {
    Active,
    Removed,
    Replaced,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Status::Active => "active",
            Status::Removed => "removed",
            Status::Replaced => "replaced",
        }
    }
}

/// How a member came in. `Genesis` is the first device; `Recovery` the one new device a
/// re-founding may bring.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Via {
    Qr,
    Genesis,
    Recovery,
    Code,
}

impl Via {
    fn name(self) -> &'static str {
        match self {
            Via::Genesis => "genesis",
            Via::Code => "code",
            Via::Qr => "qr",
            Via::Recovery => "recovery",
        }
    }
}

/// How a join ran, for `add` and `replace`: only the two ceremonies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum JoinVia {
    Code,
    Qr,
}

impl JoinVia {
    pub fn via(self) -> Via {
        match self {
            JoinVia::Code => Via::Code,
            JoinVia::Qr => Via::Qr,
        }
    }
}

/// One device's entry in the group state.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Member {
    pub device: DeviceId,
    pub host: HostId,
    pub sign: SignKey,
    pub boxk: BoxKey,
    pub presence: Option<PresenceKey>,
    /// Ascending, no duplicates.
    pub caps: Vec<Cap>,
    pub status: Status,
    pub via: Via,
    /// `None` only for a device that no member added: the first device, or one a
    /// re-founding brought.
    pub added_by: Option<DeviceId>,
    pub added_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RecoveryKeys {
    pub sign: SignKey,
    pub boxk: BoxKey,
}

/// Encoding only: the rules of a pending recovery key change are not implemented.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RecoveryPending {
    /// The proposing version's hash; `None` in the proposing version itself, which cannot
    /// hold its own hash.
    pub proposal: Option<Hash>,
    pub v: u64,
    pub by: DeviceId,
    pub recovery: RecoveryKeys,
}

/// Encoding only: the rules of a held recovery key change are not implemented.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RecoveryPrev {
    pub sign: SignKey,
    pub boxk: BoxKey,
    pub confirm: Hash,
    /// Ascending, no duplicates.
    pub members: Vec<DeviceId>,
}

/// Whose box an epoch box is.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BoxName {
    Device(DeviceId),
    Recovery,
    RecoveryPrev,
}

impl BoxName {
    fn wire(&self) -> &str {
        match self {
            BoxName::Device(id) => id.as_str(),
            BoxName::Recovery => "recovery",
            BoxName::RecoveryPrev => "recovery_prev",
        }
    }
}

/// An epoch key sealed to one box key. Opaque here: sealing is not part of this crate.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SealedBox(pub Vec<u8>);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Epoch {
    /// The epoch's id. `None` in the version that starts the epoch, whose own hash is the id
    /// (a record cannot hold its own hash); otherwise the hash of the version that started it.
    pub eid: Option<Hash>,
    pub commit: Hash,
    /// Ascending by wire name, as the object's keys are.
    pub boxes: Vec<(BoxName, SealedBox)>,
}

/// The head of a device's item chain that a removal commits to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Freeze {
    pub device: DeviceId,
    /// 0 when the device signed no item; `ihash` is then `Hash::EMPTY`.
    pub ictr: u64,
    pub ihash: Hash,
}

/// A device's item counter at a clock repair.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Counter {
    pub device: DeviceId,
    pub ictr: u64,
}

/// Encoding only: one device's signed report that its own wait for a confirmation ended.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WaitReport {
    pub device: DeviceId,
    pub v: u64,
    pub hash: Hash,
    /// The confirmation whose wait the device finished by its own count, or `None`.
    pub rw: Option<Hash>,
    pub sig: Signature,
}

impl WaitReport {
    /// Encoding only. The bytes the device signs: `"vapor-head-v1"` and then the device id,
    /// `v` as 8 bytes big-endian, the hash, and `rw` (no bytes when there is none), each
    /// preceded by its length as 4 bytes big-endian.
    pub fn signature_input(&self) -> Vec<u8> {
        let mut out = HEAD_TAG.as_bytes().to_vec();
        let rw: &[u8] = self.rw.as_ref().map_or(&[], |h| &h.0);
        for field in [
            self.device.as_str().as_bytes(),
            &self.v.to_be_bytes(),
            &self.hash.0,
            rw,
        ] {
            len_prefixed(&mut out, field);
        }
        out
    }
}

/// `field` preceded by its length as 4 bytes big-endian, so no two splits of the fields give
/// the same bytes.
fn len_prefixed(out: &mut Vec<u8>, field: &[u8]) {
    // Every field here is at most 32 bytes.
    let len = u32::try_from(field.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(field);
}

/// A chain position: a version number and that version's hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Head {
    pub v: u64,
    pub hash: Hash,
}

impl Head {
    /// What the Devices screen shows: `v8 · K7QF-M2XA-P3TR`, the version and the first 60
    /// bits of the hash in Crockford base32.
    pub fn fingerprint(&self) -> String {
        let digits = base32(&self.hash.0[..8], 12).to_ascii_uppercase();
        format!(
            "v{} \u{b7} {}-{}-{}",
            self.v,
            &digits[0..4],
            &digits[4..8],
            &digits[8..12]
        )
    }
}

/// What a version changes. The four recovery kinds are carried so the chain can hold them;
/// their rules are not implemented, and the verifier refuses to judge them.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Change {
    Genesis,
    Add {
        device: DeviceId,
        via: JoinVia,
        transcript: Hash,
        /// The trail ids a copied host holds that the relay never received from the original,
        /// ascending. Recorded only here, never in the member entry or carried forward.
        adopts: Vec<TrailId>,
    },
    Remove {
        device: DeviceId,
        cascade: Vec<DeviceId>,
        keep: Vec<DeviceId>,
        freeze: Vec<Freeze>,
    },
    Rotate,
    Caps {
        device: DeviceId,
        grant: Vec<Cap>,
        revoke: Vec<Cap>,
    },
    Replace {
        device: DeviceId,
        old: DeviceId,
        via: JoinVia,
        transcript: Hash,
        /// One entry: the replaced id's, made as for a removal.
        freeze: Vec<Freeze>,
    },
    ClockRepair {
        r: u64,
        counters: Vec<Counter>,
    },
    Refound {
        names: Vec<DeviceId>,
        new: Option<DeviceId>,
        recovery: Option<RecoveryKeys>,
        freeze: Vec<Freeze>,
    },
    LegacyOff,
    /// Encoding only. Immediate when the version carries `cosig`, pending otherwise.
    RecoverySet {
        recovery: RecoveryKeys,
    },
    /// Encoding only.
    RecoveryConfirm {
        proposal: Hash,
        proposed_at: u64,
        ends_at: u64,
    },
    /// Encoding only.
    RecoveryFinal {
        confirm: Hash,
        reports: Vec<WaitReport>,
    },
    /// Encoding only.
    RecoveryCancel {
        proposal: Hash,
    },
}

impl Change {
    pub fn kind(&self) -> &'static str {
        match self {
            Change::Genesis => "genesis",
            Change::Add { .. } => "add",
            Change::Remove { .. } => "remove",
            Change::Rotate => "rotate",
            Change::Caps { .. } => "caps",
            Change::Replace { .. } => "replace",
            Change::ClockRepair { .. } => "clock_repair",
            Change::Refound { .. } => "refound",
            Change::LegacyOff => "legacy_off",
            Change::RecoverySet { .. } => "recovery_set",
            Change::RecoveryConfirm { .. } => "recovery_confirm",
            Change::RecoveryFinal { .. } => "recovery_final",
            Change::RecoveryCancel { .. } => "recovery_cancel",
        }
    }

    /// The kinds whose rules wait for the recovery design; encoding only.
    pub fn is_recovery_kind(&self) -> bool {
        matches!(
            self,
            Change::RecoverySet { .. }
                | Change::RecoveryConfirm { .. }
                | Change::RecoveryFinal { .. }
                | Change::RecoveryCancel { .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Signer {
    Device(DeviceId),
    /// A re-founding, signed with a recovery key.
    Recovery,
}

/// One group version.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GroupVersion {
    pub v: u64,
    /// `None` only for genesis. A re-founding's is filled in by the relay and is not signed.
    pub parent: Option<Hash>,
    /// The count of re-foundings on the chain up to and including this version.
    pub refound: u64,
    pub hlc: Hlc,
    /// The whole state after the change, ascending by device id.
    pub members: Vec<Member>,
    pub recovery: RecoveryKeys,
    pub recovery_pending: Option<RecoveryPending>,
    pub recovery_prev: Option<RecoveryPrev>,
    pub epoch: Epoch,
    pub change: Change,
    /// A re-founding's own view of the head it was made from; signed in place of `parent`
    /// and `v`. `null` in every other kind.
    pub seen: Option<Head>,
    pub signer: Signer,
    /// Encoding only: the recovery key's co-signature on an immediate `recovery_set`.
    /// `null` in every other version.
    pub cosig: Option<Signature>,
    pub sig: Signature,
}

impl GroupVersion {
    /// The canonical bytes, `sig` included: what the relay stores and the next version's
    /// `parent` hashes.
    pub fn encode(&self) -> Vec<u8> {
        self.value(&[]).to_bytes()
    }

    /// SHA-256 of the canonical bytes: the hash the next version names as `parent`.
    pub fn hash(&self) -> Hash {
        Hash::of(&self.encode())
    }

    pub fn head(&self) -> Head {
        Head {
            v: self.v,
            hash: self.hash(),
        }
    }

    /// The bytes the signer signs: `"vapor-group-v1"`, the group id (the genesis version's
    /// hash, or 32 zero bytes in the genesis version itself), and then the canonical record
    /// without `sig`. A re-founding is appended at whatever head the relay holds, so its
    /// `parent` and `v` are left out too; it signs `seen` instead.
    pub fn signature_input(&self, group: &Hash) -> Vec<u8> {
        let mut out = SUITE.as_bytes().to_vec();
        out.extend_from_slice(&group.0);
        let omit: &[&str] = if matches!(self.change, Change::Refound { .. }) {
            &["parent", "sig", "v"]
        } else {
            &["sig"]
        };
        self.value(omit).write(&mut out);
        out
    }

    /// Encoding only. The bytes the recovery key co-signs on an immediate `recovery_set`:
    /// `"vapor-group-cosig-v1"`, the group id, and the canonical record without `sig` and
    /// `cosig`. The member's `sig` then covers `cosig`.
    pub fn cosignature_input(&self, group: &Hash) -> Vec<u8> {
        let mut out = COSIG_TAG.as_bytes().to_vec();
        out.extend_from_slice(&group.0);
        self.value(&["cosig", "sig"]).write(&mut out);
        out
    }

    /// The id of the epoch this version starts: its own hash, except for a re-founding,
    /// whose hash depends on where the relay put it; its id is the SHA-256 of its signature
    /// input, the same wherever it sits.
    pub fn started_epoch_id(&self, group: &Hash) -> Hash {
        if matches!(self.change, Change::Refound { .. }) {
            Hash::of(&self.signature_input(group))
        } else {
            self.hash()
        }
    }

    pub(crate) fn value(&self, omit: &[&str]) -> Value {
        let mut pairs = vec![
            ("change", change_value(&self.change)),
            ("epoch", epoch_value(&self.epoch)),
            ("hlc", Value::str(self.hlc.0.clone())),
            (
                "members",
                Value::Arr(self.members.iter().map(member_value).collect()),
            ),
            (
                "parent",
                self.parent.map_or(Value::Null, |hash| hash.value()),
            ),
            ("recovery", keys_value(&self.recovery)),
            (
                "recovery_pending",
                self.recovery_pending.as_ref().map_or(Value::Null, |p| {
                    Value::obj(vec![
                        ("by", p.by.value()),
                        ("proposal", p.proposal.map_or(Value::Null, |h| h.value())),
                        ("recovery", keys_value(&p.recovery)),
                        ("v", Value::Int(p.v)),
                    ])
                }),
            ),
            (
                "recovery_prev",
                self.recovery_prev.as_ref().map_or(Value::Null, |p| {
                    Value::obj(vec![
                        ("box", p.boxk.value()),
                        ("confirm", p.confirm.value()),
                        ("members", ids_value(&p.members)),
                        ("sign", p.sign.value()),
                    ])
                }),
            ),
            ("refound", Value::Int(self.refound)),
            (
                "signer",
                match &self.signer {
                    Signer::Device(id) => id.value(),
                    Signer::Recovery => Value::str("recovery"),
                },
            ),
            ("sig", self.sig.value()),
            ("suite", Value::str(SUITE)),
            ("v", Value::Int(self.v)),
            ("seen", self.seen.as_ref().map_or(Value::Null, head_value)),
            (
                "cosig",
                self.cosig.as_ref().map_or(Value::Null, Signature::value),
            ),
        ];
        pairs.retain(|(key, _)| !omit.contains(key));
        Value::obj(pairs)
    }
}

/// Reads one version from its canonical bytes. Anything that is not exactly the canonical
/// form of a well-formed version is refused: a byte of whitespace, a key out of order or
/// repeated, an unknown field or kind, a value out of range, a set out of order, trailing
/// bytes, or a record over the size limit.
///
/// Decoding is not validity: the kind table's rules (the genesis shape, which kinds carry
/// `seen`, `cosig`, and the recovery signer, a re-founding's names) and every chain rule are
/// judged by the `verify_*` functions, so a record that decodes may still be invalid.
pub fn decode(bytes: &[u8]) -> Result<GroupVersion, DecodeError> {
    let version = decode_unguarded(bytes)?;
    // Every rule above already forces the canonical form; this guard keeps that true if a
    // rule is ever lost.
    if version.encode() != bytes {
        return Err(DecodeError::NotCanonical);
    }
    Ok(version)
}

/// `decode` without its final comparison, so a property test can show the comparison is
/// never what refuses.
pub(crate) fn decode_unguarded(bytes: &[u8]) -> Result<GroupVersion, DecodeError> {
    let mut top = Fields::of(parse(bytes)?, "record")?;
    let suite = string(top.take("suite")?, "suite")?;
    if on(Check::Suite) && suite != SUITE {
        return Err(DecodeError::Suite);
    }
    let change = read_change(top.take("change")?)?;
    let v = int(top.take("v")?, "v")?;
    let parent = nullable(top.take("parent")?, |v| Hash::read(v, "parent"))?;
    let refound = int(top.take("refound")?, "refound")?;
    let hlc = Hlc::parse(&string(top.take("hlc")?, "hlc")?).ok_or(DecodeError::Value("hlc"))?;
    let members = list(top.take("members")?, "members", MAX_MEMBERS, read_member)?;
    sorted(members.iter().map(|m| &m.device), "members")?;
    let active = members
        .iter()
        .filter(|m| m.status == Status::Active)
        .count();
    bounded(active, MAX_ACTIVE, "members.active")?;
    let recovery = read_keys(top.take("recovery")?, "recovery")?;
    let recovery_pending = nullable(top.take("recovery_pending")?, |value| {
        let mut f = Fields::of(value, "recovery_pending")?;
        let pending = RecoveryPending {
            by: DeviceId::read(f.take("by")?, "recovery_pending")?,
            proposal: nullable(f.take("proposal")?, |v| Hash::read(v, "recovery_pending"))?,
            recovery: read_keys(f.take("recovery")?, "recovery_pending")?,
            v: int(f.take("v")?, "recovery_pending")?,
        };
        f.finish()?;
        Ok(pending)
    })?;
    let recovery_prev = nullable(top.take("recovery_prev")?, |value| {
        let mut f = Fields::of(value, "recovery_prev")?;
        let prev = RecoveryPrev {
            boxk: BoxKey::read(f.take("box")?, "recovery_prev")?,
            confirm: Hash::read(f.take("confirm")?, "recovery_prev")?,
            members: ids(f.take("members")?, "recovery_prev")?,
            sign: SignKey::read(f.take("sign")?, "recovery_prev")?,
        };
        f.finish()?;
        Ok(prev)
    })?;
    let epoch = read_epoch(top.take("epoch")?)?;
    let signer = match string(top.take("signer")?, "signer")?.as_str() {
        "recovery" => Signer::Recovery,
        text => Signer::Device(DeviceId::parse(text).ok_or(DecodeError::Value("signer"))?),
    };
    let sig = Signature::read(top.take("sig")?, "sig")?;
    let seen = nullable(top.take("seen")?, read_head)?;
    let cosig = nullable(top.take("cosig")?, |value| Signature::read(value, "cosig"))?;
    top.finish()?;

    let version = GroupVersion {
        v,
        parent,
        refound,
        hlc,
        members,
        recovery,
        recovery_pending,
        recovery_prev,
        epoch,
        change,
        seen,
        signer,
        cosig,
        sig,
    };
    // A recovery kind's rules are not judged, but its form is: a malformed one is refused
    // here rather than left as not judged.
    if on(Check::RecoveryForm)
        && version.change.is_recovery_kind()
        && !crate::verify::well_formed(&version)
    {
        return Err(DecodeError::RecoveryForm);
    }
    if on(Check::Size) && !leaves_room(&version, bytes.len()) {
        return Err(DecodeError::NoRoom);
    }
    Ok(version)
}

/// The most bytes the epoch of any version holds: 2,048-byte hybrid sealed boxes for
/// 64 active devices and two recovery keys.
pub const MAX_EPOCH_BYTES: usize = 276_000;
/// The most bytes the change of any version holds: an `add` adopting 256 trail ids.
pub const MAX_CHANGE_BYTES: usize = 34_000;

/// Whether the largest version that could follow this one fits the record cap: this
/// version's size, less its change and epoch, plus the largest change and epoch. A redundant
/// guard: the entry and list bounds already keep every record within them under half the
/// cap (the largest is about 245 KB, and so is the largest next version), so no record that
/// passes those bounds reaches it. It stays so a later change to a bound cannot let a state
/// block a removal, a rotation, or a re-founding unnoticed.
pub(crate) fn leaves_room(version: &GroupVersion, size: usize) -> bool {
    let change = change_value(&version.change).to_bytes().len();
    let epoch = epoch_value(&version.epoch).to_bytes().len();
    size.saturating_sub(change + epoch) + MAX_EPOCH_BYTES + MAX_CHANGE_BYTES
        <= crate::canon::MAX_RECORD_BYTES
}

fn read_change(value: Value) -> Result<Change, DecodeError> {
    let mut f = Fields::of(value, "change")?;
    let kind = string(f.take("kind")?, "kind")?;
    let change = match kind.as_str() {
        "genesis" => Change::Genesis,
        "add" => Change::Add {
            adopts: {
                let adopts = list(f.take("adopts")?, "change.adopts", MAX_ADOPTS, |v| {
                    TrailId::parse(&string(v, "change.adopts")?)
                        .ok_or(DecodeError::Value("change.adopts"))
                })?;
                sorted(adopts.iter(), "change.adopts")?;
                adopts
            },
            device: DeviceId::read(f.take("device")?, "change.device")?,
            via: join_via(f.take("via")?)?,
            transcript: Hash::read(f.take("transcript")?, "change.transcript")?,
        },
        "remove" => Change::Remove {
            device: DeviceId::read(f.take("device")?, "change.device")?,
            cascade: ids(f.take("cascade")?, "change.cascade")?,
            keep: ids(f.take("keep")?, "change.keep")?,
            freeze: freezes(f.take("freeze")?)?,
        },
        "rotate" => Change::Rotate,
        "caps" => Change::Caps {
            device: DeviceId::read(f.take("device")?, "change.device")?,
            grant: caps(f.take("grant")?, "change.grant")?,
            revoke: caps(f.take("revoke")?, "change.revoke")?,
        },
        "replace" => Change::Replace {
            device: DeviceId::read(f.take("device")?, "change.device")?,
            freeze: freezes(f.take("freeze")?)?,
            old: DeviceId::read(f.take("old")?, "change.old")?,
            via: join_via(f.take("via")?)?,
            transcript: Hash::read(f.take("transcript")?, "change.transcript")?,
        },
        "clock_repair" => {
            let counters = list(
                f.take("counters")?,
                "change.counters",
                MAX_ACTIVE,
                |value| {
                    let mut c = Fields::of(value, "change.counters")?;
                    let counter = Counter {
                        device: DeviceId::read(c.take("device")?, "change.counters")?,
                        ictr: int(c.take("ictr")?, "change.counters")?,
                    };
                    c.finish()?;
                    Ok(counter)
                },
            )?;
            sorted(counters.iter().map(|c| &c.device), "change.counters")?;
            let r = int(f.take("r")?, "change.r")?;
            if r > MAX_STAMP_MS {
                return Err(DecodeError::Value("change.r"));
            }
            Change::ClockRepair { r, counters }
        }
        "refound" => Change::Refound {
            names: ids(f.take("names")?, "change.names")?,
            new: nullable(f.take("new")?, |v| DeviceId::read(v, "change.new"))?,
            recovery: nullable(f.take("recovery")?, |v| read_keys(v, "change.recovery"))?,
            freeze: freezes(f.take("freeze")?)?,
        },
        "legacy_off" => Change::LegacyOff,
        "recovery_set" => Change::RecoverySet {
            recovery: read_keys(f.take("recovery")?, "change.recovery")?,
        },
        "recovery_confirm" => Change::RecoveryConfirm {
            ends_at: int(f.take("ends_at")?, "change.ends_at")?,
            proposal: Hash::read(f.take("proposal")?, "change.proposal")?,
            proposed_at: int(f.take("proposed_at")?, "change.proposed_at")?,
        },
        "recovery_final" => {
            let reports = list(f.take("reports")?, "change.reports", MAX_ACTIVE, |value| {
                let mut r = Fields::of(value, "change.reports")?;
                let report = WaitReport {
                    device: DeviceId::read(r.take("device")?, "change.reports")?,
                    hash: Hash::read(r.take("hash")?, "change.reports")?,
                    rw: nullable(r.take("rw")?, |v| Hash::read(v, "change.reports"))?,
                    sig: Signature::read(r.take("sig")?, "change.reports")?,
                    v: int(r.take("v")?, "change.reports")?,
                };
                r.finish()?;
                Ok(report)
            })?;
            sorted(reports.iter().map(|r| &r.device), "change.reports")?;
            Change::RecoveryFinal {
                confirm: Hash::read(f.take("confirm")?, "change.confirm")?,
                reports,
            }
        }
        "recovery_cancel" => Change::RecoveryCancel {
            proposal: Hash::read(f.take("proposal")?, "change.proposal")?,
        },
        _ if on(Check::KnownKind) => return Err(DecodeError::UnknownKind(kind)),
        // A test's mutant reads an unknown kind as a rotation.
        _ => Change::Rotate,
    };
    f.finish()?;
    Ok(change)
}

fn change_value(change: &Change) -> Value {
    let kind = ("kind", Value::str(change.kind()));
    let pairs = match change {
        Change::Genesis | Change::Rotate | Change::LegacyOff => vec![kind],
        Change::Add {
            device,
            via,
            transcript,
            adopts,
        } => vec![
            kind,
            (
                "adopts",
                Value::Arr(adopts.iter().map(|t| Value::str(t.0.clone())).collect()),
            ),
            ("device", device.value()),
            ("transcript", transcript.value()),
            ("via", Value::str(via.via().name())),
        ],
        Change::Remove {
            device,
            cascade,
            keep,
            freeze,
        } => vec![
            kind,
            ("cascade", ids_value(cascade)),
            ("device", device.value()),
            ("freeze", freezes_value(freeze)),
            ("keep", ids_value(keep)),
        ],
        Change::Caps {
            device,
            grant,
            revoke,
        } => vec![
            kind,
            ("device", device.value()),
            ("grant", caps_value(grant)),
            ("revoke", caps_value(revoke)),
        ],
        Change::Replace {
            device,
            old,
            via,
            transcript,
            freeze,
        } => vec![
            kind,
            ("device", device.value()),
            ("freeze", freezes_value(freeze)),
            ("old", old.value()),
            ("transcript", transcript.value()),
            ("via", Value::str(via.via().name())),
        ],
        Change::ClockRepair { r, counters } => vec![
            kind,
            (
                "counters",
                Value::Arr(
                    counters
                        .iter()
                        .map(|c| {
                            Value::obj(vec![
                                ("device", c.device.value()),
                                ("ictr", Value::Int(c.ictr)),
                            ])
                        })
                        .collect(),
                ),
            ),
            ("r", Value::Int(*r)),
        ],
        Change::Refound {
            names,
            new,
            recovery,
            freeze,
        } => vec![
            kind,
            ("freeze", freezes_value(freeze)),
            ("names", ids_value(names)),
            ("new", new.as_ref().map_or(Value::Null, DeviceId::value)),
            (
                "recovery",
                recovery.as_ref().map_or(Value::Null, keys_value),
            ),
        ],
        Change::RecoverySet { recovery } => vec![kind, ("recovery", keys_value(recovery))],
        Change::RecoveryConfirm {
            proposal,
            proposed_at,
            ends_at,
        } => vec![
            kind,
            ("ends_at", Value::Int(*ends_at)),
            ("proposal", proposal.value()),
            ("proposed_at", Value::Int(*proposed_at)),
        ],
        Change::RecoveryFinal { confirm, reports } => vec![
            kind,
            ("confirm", confirm.value()),
            (
                "reports",
                Value::Arr(
                    reports
                        .iter()
                        .map(|r| {
                            Value::obj(vec![
                                ("device", r.device.value()),
                                ("hash", r.hash.value()),
                                ("rw", r.rw.map_or(Value::Null, |h| h.value())),
                                ("sig", r.sig.value()),
                                ("v", Value::Int(r.v)),
                            ])
                        })
                        .collect(),
                ),
            ),
        ],
        Change::RecoveryCancel { proposal } => vec![kind, ("proposal", proposal.value())],
    };
    Value::obj(pairs)
}

fn read_member(value: Value) -> Result<Member, DecodeError> {
    let mut f = Fields::of(value, "members")?;
    let member = Member {
        added_at: int(f.take("added_at")?, "members.added_at")?,
        added_by: nullable(f.take("added_by")?, |v| {
            DeviceId::read(v, "members.added_by")
        })?,
        boxk: BoxKey::read(f.take("box")?, "members.box")?,
        caps: caps(f.take("caps")?, "members.caps")?,
        device: DeviceId::read(f.take("device")?, "members.device")?,
        host: HostId::parse(&string(f.take("host")?, "members.host")?)
            .ok_or(DecodeError::Value("members.host"))?,
        presence: nullable(f.take("presence")?, |v| {
            PresenceKey::read(v, "members.presence")
        })?,
        sign: SignKey::read(f.take("sign")?, "members.sign")?,
        status: match string(f.take("status")?, "members.status")?.as_str() {
            "active" => Status::Active,
            "removed" => Status::Removed,
            "replaced" => Status::Replaced,
            _ => return Err(DecodeError::Value("members.status")),
        },
        via: match string(f.take("via")?, "members.via")?.as_str() {
            "genesis" => Via::Genesis,
            "code" => Via::Code,
            "qr" => Via::Qr,
            "recovery" => Via::Recovery,
            _ => return Err(DecodeError::Value("members.via")),
        },
    };
    f.finish()?;
    // An entry's id is the id of its keys, so one id names one pair of keys everywhere.
    if on(Check::DeviceKeys) && DeviceId::from_keys(&member.sign, &member.boxk) != member.device {
        return Err(DecodeError::DeviceKeys);
    }
    Ok(member)
}

fn member_value(m: &Member) -> Value {
    Value::obj(vec![
        ("added_at", Value::Int(m.added_at)),
        (
            "added_by",
            m.added_by.as_ref().map_or(Value::Null, DeviceId::value),
        ),
        ("box", m.boxk.value()),
        ("caps", caps_value(&m.caps)),
        ("device", m.device.value()),
        ("host", Value::str(m.host.0.clone())),
        (
            "presence",
            m.presence.as_ref().map_or(Value::Null, PresenceKey::value),
        ),
        ("sign", m.sign.value()),
        ("status", Value::str(m.status.name())),
        ("via", Value::str(m.via.name())),
    ])
}

fn read_epoch(value: Value) -> Result<Epoch, DecodeError> {
    let mut f = Fields::of(value, "epoch")?;
    let boxes = match f.take("boxes")? {
        Value::Obj(pairs) => {
            bounded(pairs.len(), MAX_ACTIVE + 2, "epoch.boxes")?;
            let mut boxes = Vec::with_capacity(pairs.len());
            for (key, value) in pairs {
                let name = match key.as_str() {
                    "recovery" => BoxName::Recovery,
                    "recovery_prev" => BoxName::RecoveryPrev,
                    _ => BoxName::Device(
                        DeviceId::parse(&key).ok_or(DecodeError::Value("epoch.boxes"))?,
                    ),
                };
                let bytes = hex_value(value, "epoch.boxes")?;
                if bytes.is_empty() || bytes.len() > MAX_BOX_BYTES {
                    return Err(DecodeError::Value("epoch.boxes"));
                }
                boxes.push((name, SealedBox(bytes)));
            }
            boxes
        }
        _ => return Err(DecodeError::Value("epoch.boxes")),
    };
    let epoch = Epoch {
        boxes,
        commit: Hash::read(f.take("commit")?, "epoch.commit")?,
        eid: nullable(f.take("eid")?, |v| Hash::read(v, "epoch.eid"))?,
    };
    f.finish()?;
    Ok(epoch)
}

fn epoch_value(epoch: &Epoch) -> Value {
    let boxes = epoch
        .boxes
        .iter()
        .map(|(name, sealed)| (name.wire().to_owned(), Value::str(hex(&sealed.0))))
        .collect();
    Value::obj(vec![
        ("boxes", Value::Obj(boxes)),
        ("commit", epoch.commit.value()),
        ("eid", epoch.eid.map_or(Value::Null, |h| h.value())),
    ])
}

fn read_keys(value: Value, field: &'static str) -> Result<RecoveryKeys, DecodeError> {
    let mut f = Fields::of(value, field)?;
    let keys = RecoveryKeys {
        boxk: BoxKey::read(f.take("box")?, field)?,
        sign: SignKey::read(f.take("sign")?, field)?,
    };
    f.finish()?;
    Ok(keys)
}

fn keys_value(keys: &RecoveryKeys) -> Value {
    Value::obj(vec![
        ("box", keys.boxk.value()),
        ("sign", keys.sign.value()),
    ])
}

fn read_head(value: Value) -> Result<Head, DecodeError> {
    let mut f = Fields::of(value, "seen")?;
    let head = Head {
        hash: Hash::read(f.take("hash")?, "seen")?,
        v: int(f.take("v")?, "seen")?,
    };
    f.finish()?;
    Ok(head)
}

fn head_value(head: &Head) -> Value {
    Value::obj(vec![("hash", head.hash.value()), ("v", Value::Int(head.v))])
}

fn freezes(value: Value) -> Result<Vec<Freeze>, DecodeError> {
    let freeze = list(value, "change.freeze", MAX_ACTIVE, |value| {
        let mut f = Fields::of(value, "change.freeze")?;
        let entry = Freeze {
            device: DeviceId::read(f.take("device")?, "change.freeze")?,
            ictr: int(f.take("ictr")?, "change.freeze")?,
            ihash: Hash::read(f.take("ihash")?, "change.freeze")?,
        };
        f.finish()?;
        Ok(entry)
    })?;
    sorted(freeze.iter().map(|f| &f.device), "change.freeze")?;
    Ok(freeze)
}

fn freezes_value(freeze: &[Freeze]) -> Value {
    Value::Arr(
        freeze
            .iter()
            .map(|f| {
                Value::obj(vec![
                    ("device", f.device.value()),
                    ("ictr", Value::Int(f.ictr)),
                    ("ihash", f.ihash.value()),
                ])
            })
            .collect(),
    )
}

fn ids(value: Value, field: &'static str) -> Result<Vec<DeviceId>, DecodeError> {
    let ids = list(value, field, MAX_ACTIVE, |v| DeviceId::read(v, field))?;
    sorted(ids.iter(), field)?;
    Ok(ids)
}

fn ids_value(ids: &[DeviceId]) -> Value {
    Value::Arr(ids.iter().map(DeviceId::value).collect())
}

fn caps(value: Value, field: &'static str) -> Result<Vec<Cap>, DecodeError> {
    let caps = list(value, field, Cap::ALL.len(), |v| {
        let name = string(v, field)?;
        Cap::ALL
            .into_iter()
            .find(|cap| cap.name() == name)
            .ok_or(DecodeError::Value(field))
    })?;
    sorted(caps.iter(), field)?;
    Ok(caps)
}

fn caps_value(caps: &[Cap]) -> Value {
    Value::Arr(caps.iter().map(|c| Value::str(c.name())).collect())
}

fn join_via(value: Value) -> Result<JoinVia, DecodeError> {
    match string(value, "change.via")?.as_str() {
        "code" => Ok(JoinVia::Code),
        "qr" => Ok(JoinVia::Qr),
        _ => Err(DecodeError::Value("change.via")),
    }
}

/// An object's fields, taken one by one; `finish` refuses any left over.
struct Fields {
    pairs: Vec<Option<(String, Value)>>,
}

impl Fields {
    fn of(value: Value, field: &'static str) -> Result<Fields, DecodeError> {
        match value {
            Value::Obj(pairs) => Ok(Fields {
                pairs: pairs.into_iter().map(Some).collect(),
            }),
            _ => Err(DecodeError::Value(field)),
        }
    }

    fn take_optional(&mut self, name: &str) -> Option<Value> {
        self.pairs
            .iter_mut()
            .find(|p| p.as_ref().is_some_and(|(key, _)| key == name))
            .and_then(Option::take)
            .map(|(_, value)| value)
    }

    fn take(&mut self, name: &'static str) -> Result<Value, DecodeError> {
        self.take_optional(name)
            .ok_or(DecodeError::MissingField(name))
    }

    fn finish(self) -> Result<(), DecodeError> {
        match self.pairs.into_iter().flatten().next() {
            Some((key, _)) if on(Check::KnownField) => Err(DecodeError::UnknownField(key)),
            _ => Ok(()),
        }
    }
}

fn string(value: Value, field: &'static str) -> Result<String, DecodeError> {
    match value {
        Value::Str(s) => Ok(s),
        _ => Err(DecodeError::Value(field)),
    }
}

fn int(value: Value, field: &'static str) -> Result<u64, DecodeError> {
    match value {
        Value::Int(n) if n <= MAX_INTEGER => Ok(n),
        _ => Err(DecodeError::Value(field)),
    }
}

fn nullable<T>(
    value: Value,
    read: impl FnOnce(Value) -> Result<T, DecodeError>,
) -> Result<Option<T>, DecodeError> {
    match value {
        Value::Null => Ok(None),
        value => read(value).map(Some),
    }
}

/// A list of at most `max` items, counted before any is read.
fn list<T>(
    value: Value,
    field: &'static str,
    max: usize,
    read: impl FnMut(Value) -> Result<T, DecodeError>,
) -> Result<Vec<T>, DecodeError> {
    match value {
        Value::Arr(items) => {
            bounded(items.len(), max, field)?;
            items.into_iter().map(read).collect()
        }
        _ => Err(DecodeError::Value(field)),
    }
}

/// A set is written in ascending order with no repeats.
fn sorted<'a, T: Ord + 'a>(
    items: impl Iterator<Item = &'a T>,
    field: &'static str,
) -> Result<(), DecodeError> {
    if !on(Check::Sorted) {
        return Ok(());
    }
    let mut last: Option<&T> = None;
    for item in items {
        if let Some(last) = last {
            match last.cmp(item) {
                std::cmp::Ordering::Less => {}
                std::cmp::Ordering::Equal => return Err(DecodeError::Repeated(field)),
                std::cmp::Ordering::Greater => return Err(DecodeError::NotSorted(field)),
            }
        }
        last = Some(item);
    }
    Ok(())
}

fn bounded(len: usize, max: usize, field: &'static str) -> Result<(), DecodeError> {
    if on(Check::Bounds) && len > max {
        Err(DecodeError::TooMany(field))
    } else {
        Ok(())
    }
}

fn hex_value(value: Value, field: &'static str) -> Result<Vec<u8>, DecodeError> {
    let text = string(value, field)?;
    if text.len() % 2 != 0 || !is_lower_hex(&text) {
        return Err(DecodeError::Value(field));
    }
    Ok(text
        .as_bytes()
        .chunks(2)
        .map(|pair| (nibble(pair[0]) << 4) | nibble(pair[1]))
        .collect())
}

fn is_lower_hex(text: &str) -> bool {
    text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn nibble(digit: u8) -> u8 {
    match digit {
        b'0'..=b'9' => digit - b'0',
        _ => digit - b'a' + 10,
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    out
}

/// The first `digits` base32 digits of `bytes`, most significant bit first, padded with zero
/// bits at the end.
fn base32(bytes: &[u8], digits: usize) -> String {
    let mut out = String::with_capacity(digits);
    for i in 0..digits {
        let mut index = 0usize;
        for bit in i * 5..i * 5 + 5 {
            let set = bytes
                .get(bit / 8)
                .is_some_and(|byte| byte & (0x80 >> (bit % 8)) != 0);
            index = (index << 1) | usize::from(set);
        }
        out.push(char::from(CROCKFORD[index]));
    }
    out
}
