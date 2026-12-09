//! The device group's chain of signed versions: the record types, their canonical bytes,
//! and the checks a device makes on one version given its parent.
//!
//! A person's devices form one group. Each change to it (a device joining, leaving, being
//! replaced by a restored copy, a key rotation, a re-founding with the recovery key) is one
//! version that names its parent by hash and is signed by a device that is a member at that
//! parent. The relay orders versions and cannot forge one. This crate reads and writes a
//! version's bytes and judges one version against the chain a device verified, as pure
//! functions: no clock, no storage, no network.
//!
//! What it does not do: seal or open epoch keys (boxes are opaque bytes here, and whether a
//! box opens to the key `commit` names is left to the device that holds it), apply anything
//! that depends on the relay's served time, or judge the four recovery kinds
//! (`recovery_set`, `recovery_confirm`, `recovery_final`, `recovery_cancel`). Those kinds,
//! and the `recovery_pending` and `recovery_prev` state, are encoded so the chain can carry
//! them; their rules are not implemented, and every check returns
//! [`Judgement::NotJudged`] for them, never a verdict.

#![forbid(unsafe_code)]

mod canon;
mod check;
mod record;
mod verify;

#[cfg(test)]
mod tests;

pub use canon::{MAX_INTEGER, MAX_RECORD_BYTES};
pub use record::{
    BoxKey, BoxName, COSIG_TAG, Cap, Change, Counter, DEVICE_ID_TAG, DeviceId, Epoch, Freeze,
    GroupVersion, HEAD_TAG, Hash, Head, Hlc, HostId, JoinVia, MAX_ACTIVE, MAX_ADOPTS,
    MAX_BOX_BYTES, MAX_CHANGE_BYTES, MAX_EPOCH_BYTES, MAX_MEMBERS, MAX_STAMP_MS, Member,
    PresenceKey, RecoveryKeys, RecoveryPending, RecoveryPrev, SUITE, SealedBox, SignKey, Signature,
    Signer, Status, TrailId, Via, WaitReport, decode,
};
pub use verify::{
    ACROSS_COUNT_STEP, Chain, Fetch, Invalid, Judgement, NotJudged, ServedAt, ServedVersion,
    Verified, verify_fetch, verify_genesis, verify_next,
};

/// Why bytes are not a group version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    TooLarge,
    TooDeep,
    Syntax,
    Whitespace,
    NumberForm,
    NumberRange,
    StringCharacter,
    StringLength,
    DuplicateKey(String),
    KeyOrder(String),
    TrailingBytes,
    Suite,
    UnknownField(String),
    MissingField(&'static str),
    UnknownKind(String),
    Value(&'static str),
    NotSorted(&'static str),
    Repeated(&'static str),
    TooMany(&'static str),
    GenesisShape,
    Optional(&'static str),
    RefoundNames,
    RefoundNamesReplaced,
    NotCanonical,
    NoRoom,
}

impl DecodeError {
    /// A stable name for the reason, as the shared fixture states it.
    pub fn code(&self) -> &'static str {
        match self {
            DecodeError::TooLarge => "too-large",
            DecodeError::TooDeep => "too-deep",
            DecodeError::Syntax => "syntax",
            DecodeError::Whitespace => "whitespace",
            DecodeError::NumberForm => "number-form",
            DecodeError::NumberRange => "number-range",
            DecodeError::StringCharacter => "string-character",
            DecodeError::StringLength => "string-length",
            DecodeError::DuplicateKey(_) => "duplicate-key",
            DecodeError::KeyOrder(_) => "key-order",
            DecodeError::TrailingBytes => "trailing-bytes",
            DecodeError::Suite => "suite",
            DecodeError::UnknownField(_) => "unknown-field",
            DecodeError::MissingField(_) => "missing-field",
            DecodeError::UnknownKind(_) => "unknown-kind",
            DecodeError::Value(_) => "value",
            DecodeError::NotSorted(_) => "not-sorted",
            DecodeError::Repeated(_) => "repeated",
            DecodeError::TooMany(_) => "too-many",
            DecodeError::GenesisShape => "genesis-shape",
            DecodeError::Optional(_) => "optional-field",
            DecodeError::RefoundNames => "refound-names",
            DecodeError::RefoundNamesReplaced => "refound-names-replaced",
            DecodeError::NotCanonical => "not-canonical",
            DecodeError::NoRoom => "no-room",
        }
    }
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeError::DuplicateKey(name)
            | DecodeError::KeyOrder(name)
            | DecodeError::UnknownField(name)
            | DecodeError::UnknownKind(name) => write!(f, "{}: {name}", self.code()),
            DecodeError::MissingField(name)
            | DecodeError::Value(name)
            | DecodeError::NotSorted(name)
            | DecodeError::Repeated(name)
            | DecodeError::TooMany(name)
            | DecodeError::Optional(name) => write!(f, "{}: {name}", self.code()),
            _ => f.write_str(self.code()),
        }
    }
}

impl std::error::Error for DecodeError {}
