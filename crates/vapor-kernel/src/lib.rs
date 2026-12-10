// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The mission actor without I/O.
//!
//! A mission is a supervised actor: a state record with a revision, one ordered
//! mailbox, a journal of steps and effects, and children. One step takes one mailbox
//! entry and commits, in one transaction, the new state, the consumed entry, one step
//! row, and its effect rows. An effect that reaches outside the store is written
//! `started` before it touches anything and settles `ok`, `failed`, or `unknown`;
//! `failed` needs a fence, and only the person says an unknown did not happen.
//!
//! This crate holds the rules, the tables as values, and vocabulary 1's catalogue
//! ([`vocabulary`]), which its fixtures are generated from. The shadow store shares its child
//! occurrence keys. The effect executor, the rule
//! interpreter, definitions, and the self-change checks arrive in later slices, at
//! the seams named in [`step::Handlers`], [`step::LocalSink`], and
//! [`grants::self_change_within`]. No function here reads a clock, randomness, the
//! environment, or a file, and none panics on any input: every transaction takes
//! [`Now`] from its caller.

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::unreachable,
    clippy::todo
)]

pub mod decisions;
pub mod effects;
pub mod grants;
pub mod ids;
pub mod mailbox;
pub mod permissions;
pub mod shapes;
pub mod step;
pub mod tables;
pub mod txs;
pub mod vocabulary;

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests;

/// The time a caller passes in. `awake` counts only while the machine is awake and
/// never jumps; the kernel's own timers (the end, a lost child's hand-off, restart
/// windows) run on it from when they were set. `calendar` is wall-clock seconds; a
/// deadline a person reads (a Decision's days) and a mission's own timers use it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Now {
    pub awake: u64,
    pub calendar: u64,
}

impl Now {
    /// Both clocks at the same reading, for tests.
    #[must_use]
    pub fn at(seconds: u64) -> Self {
        Self {
            awake: seconds,
            calendar: seconds,
        }
    }
}

/// A rule of the kernel that the simulation and the mutation check can turn off, one
/// at a time, to show that some test fails without it. The daemon always runs with
/// every rule on ([`Config::default`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rule {
    /// `child.paused` and `child.resumed` are keyed by the log sequence that caused
    /// them, so a second pause in one generation is a new entry.
    RepeatableKeysBySequence,
    /// The control lane is consumed before the normal lane.
    ControlFirst,
    /// An observation writes `failed` only after cancelling the queued request.
    FenceBeforeFailed,
    /// `it_did_not` and `retry` on an outcome Decision are the person's for any
    /// command that is not repeat-safe.
    PersonSaysItDidNot,
    /// An `unknown` row refuses new effects of its command on its subjects.
    UnknownBlocksSameSubject,
    /// That refusal holds while the row is `unknown`, not only while its Decision is
    /// open.
    UnknownHoldsUntilResolved,
    /// A start's prompt is a subject as well as its child name.
    PromptIsASubject,
    /// An unknown prompt blocks a continuation of the same session, and an unknown
    /// start blocks a prompt of the same text.
    PromptBlocksContinue,
    /// A `once` key is claimed only when its effect starts (or a local one is `ok`).
    OnceClaimedOnStart,
    /// A reference that names no value fails only its effect.
    ReferenceFailsOneEffect,
    /// A child is a row per (mission, name); a continuation keeps its restart count.
    LogicalChild,
    /// A lost child is restarted only when its process is observed gone.
    LostNeedsObservation,
    /// A mission that is not kept never restarts a child.
    NoRestartUnlessKept,
    /// A step commits only if the mission's revision is the one it was prepared
    /// against, and writes only the child rows it changed.
    ConditionalCommit,
    /// A child name's generation continues after its row is gone (moved or handed).
    GenerationFloor,
    /// Beginning the end fails the mission's planned starts.
    EndFailsPlanned,
    /// A handler stage that refuses or does not answer passes the Decision on.
    StagesPass,
    /// A move names the parent it expects and is refused when the child's differs.
    MoveNamesParent,
    /// Restarts count within the child's window, which restarts after it passes.
    RestartWindow,
    /// A lost child stays `lost`, never `exited`, until observed gone.
    LostStaysLost,
    /// At the end timeout, children not observed gone are handed to root.
    HandToRootAtTimeout,
    /// No start or restart while the mission is not `active`.
    NoStartWhileEnding,
    /// Automatic restarts stay within `max_restarts`.
    RestartLimit,
    /// A child whose start is `unknown` is never restarted automatically.
    NoRestartOnUnknown,
    /// A non-kept mission ends when its last child exits.
    EphemeralEnds,
    /// A report from a generation below the row's is refused.
    ReportFence,
    /// Ending a mission withdraws its open Decisions in the same transaction.
    WithdrawOnEnd,
    /// An answer applies only while the Decision is open and at the answering stage.
    ConditionalAnswer,
    /// A non-person stage answers only with a `decide` grant for the kind.
    DecideGrant,
    /// `child.left` and `child.joined` come from the router, after every earlier event.
    LeftByRouter,
    /// A move fails the old parent's planned effects on the child.
    MoveFailsPlanned,
    /// Starting an effect re-checks that its child is still this mission's.
    StartChecksParent,
    /// A move settles the old parent's fuel reservation for the child.
    SettleReservationOnMove,
    /// A self-change's grants are compared with what the mission holds.
    HeldGrants,
    /// Applying a waiting self-change checks it again against the pin.
    RecheckOnApply,
    /// A commit compares the mission's revision, not only the child rows its
    /// built-ins computed from: a step's view also holds state, effects, and
    /// Decisions.
    RevisionChecked,
    /// A commit compares its entry's count, so an occurrence folded into the entry
    /// after the step was prepared is never marked done unseen.
    EntryCountChecked,
    /// A move raises the revision of the mission the child leaves.
    MoveRaisesSource,
    /// A move raises the revision of the mission the child joins.
    MoveRaisesTarget,
    /// The executor's session record raises the revision.
    DispatchRaises,
    /// Writing an effect `started` (or refusing it there) raises the revision.
    StartRaises,
    /// Writing an effect's result raises the revision.
    SettleRaises,
    /// A timer turned into an entry raises the revision.
    TimerRaises,
    /// A kernel-owned answer raises the revisions of both missions it concerns.
    AnswerRaises,
    /// A lost child's hand-over is due on the awake clock from the awake reading
    /// when it was set.
    LostTimerFromAwake,
    /// A restart window closes when exactly its length of awake time has passed.
    WindowClosesAtEdge,
    /// An ending mission ends only when no entry about its children waits.
    EndWaitsForChildEntries,
    /// A move is refused when the target has a live child of the same name, at any
    /// generation.
    MoveChecksLiveName,
    /// A session's own report (started or exited) of its generation is its start's
    /// result: the step that consumes it writes the start `ok`, so a start is in
    /// flight only while planned, or started and not yet reported.
    ReportSettlesStart,
    /// A move carries the child's waiting entries to the target in log order, and
    /// the child's stay there begins at its first event the router has not passed.
    MoveCarriesEntries,
    /// A move also carries the kernel timers about the child, armed or fired and
    /// waiting, so the mission that now holds a lost child hands it over on time.
    MoveCarriesTimers,
    /// A choice marked `person` is answered only at the person stage (or as the
    /// asker's safe deadline default), never by a rule, program, or manager, whatever
    /// `decide` grant it holds.
    PersonOnlyChoices,
    /// A command is admitted, and a handler's effect planned, only when the
    /// catalogue's who-may-issue column allows its issuer.
    IssuerColumn,
    /// A control entry (pause, resume, end, reopen, move, grants) is admitted only
    /// from the person or the kernel; anyone else is refused `person_only`.
    ControlPersonOnly,
    /// A client's command inside its column is refused `not_built` until client
    /// grants exist.
    ClientsWaitForGrants,
    /// Child, timer, effect, Decision, and kernel entries arrive only on the
    /// kernel's own paths, and a message only from the kernel or a global rule.
    KernelPathsOnly,
    /// The router's issuer delivers what happened: a command or a control entry
    /// from it is refused.
    RouterDeliversOnly,
    /// A request is keyed by its issuer as well as its id, so one issuer's id never
    /// makes another's request a duplicate.
    KeysByIssuer,
    /// A global rule's `command` is admitted only into the root mission.
    RootRulesCommandOnlyRoot,
    /// A command naming a major the kernel does not serve is refused `version`.
    VersionChecked,
    /// A catalogue entry whose behaviour is not built yet is refused `not_built`.
    NotBuiltRefused,
    /// A permission list must narrow from left to right.
    PermissionListsNarrow,
    /// An unknown effect with a `once` key, or of a mission that has ended, offers no
    /// `retry`.
    RetryWithheld,
}

impl Rule {
    /// Every rule, for the mutation check.
    pub const ALL: [Rule; 63] = [
        Rule::RepeatableKeysBySequence,
        Rule::ControlFirst,
        Rule::FenceBeforeFailed,
        Rule::PersonSaysItDidNot,
        Rule::UnknownBlocksSameSubject,
        Rule::UnknownHoldsUntilResolved,
        Rule::PromptIsASubject,
        Rule::PromptBlocksContinue,
        Rule::OnceClaimedOnStart,
        Rule::ReferenceFailsOneEffect,
        Rule::LogicalChild,
        Rule::LostNeedsObservation,
        Rule::NoRestartUnlessKept,
        Rule::ConditionalCommit,
        Rule::GenerationFloor,
        Rule::EndFailsPlanned,
        Rule::StagesPass,
        Rule::MoveNamesParent,
        Rule::RestartWindow,
        Rule::LostStaysLost,
        Rule::HandToRootAtTimeout,
        Rule::NoStartWhileEnding,
        Rule::RestartLimit,
        Rule::NoRestartOnUnknown,
        Rule::EphemeralEnds,
        Rule::ReportFence,
        Rule::WithdrawOnEnd,
        Rule::ConditionalAnswer,
        Rule::DecideGrant,
        Rule::LeftByRouter,
        Rule::MoveFailsPlanned,
        Rule::StartChecksParent,
        Rule::SettleReservationOnMove,
        Rule::HeldGrants,
        Rule::RecheckOnApply,
        Rule::RevisionChecked,
        Rule::EntryCountChecked,
        Rule::MoveRaisesSource,
        Rule::MoveRaisesTarget,
        Rule::DispatchRaises,
        Rule::StartRaises,
        Rule::SettleRaises,
        Rule::TimerRaises,
        Rule::AnswerRaises,
        Rule::LostTimerFromAwake,
        Rule::WindowClosesAtEdge,
        Rule::EndWaitsForChildEntries,
        Rule::MoveChecksLiveName,
        Rule::ReportSettlesStart,
        Rule::MoveCarriesEntries,
        Rule::MoveCarriesTimers,
        Rule::PersonOnlyChoices,
        Rule::IssuerColumn,
        Rule::ControlPersonOnly,
        Rule::ClientsWaitForGrants,
        Rule::KernelPathsOnly,
        Rule::RouterDeliversOnly,
        Rule::KeysByIssuer,
        Rule::RootRulesCommandOnlyRoot,
        Rule::VersionChecked,
        Rule::NotBuiltRefused,
        Rule::PermissionListsNarrow,
        Rule::RetryWithheld,
    ];
}

/// Which rules are on. The default has every rule on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Config {
    off: Option<Rule>,
}

impl Config {
    /// Every rule on except `rule`: a liar configuration for tests and the simulation.
    #[must_use]
    pub fn without(rule: Rule) -> Self {
        Self { off: Some(rule) }
    }

    #[must_use]
    pub fn on(&self, rule: Rule) -> bool {
        self.off != Some(rule)
    }

    /// The rule this configuration turns off, if any.
    #[must_use]
    pub fn off(&self) -> Option<Rule> {
        self.off
    }
}
