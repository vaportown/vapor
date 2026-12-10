// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Every refusal in this crate sits behind one named check. A test can turn one check off
//! and show that some fixture case then gets a different outcome (the mutation check in
//! `tests::fixture`), so no check is left that the shared fixture does not exercise.
//! Outside this crate's own tests every check is always on.

/// One refusal rule of the decoder or the verifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Check {
    // The canonical text.
    Size,
    Depth,
    Whitespace,
    NumberForm,
    NumberRange,
    StringCharacter,
    StringLength,
    KeyOrder,
    Trailing,
    // The record's shape.
    Suite,
    KnownField,
    KnownKind,
    Sorted,
    Bounds,
    GenesisShape,
    OptionalFields,
    RefoundNames,
    // Verification.
    Extends,
    SignerMember,
    SignerEntitled,
    Signature,
    DeviceKeys,
    Members,
    CapsSubset,
    HostFree,
    NewDevice,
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
    Counters,
    RefoundNamed,
    CascadeLine,
    Leaving,
    AddedAt,
    ReplaceHost,
    ReplaceSelf,
    ReplaceFreeze,
    RefoundPending,
    AcrossNew,
    AcrossEntries,
    SeenOnChain,
    HeadForward,
    CountAcross,
    GroupId,
    Forgotten,
    AcrossFields,
    RefoundEpochId,
    FreezeAtSeen,
    FreezeHeld,
    AcrossNamed,
    FrozenFreeze,
    RecoveryForm,
    ForgottenKept,
    AcrossCapsOwn,
}

impl Check {
    #[cfg(test)]
    pub(crate) const ALL: [Check; 61] = [
        Check::Size,
        Check::Depth,
        Check::Whitespace,
        Check::NumberForm,
        Check::NumberRange,
        Check::StringCharacter,
        Check::StringLength,
        Check::KeyOrder,
        Check::Trailing,
        Check::Suite,
        Check::KnownField,
        Check::KnownKind,
        Check::Sorted,
        Check::Bounds,
        Check::GenesisShape,
        Check::OptionalFields,
        Check::RefoundNames,
        Check::Extends,
        Check::SignerMember,
        Check::SignerEntitled,
        Check::Signature,
        Check::DeviceKeys,
        Check::Members,
        Check::CapsSubset,
        Check::HostFree,
        Check::NewDevice,
        Check::Target,
        Check::CapsChange,
        Check::Cascade,
        Check::Keep,
        Check::RecoveryState,
        Check::Count,
        Check::EpochStart,
        Check::EpochBoxes,
        Check::EpochCarried,
        Check::Freeze,
        Check::Counters,
        Check::RefoundNamed,
        Check::CascadeLine,
        Check::Leaving,
        Check::AddedAt,
        Check::ReplaceHost,
        Check::ReplaceSelf,
        Check::ReplaceFreeze,
        Check::RefoundPending,
        Check::AcrossNew,
        Check::AcrossEntries,
        Check::SeenOnChain,
        Check::HeadForward,
        Check::CountAcross,
        Check::GroupId,
        Check::Forgotten,
        Check::AcrossFields,
        Check::RefoundEpochId,
        Check::FreezeAtSeen,
        Check::FreezeHeld,
        Check::AcrossNamed,
        Check::FrozenFreeze,
        Check::RecoveryForm,
        Check::ForgottenKept,
        Check::AcrossCapsOwn,
    ];
}

#[cfg(test)]
thread_local! {
    pub(crate) static OFF: std::cell::Cell<Option<Check>> = const { std::cell::Cell::new(None) };
}

/// Whether `check` applies. Always true outside this crate's tests.
#[inline]
pub(crate) fn on(check: Check) -> bool {
    #[cfg(test)]
    {
        OFF.with(|off| off.get()) != Some(check)
    }
    #[cfg(not(test))]
    {
        let _ = check;
        true
    }
}
