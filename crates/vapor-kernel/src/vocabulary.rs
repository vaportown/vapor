// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Vocabulary 1's catalogue as data: every command with its version, class, grant
//! family, subject, arguments, closed failure reasons, who may issue it, and whether
//! the kernel carries it out yet; the reasons, the outcome classes, the issuer kinds,
//! and the Decision kinds with their person-only choices.
//!
//! `tests/fixtures/vocabulary-1.json` is generated from [`catalogue`] and a test
//! fails when the two differ. An entry whose behaviour belongs to a later slice is
//! named here with [`Status::NotBuilt`], and the kernel refuses it with reason
//! `not_built`, so nothing half-works.

use serde::Serialize;

use crate::decisions::DecisionKind;
use crate::effects::{Class, Command, Origin, Reason};
use crate::mailbox::Issuer;
use crate::permissions::Mode;
use crate::{Config, Rule};

/// The vocabulary's major version. A command name may carry it (`state.set@1`); an
/// additive change keeps it.
pub const MAJOR: u32 = 1;

/// The built-in definition a mission without its own runs.
pub const DEFAULT_DEFINITION: &str = "core/default.1";
/// The built-in work-until-check definition: its name only; its body ships with the
/// slice that builds it.
pub const UNTIL_CHECK_DEFINITION: &str = "core/until-check.1";

/// The widest permission mode a client may start or prompt a session at.
pub const CLIENT_PERMISSION_CEILING: Mode = Mode::Reviewed;

/// The issuer kinds: who an entry or an effect comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IssuerClass {
    /// The person, by their own token, the terminal, or the signed-in apps.
    Person,
    /// An agent: a session's `command`, by its session token.
    Agent,
    /// A client program, by its own token (`client/<name>`).
    Client,
    /// The mission's program and its other handlers: its rules, its program, and
    /// the manager.
    Program,
}

/// The who-may-issue column a cell belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Column {
    Person,
    Session,
    Client,
    Rules,
    Program,
    Manager,
}

impl Column {
    pub const ALL: [Column; 6] = [
        Self::Person,
        Self::Session,
        Self::Client,
        Self::Rules,
        Self::Program,
        Self::Manager,
    ];

    /// The issuer kind the column is under.
    #[must_use]
    pub fn class(self) -> IssuerClass {
        match self {
            Self::Person => IssuerClass::Person,
            Self::Session => IssuerClass::Agent,
            Self::Client => IssuerClass::Client,
            Self::Rules | Self::Program | Self::Manager => IssuerClass::Program,
        }
    }

    /// The column an effect's authority is read from; `None` for the kernel, which
    /// no column limits.
    #[must_use]
    pub fn of(origin: &Origin) -> Option<Self> {
        match origin {
            Origin::Person => Some(Self::Person),
            Origin::Session(_) => Some(Self::Session),
            Origin::Client(_) => Some(Self::Client),
            Origin::Rule(_) | Origin::RootRule(_) => Some(Self::Rules),
            Origin::Program => Some(Self::Program),
            Origin::Manager => Some(Self::Manager),
            Origin::Kernel => None,
        }
    }
}

/// One cell of the who-may-issue column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Allow {
    Yes,
    /// Under a grant of the command's family.
    WithGrant,
    /// Under a `decide` grant for the Decision's kind.
    WithDecide,
    /// Only as the note says; for a client, under client grants.
    Limited(&'static str),
    /// Only as an effect the kernel makes from the manager's answer.
    ViaManagerAnswer,
    /// Only as the Decision stage the issuer is.
    ViaStage,
    /// Only a global rule of root's.
    RootOnly,
    No,
}

impl Allow {
    #[must_use]
    pub fn allows(self) -> bool {
        self != Self::No
    }
}

/// Whether the kernel carries an entry out yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Built,
    /// Named for the vocabulary to be complete; refused `not_built` until the named
    /// part arrives.
    NotBuilt(&'static str),
}

/// What kind of catalogue entry a command is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A mission's effect, written by a rule, a program, the manager, a session, a
    /// client, or the person.
    Effect,
    /// Only a global rule of root's writes it.
    Global,
    /// Only the kernel's built-ins and the manager's stage write it.
    KernelOnly,
    /// A person-only command in the control lane.
    Control,
    /// A request on the client or session-mode surface.
    Request,
}

/// Who may issue a command, one cell per [`Column`], in that order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct WhoMayIssue {
    pub person: Allow,
    pub session: Allow,
    pub client: Allow,
    pub rules: Allow,
    pub program: Allow,
    pub manager: Allow,
}

impl WhoMayIssue {
    #[must_use]
    pub fn cell(&self, column: Column) -> Allow {
        match column {
            Column::Person => self.person,
            Column::Session => self.session,
            Column::Client => self.client,
            Column::Rules => self.rules,
            Column::Program => self.program,
            Column::Manager => self.manager,
        }
    }
}

/// One catalogue entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    /// `family.verb`, without the version.
    pub name: &'static str,
    pub major: u32,
    pub kind: Kind,
    /// The effect command it is, if it is one.
    #[serde(skip)]
    pub command: Option<Command>,
    pub class: Option<Class>,
    /// The grant family it is checked against; `own_mission` for what a mission may
    /// always do to itself.
    pub grant: &'static str,
    pub repeat_safe: bool,
    /// What the unknown refusal compares, for an outside effect.
    pub subject: Option<&'static str>,
    pub args: &'static [&'static str],
    /// Its own closed failure reasons, beyond [`COMMON_REASONS`].
    pub reasons: &'static [&'static str],
    pub issue: WhoMayIssue,
    pub status: Status,
}

impl Entry {
    /// Its versioned name, `family.verb@major`.
    #[must_use]
    pub fn versioned(&self) -> String {
        format!("{}@{}", self.name, self.major)
    }
}

/// The failure reasons every command shares.
pub const COMMON_REASONS: &[&str] = &[
    "grant",
    "invalid",
    "reference",
    "undeclared_command",
    "unknown_pending",
    "ending",
    "paused",
    "moved",
    "duplicate",
    "version",
    "not_built",
];

/// Why a client's request is refused at admission.
pub const CLIENT_REFUSALS: &[&str] = &[
    "grant",
    "person_only",
    "invalid",
    "requirement",
    "not_found",
    "ended",
    "rate",
    "fuel",
    "revoked",
    "expired",
    "version",
    "request_reused",
    "transcript",
];

/// The outcome classes, by where they are read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutcomeClasses {
    /// What admitting a request answers.
    pub admission: &'static [&'static str],
    /// An effect row's states and its settled results.
    pub effect: &'static [&'static str],
    /// Why an effect waits `planned` without a result.
    pub waiting: &'static [&'static str],
    /// The request route's `entry` field.
    pub entry: &'static [&'static str],
    /// A mission's outcome.
    pub mission: &'static [&'static str],
    /// A Decision's states.
    pub decision: &'static [&'static str],
}

pub const OUTCOME_CLASSES: OutcomeClasses = OutcomeClasses {
    admission: &["accepted", "refused", "unreachable", "indeterminate"],
    effect: &["planned", "started", "ok", "failed", "unknown"],
    waiting: &["waiting_slot", "waiting_claim", "waiting_transfer"],
    entry: &["pending", "done", "dropped"],
    mission: &["finished", "failed", "stopped"],
    decision: &["open", "answered", "expired", "withdrawn"],
};

const fn row(
    person: Allow,
    session: Allow,
    client: Allow,
    rules: Allow,
    program: Allow,
    manager: Allow,
) -> WhoMayIssue {
    WhoMayIssue {
        person,
        session,
        client,
        rules,
        program,
        manager,
    }
}

use Allow::{Limited, No, RootOnly, ViaManagerAnswer, ViaStage, WithDecide, WithGrant, Yes};

const MISSION_OWN: WhoMayIssue = row(Yes, WithGrant, No, Yes, Yes, No);
const PERSON_ONLY: WhoMayIssue = row(Yes, No, No, No, No, No);
const KERNEL_ONLY: WhoMayIssue = row(No, No, No, No, No, No);
const GLOBAL_ONLY: WhoMayIssue = row(No, No, No, RootOnly, No, No);

const CLIENT_SLICE: Status = Status::NotBuilt("client grants and tokens");
const CHECK_SLICE: Status = Status::NotBuilt("the work-until-check slice");
const DECISION_SLICE: Status = Status::NotBuilt("the Decisions slice");
const REQUEST_SLICE: Status = Status::NotBuilt("request keys and the start route");

#[allow(clippy::too_many_arguments)]
const fn effect(
    name: &'static str,
    command: Command,
    class: Class,
    grant: &'static str,
    subject: Option<&'static str>,
    args: &'static [&'static str],
    reasons: &'static [&'static str],
    issue: WhoMayIssue,
) -> Entry {
    Entry {
        name,
        major: MAJOR,
        kind: Kind::Effect,
        command: Some(command),
        class: Some(class),
        grant,
        repeat_safe: false,
        subject,
        args,
        reasons,
        issue,
        status: Status::Built,
    }
}

const fn other(
    name: &'static str,
    kind: Kind,
    args: &'static [&'static str],
    issue: WhoMayIssue,
    status: Status,
) -> Entry {
    Entry {
        name,
        major: MAJOR,
        kind,
        command: None,
        class: None,
        grant: "person",
        repeat_safe: false,
        subject: None,
        args,
        reasons: &[],
        issue,
        status,
    }
}

/// Every catalogue entry, in a fixed order.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn catalogue() -> Vec<Entry> {
    use Class::{Local, Model, Outside};
    use Command as C;
    let mut v = vec![
        effect(
            "session.start",
            C::SessionStart,
            Outside,
            "session.start",
            Some("child,prompt"),
            &[
                "prompt",
                "project",
                "cwd",
                "harness",
                "model",
                "effort",
                "ultra",
                "continue",
                "child",
                "permissions",
            ],
            &[
                "no_route",
                "no_harness",
                "fuel",
                "rate",
                "rex",
                "dispatch",
                "name_taken",
                "ephemeral_done",
            ],
            row(
                Yes,
                WithGrant,
                Limited("run, or a named mission's verb; permissions at most reviewed"),
                Yes,
                Yes,
                ViaManagerAnswer,
            ),
        ),
        effect(
            "session.prompt",
            C::SessionPrompt,
            Outside,
            "session.prompt",
            Some("session"),
            &["session", "text", "when"],
            &[
                "not_reader",
                "ended",
                "left_in_editor",
                "refused",
                "cancelled",
            ],
            row(
                Yes,
                WithGrant,
                Limited("a named mission's verb; turn_end only; target at most reviewed"),
                Yes,
                Yes,
                ViaManagerAnswer,
            ),
        ),
        effect(
            "session.answer",
            C::SessionAnswer,
            Outside,
            "session.answer",
            Some("session"),
            &["session", "request", "choice"],
            &["gone", "person_typed", "not_offered"],
            row(Yes, WithDecide, No, WithDecide, WithDecide, No),
        ),
        Entry {
            repeat_safe: true,
            ..effect(
                "session.stop",
                C::SessionStop,
                Outside,
                "session.stop",
                Some("session"),
                &["session", "mode", "reason"],
                &["ended"],
                row(
                    Yes,
                    WithGrant,
                    Limited("its own runs' sessions; turn_end only"),
                    Yes,
                    Yes,
                    No,
                ),
            )
        },
        effect(
            "mission.finish",
            C::MissionFinish,
            Local,
            "own_mission",
            None,
            &["outcome", "summary"],
            &["ended"],
            row(No, WithGrant, No, Yes, Yes, ViaManagerAnswer),
        ),
        effect(
            "mission.start",
            C::MissionStart,
            Local,
            "mission.start",
            None,
            &["definition", "name", "prompt", "project", "grants", "kept"],
            &[
                "definition",
                "depth",
                "count",
                "client_origin",
                "name_taken",
            ],
            MISSION_OWN,
        ),
        effect(
            "mission.adopt",
            C::MissionAdopt,
            Local,
            "mission.adopt",
            Some("child"),
            &["child", "from"],
            &["moved", "ancestor"],
            MISSION_OWN,
        ),
        effect(
            "notify",
            C::Notify,
            Local,
            "notify",
            None,
            &["kind", "need", "text", "urgency", "key"],
            &["closed"],
            row(
                Yes,
                WithGrant,
                Limited("a named mission's verb"),
                Yes,
                Yes,
                No,
            ),
        ),
        effect(
            "event.emit",
            C::EventEmit,
            Local,
            "event.emit",
            None,
            &["type", "subject", "data"],
            &["type"],
            MISSION_OWN,
        ),
        effect(
            "state.set",
            C::StateSet,
            Local,
            "own_mission",
            None,
            &["path", "value", "remove"],
            &["size"],
            MISSION_OWN,
        ),
        effect(
            "decision.ask",
            C::DecisionAsk,
            Local,
            "decision.ask",
            None,
            &[
                "kind",
                "about",
                "question",
                "choices",
                "deadline_secs",
                "on_deadline",
                "stages",
            ],
            &["choices", "deadline"],
            row(
                Yes,
                WithGrant,
                Limited("a named mission's verb"),
                Yes,
                Yes,
                ViaManagerAnswer,
            ),
        ),
        effect(
            "decision.answer",
            C::DecisionAnswer,
            Local,
            "decide",
            None,
            &["decision", "choice", "note"],
            &[
                "answered",
                "withdrawn",
                "person_only",
                "not_offered",
                "no_decide_grant",
                "stage",
            ],
            row(
                Yes,
                WithDecide,
                Limited("a named mission's verb; decide at most question"),
                WithDecide,
                WithDecide,
                ViaStage,
            ),
        ),
        Entry {
            status: DECISION_SLICE,
            ..effect(
                "decision.withdraw",
                C::DecisionWithdraw,
                Local,
                "own_mission",
                None,
                &["once", "reason"],
                &["not_found", "answered", "not_own"],
                row(No, No, No, Yes, Yes, No),
            )
        },
        effect(
            "timer.set",
            C::TimerSet,
            Local,
            "own_mission",
            None,
            &["key", "at", "after_secs", "every_secs", "body"],
            &["range"],
            row(Yes, WithGrant, No, Yes, Yes, ViaManagerAnswer),
        ),
        effect(
            "timer.cancel",
            C::TimerCancel,
            Local,
            "own_mission",
            None,
            &["key"],
            &[],
            MISSION_OWN,
        ),
        effect(
            "record.write",
            C::RecordWrite,
            Local,
            "record.write",
            None,
            &["record", "value", "from"],
            &["size"],
            MISSION_OWN,
        ),
        effect(
            "definition.change",
            C::DefinitionChange,
            Local,
            "definition.change",
            None,
            &["patch", "body", "reason", "base"],
            &["base", "invalid", "rate", "issuer"],
            row(Yes, WithGrant, No, No, No, No),
        ),
        Entry {
            status: CHECK_SLICE,
            ..effect(
                "check.report",
                C::CheckReport,
                Local,
                "check.report",
                None,
                &["verdict", "note"],
                &[],
                row(No, Limited("its own child only"), No, No, No, No),
            )
        },
        Entry {
            kind: Kind::Global,
            ..effect(
                "mission.send",
                C::MissionSend,
                Local,
                "global",
                None,
                &["mission", "body"],
                &[],
                GLOBAL_ONLY,
            )
        },
        Entry {
            kind: Kind::Global,
            ..effect(
                "notification.deliver",
                C::NotificationDeliver,
                Outside,
                "global",
                Some("key"),
                &["key"],
                &[],
                GLOBAL_ONLY,
            )
        },
        Entry {
            kind: Kind::KernelOnly,
            ..effect(
                "manager.ask",
                C::ManagerAsk,
                Model,
                "kernel",
                None,
                &["packet"],
                &[],
                KERNEL_ONLY,
            )
        },
        Entry {
            kind: Kind::KernelOnly,
            ..effect(
                "helper.call",
                C::HelperCall,
                Model,
                "kernel",
                None,
                &["packet"],
                &[],
                KERNEL_ONLY,
            )
        },
    ];
    let built = Status::Built;
    let later = Status::NotBuilt("keeping and splitting missions");
    v.extend([
        other(
            "mission.pause",
            Kind::Control,
            &["stop_children"],
            PERSON_ONLY,
            built,
        ),
        other("mission.resume", Kind::Control, &[], PERSON_ONLY, built),
        other("mission.end", Kind::Control, &[], PERSON_ONLY, built),
        other("mission.reopen", Kind::Control, &[], PERSON_ONLY, built),
        other("mission.keep", Kind::Control, &[], PERSON_ONLY, later),
        other(
            "mission.join",
            Kind::Control,
            &["child", "from"],
            PERSON_ONLY,
            built,
        ),
        other(
            "mission.split",
            Kind::Control,
            &["children"],
            PERSON_ONLY,
            later,
        ),
        other(
            "mission.move",
            Kind::Control,
            &["version"],
            PERSON_ONLY,
            built,
        ),
        other(
            "mission.grants",
            Kind::Control,
            &["grants"],
            PERSON_ONLY,
            built,
        ),
    ]);
    // The client and session-mode request surface, named here so the vocabulary is
    // whole; each is refused `not_built` until request keys and client grants arrive.
    let client = row(
        Yes,
        Limited("in its own mission, keyed by its session"),
        Limited("under its client grant"),
        No,
        No,
        No,
    );
    v.extend([
        other(
            "mission.create",
            Kind::Request,
            &["request_id", "definition", "name", "prompt", "start"],
            client,
            REQUEST_SLICE,
        ),
        other(
            "mission.command",
            Kind::Request,
            &["request_id", "command", "args"],
            client,
            REQUEST_SLICE,
        ),
        other(
            "request.read",
            Kind::Request,
            &["request_id"],
            client,
            REQUEST_SLICE,
        ),
        other(
            "run.result",
            Kind::Request,
            &["mission"],
            client,
            CLIENT_SLICE,
        ),
    ]);
    v
}

/// The catalogue entry of an effect command.
#[must_use]
pub fn entry(command: Command) -> Option<Entry> {
    catalogue().into_iter().find(|e| e.command == Some(command))
}

/// Resolves `family.verb` or `family.verb@major` to its entry: an unknown name is
/// `invalid`, and a major the kernel does not serve is `version`.
pub fn resolve(name: &str, config: &Config) -> Result<Entry, Reason> {
    let (base, major) = match name.split_once('@') {
        Some((base, major)) => (base, Some(major)),
        None => (name, None),
    };
    let found = catalogue()
        .into_iter()
        .find(|e| e.name == base)
        .ok_or(Reason::Invalid)?;
    if let Some(major) = major {
        let served = major.parse::<u32>().ok() == Some(found.major);
        if !served && config.on(Rule::VersionChecked) {
            return Err(Reason::Version);
        }
    }
    Ok(found)
}

/// Whether `origin` may issue `command` by the who-may-issue column, and whether the
/// kernel carries it out yet. The kernel itself is not limited by a column. A grant
/// the column asks for is checked after this, against what the mission holds.
pub fn admit(origin: &Origin, command: Command, config: &Config) -> Result<(), Reason> {
    let Some(entry) = entry(command) else {
        return Err(Reason::Invalid);
    };
    if let Some(column) = Column::of(origin)
        && config.on(Rule::IssuerColumn)
    {
        let cell = entry.issue.cell(column);
        let root = matches!(origin, Origin::RootRule(_));
        if !cell.allows() || (cell == RootOnly && !root) {
            return Err(Reason::Grant);
        }
        // What a client may do is bounded by client grants, which are not built.
        if column == Column::Client {
            return Err(Reason::NotBuilt);
        }
    }
    if matches!(entry.status, Status::NotBuilt(_)) && config.on(Rule::NotBuiltRefused) {
        return Err(Reason::NotBuilt);
    }
    Ok(())
}

/// Admits any catalogue entry by name for an issuer: the name and version resolve,
/// the issuer's column allows it, and the kernel carries it out. A control command
/// from anyone but the person is refused `person_only`. The control and request
/// routes call this before their own checks.
pub fn admit_named(issuer: &Issuer, name: &str, config: &Config) -> Result<Entry, Reason> {
    let entry = resolve(name, config)?;
    if let Some(command) = entry.command {
        admit(&issuer.origin(), command, config)?;
        return Ok(entry);
    }
    let origin = issuer.origin();
    if let Some(column) = Column::of(&origin)
        && config.on(Rule::IssuerColumn)
        && !entry.issue.cell(column).allows()
    {
        return Err(if entry.kind == Kind::Control {
            Reason::PersonOnly
        } else {
            Reason::Grant
        });
    }
    if matches!(entry.status, Status::NotBuilt(_)) && config.on(Rule::NotBuiltRefused) {
        return Err(Reason::NotBuilt);
    }
    Ok(entry)
}

/// Admits a `command` entry's body: its `command` name, when it names one, must
/// resolve and agree with its intent; then [`admit`] by its issuer.
pub fn admit_body(
    issuer: &Issuer,
    command: Command,
    named: Option<&str>,
    config: &Config,
) -> Result<(), Reason> {
    if let Some(named) = named {
        let entry = resolve(named, config)?;
        if entry.command != Some(command) {
            return Err(Reason::Invalid);
        }
    }
    admit(&issuer.origin(), command, config)
}

/// A Decision kind's choices and which of them are the person's alone. Choices that
/// depend on the case (a move's versions, a limit's harnesses) are named by pattern.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KindChoices {
    pub kind: DecisionKind,
    /// Only the person answers any choice of this kind.
    pub person_only: bool,
    pub choices: Vec<ChoiceSpec>,
}

/// One choice a kind offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ChoiceSpec {
    pub id: &'static str,
    /// Choosing it can do no harm the person did not already accept.
    pub safe: bool,
    /// Only the person stage may choose it.
    pub person: bool,
}

/// The Decision kinds, with their choices and the person-only flags. For
/// `uncertain_outcome`, `it_did_not` and `retry` are the person's unless the
/// command is repeat-safe, and `retry` is withheld for a `once` and after the end.
#[must_use]
pub fn decision_kinds() -> Vec<KindChoices> {
    use DecisionKind as K;
    let k = |kind: K, choices: &[(&'static str, bool, bool)]| KindChoices {
        kind,
        person_only: kind.person_only(),
        choices: choices
            .iter()
            .map(|&(id, safe, person)| ChoiceSpec { id, safe, person })
            .collect(),
    };
    vec![
        k(K::Approval, &[]),
        k(K::Prompt, &[("to_person", true, false)]),
        k(K::Question, &[]),
        k(K::Notice, &[("acknowledge", true, false)]),
        k(
            K::Limit,
            &[
                ("wait_for_reset", true, false),
                ("switch:<harness>", false, false),
                ("stop", true, false),
            ],
        ),
        k(K::Route, &[]),
        k(
            K::UncertainOutcome,
            &[
                ("it_happened", false, false),
                ("it_did_not", false, true),
                ("retry", false, true),
                ("leave_unknown", true, false),
            ],
        ),
        k(
            K::Supervision,
            &[
                ("retry", false, true),
                ("restart_once", false, true),
                ("skip_entry", false, true),
                ("revert_definition", false, true),
                ("leave_stopped", true, true),
                ("pause_mission", true, true),
                ("end", false, true),
            ],
        ),
        k(
            K::SelfChange,
            &[("apply", false, true), ("reject", true, true)],
        ),
        k(K::Grant, &[("apply", false, true), ("reject", true, true)]),
        k(
            K::Move,
            &[("<version>", false, true), ("stay_paused", true, true)],
        ),
        k(K::Handoff, &[("done", false, true), ("cancel", true, true)]),
        k(
            K::AgentRequest,
            &[("apply", false, true), ("reject", true, true)],
        ),
        k(
            K::DefinitionFork,
            &[("apply_over", false, true), ("keep_current", true, true)],
        ),
        k(
            K::EngineUpgrade,
            &[
                ("apply", false, true),
                ("remove_program", false, true),
                ("wait", true, true),
            ],
        ),
    ]
}

/// Every mailbox entry kind a rule's `on` may name, besides logged events, which
/// keep their own type names.
#[must_use]
pub fn entry_kinds() -> Vec<String> {
    use crate::ids::{ChildName, DecisionId, EffectKey};
    use crate::mailbox::{ChildChange, Control, DecisionEvent, EffectResult, Occurrence};
    let key = EffectKey {
        claim: 1,
        step: 1,
        index: 0,
    };
    let id = DecisionId::mint("kinds", 0);
    let mut occurrences = Vec::new();
    if let Ok(name) = ChildName::parse("c") {
        for change in [
            ChildChange::Started { generation: 1 },
            ChildChange::Lost { generation: 1 },
            ChildChange::Stalled { due: 0 },
            ChildChange::Paused {
                log_seq: 0,
                generation: 1,
            },
            ChildChange::Resumed {
                log_seq: 0,
                generation: 1,
            },
            ChildChange::Exited { generation: 1 },
            ChildChange::Deadline { due: 0 },
        ] {
            occurrences.push(Occurrence::Child {
                name: name.clone(),
                change,
            });
        }
    }
    for joined in [true, false] {
        occurrences.push(Occurrence::Moved { seq: 0, joined });
    }
    occurrences.push(Occurrence::Timer {
        key: String::new(),
        due: 0,
    });
    for event in [
        DecisionEvent::Asked,
        DecisionEvent::Answered,
        DecisionEvent::Expired,
    ] {
        occurrences.push(Occurrence::Decision {
            id: id.clone(),
            event,
        });
    }
    for result in [
        EffectResult::Ok,
        EffectResult::Failed,
        EffectResult::Unknown,
        EffectResult::ManagerAnswered,
    ] {
        occurrences.push(Occurrence::Effect { key, result });
    }
    for command in [
        Control::Paused,
        Control::Resumed,
        Control::Ending,
        Control::Reopened,
        Control::GrantsChanged,
        Control::DefinitionMoved,
    ] {
        occurrences.push(Occurrence::Control {
            request: String::new(),
            command,
        });
    }
    occurrences.extend([
        Occurrence::Command {
            request: String::new(),
        },
        Occurrence::Message {
            firing: String::new(),
        },
        Occurrence::Started,
        Occurrence::Idle { step: 0 },
        Occurrence::Overflow {
            kind: String::new(),
            first_seq: 0,
        },
    ]);
    let mut kinds: Vec<String> = occurrences.iter().map(Occurrence::kind).collect();
    kinds.sort();
    kinds.dedup();
    kinds
}

/// Vocabulary 1 as the fixture records it, with every object's keys sorted and every
/// list in catalogue order, so the same code renders the same bytes.
#[must_use]
pub fn fixture() -> serde_json::Value {
    use serde_json::json;
    let commands: Vec<_> = catalogue()
        .iter()
        .map(|e| {
            let mut v = serde_json::to_value(e).unwrap_or_default();
            if let Some(obj) = v.as_object_mut() {
                obj.insert("versioned".to_owned(), json!(e.versioned()));
            }
            v
        })
        .collect();
    let issuers: Vec<_> = [
        IssuerClass::Person,
        IssuerClass::Agent,
        IssuerClass::Client,
        IssuerClass::Program,
    ]
    .into_iter()
    .map(|class| {
        let columns: Vec<Column> = Column::ALL
            .into_iter()
            .filter(|c| c.class() == class)
            .collect();
        json!({ "kind": class, "columns": columns })
    })
    .collect();
    let reasons: Vec<&str> = Reason::FIXED.iter().map(Reason::word).collect();
    let modes: Vec<_> = Mode::ALL
        .into_iter()
        .map(|m| json!({ "mode": m, "rank": m.rank(), "in_lists": m != Mode::Harness }))
        .collect();
    let value = json!({
        "vocabulary": MAJOR,
        "builtins": [DEFAULT_DEFINITION, UNTIL_CHECK_DEFINITION],
        "issuers": issuers,
        "columns": Column::ALL,
        "commands": commands,
        "entry_kinds": entry_kinds(),
        "reasons": {
            "kernel": reasons,
            "common": COMMON_REASONS,
            "client_refusals": CLIENT_REFUSALS,
        },
        "outcome_classes": OUTCOME_CLASSES,
        "decision_kinds": decision_kinds(),
        "permissions": {
            "modes": modes,
            "default": Mode::Ask,
            "client_ceiling": CLIENT_PERMISSION_CEILING,
        },
        "shapes": crate::shapes::examples(),
    });
    sorted(value)
}

/// The value with every object's keys in sorted order, whatever map the JSON
/// library keeps.
fn sorted(value: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::Object(map) => {
            let mut pairs: Vec<(String, Value)> = map.into_iter().collect();
            pairs.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(pairs.into_iter().map(|(k, v)| (k, sorted(v))).collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
        other => other,
    }
}
