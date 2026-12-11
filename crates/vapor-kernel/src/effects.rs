// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Effects: the catalogue's columns the kernel needs, the intents a step produces,
//! the subjects of the unknown refusal, and the row's protocol as a pure machine
//! (`planned`, `started`, then `ok`, `failed`, or `unknown`).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::grants::GrantSet;
use crate::ids::{ChildName, ChildRef, DecisionId, EffectKey, MissionId, OnceKey};
use crate::{Config, Rule};

/// Where an effect runs: inside the step's transaction, or outside after the commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    Local,
    Outside,
    Model,
}

/// Vocabulary 1's effect commands. Their catalogue entries (arguments, reasons, who
/// may issue them, and whether the kernel carries them out yet) are in
/// [`vocabulary`](crate::vocabulary); these are the columns the step and the journal
/// read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Command {
    BrowserRead,
    TurnSummarize,
    SessionStart,
    SessionPrompt,
    SessionAnswer,
    SessionStop,
    MissionFinish,
    MissionStart,
    MissionAdopt,
    Notify,
    EventEmit,
    StateSet,
    DecisionAsk,
    DecisionAnswer,
    TimerSet,
    TimerCancel,
    RecordWrite,
    DefinitionChange,
    MissionSend,
    NotificationDeliver,
    ManagerAsk,
    HelperCall,
    /// Withdraws a `question` the mission itself asked; its behaviour is not built.
    DecisionWithdraw,
}

impl Command {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::BrowserRead => "browser.read",
            Self::TurnSummarize => "turn.summarize",
            Self::SessionStart => "session.start",
            Self::SessionPrompt => "session.prompt",
            Self::SessionAnswer => "session.answer",
            Self::SessionStop => "session.stop",
            Self::MissionFinish => "mission.finish",
            Self::MissionStart => "mission.start",
            Self::MissionAdopt => "mission.adopt",
            Self::Notify => "notify",
            Self::EventEmit => "event.emit",
            Self::StateSet => "state.set",
            Self::DecisionAsk => "decision.ask",
            Self::DecisionAnswer => "decision.answer",
            Self::TimerSet => "timer.set",
            Self::TimerCancel => "timer.cancel",
            Self::RecordWrite => "record.write",
            Self::DefinitionChange => "definition.change",
            Self::MissionSend => "mission.send",
            Self::NotificationDeliver => "notification.deliver",
            Self::ManagerAsk => "manager.ask",
            Self::HelperCall => "helper.call",
            Self::DecisionWithdraw => "decision.withdraw",
        }
    }

    #[must_use]
    pub fn class(self) -> Class {
        match self {
            Self::BrowserRead
            | Self::SessionStart
            | Self::SessionPrompt
            | Self::SessionAnswer
            | Self::SessionStop
            | Self::NotificationDeliver => Class::Outside,
            Self::ManagerAsk | Self::HelperCall | Self::TurnSummarize => Class::Model,
            _ => Class::Local,
        }
    }

    /// Carrying it out twice has the effect of carrying it out once. In vocabulary 1
    /// only `session.stop` is.
    #[must_use]
    pub fn repeat_safe(self) -> bool {
        matches!(self, Self::SessionStop)
    }

    /// It starts work, so it needs an active mission at plan time and at start.
    #[must_use]
    pub fn start_bearing(self) -> bool {
        matches!(
            self,
            Self::SessionStart | Self::MissionStart | Self::TurnSummarize
        )
    }

    /// Every effect command, in catalogue order.
    pub const ALL: [Command; 23] = [
        Self::BrowserRead,
        Self::TurnSummarize,
        Self::SessionStart,
        Self::SessionPrompt,
        Self::SessionAnswer,
        Self::SessionStop,
        Self::MissionFinish,
        Self::MissionStart,
        Self::MissionAdopt,
        Self::Notify,
        Self::EventEmit,
        Self::StateSet,
        Self::DecisionAsk,
        Self::DecisionAnswer,
        Self::DecisionWithdraw,
        Self::TimerSet,
        Self::TimerCancel,
        Self::RecordWrite,
        Self::DefinitionChange,
        Self::MissionSend,
        Self::NotificationDeliver,
        Self::ManagerAsk,
        Self::HelperCall,
    ];

    /// The command its catalogue name names.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.name() == name)
    }

    /// A mission may always do this to itself; no grant is checked.
    #[must_use]
    pub fn own_mission_always(self) -> bool {
        matches!(
            self,
            Self::MissionFinish
                | Self::StateSet
                | Self::TimerSet
                | Self::TimerCancel
                | Self::DecisionWithdraw
        )
    }
}

/// A prompt by reference: a writing the person made, a literal by its digest, or the
/// mission's first prompt.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PromptRef {
    Writing(String),
    Literal { sha256: String },
    FromMission,
}

impl PromptRef {
    /// A literal prompt, named by the SHA-256 of its text.
    #[must_use]
    pub fn literal(text: &str) -> Self {
        Self::Literal {
            sha256: hex(&Sha256::digest(text.as_bytes())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Restart {
    Temporary,
    Transient,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildSpec {
    pub name: ChildName,
    pub restart: Restart,
    /// Automatic restarts allowed within one window.
    pub max_restarts: u32,
    /// The window's length in awake seconds, opened at the first restart.
    pub window_secs: u64,
    /// The harness it runs (`claude:home`), checked against the grant's `harness`.
    pub harness: Option<String>,
    /// The folder it works in, checked against the grant's `paths`.
    pub cwd: Option<String>,
    /// The child template whose settings, grants, and permissions it takes, when it
    /// is not the one its name names; each attempt may then have its own name.
    pub template: Option<ChildName>,
}

impl ChildSpec {
    /// Restarts 3 in 3,600 seconds, no harness or folder named.
    #[must_use]
    pub fn new(name: ChildName, restart: Restart) -> Self {
        Self {
            name,
            restart,
            max_restarts: 3,
            window_secs: 3600,
            harness: None,
            cwd: None,
            template: None,
        }
    }

    /// The template it takes: `template`, else the one its name names.
    #[must_use]
    pub fn template(&self) -> &ChildName {
        self.template.as_ref().unwrap_or(&self.name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopMode {
    TurnEnd,
    Now,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Finished,
    Stopped,
    Failed,
}

/// One effect's command and arguments, typed where the kernel reads them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Intent {
    SessionStart {
        child: ChildSpec,
        prompt: PromptRef,
        /// Resume this session's conversation (a continuation).
        continues: Option<ChildRef>,
        /// The generation it starts; a restart or continuation raises it.
        generation: u32,
    },
    SessionPrompt {
        session: ChildRef,
        prompt: PromptRef,
    },
    SessionAnswer {
        session: ChildRef,
        choice: String,
    },
    SessionStop {
        session: ChildRef,
        mode: StopMode,
    },
    MissionFinish {
        outcome: Outcome,
    },
    MissionStart {
        name: ChildName,
        grants: GrantSet,
        kept: bool,
    },
    StateSet {
        key: String,
        value: Value,
    },
    DecisionAnswer {
        decision: DecisionId,
        choice: String,
    },
    TimerSet {
        key: String,
        due: u64,
    },
    TimerCancel {
        key: String,
    },
    ManagerAsk {
        packet: String,
    },
    /// Commands whose tables arrive with later slices (`notify`, `event.emit`,
    /// `record.write`, `definition.change`, `decision.ask`, `mission.adopt`,
    /// `mission.send`, `notification.deliver`, `helper.call`): the row is the record
    /// here, and a [`LocalSink`](crate::step::LocalSink) carries out local ones.
    Other {
        command: Command,
        args: Value,
        subject: Option<String>,
    },
}

/// What the unknown refusal compares: the catalogue's subject column.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Subject {
    Child(ChildName),
    Session(ChildRef),
    Prompt(PromptRef),
    Key(String),
}

impl Intent {
    #[must_use]
    pub fn command(&self) -> Command {
        match self {
            Self::SessionStart { .. } => Command::SessionStart,
            Self::SessionPrompt { .. } => Command::SessionPrompt,
            Self::SessionAnswer { .. } => Command::SessionAnswer,
            Self::SessionStop { .. } => Command::SessionStop,
            Self::MissionFinish { .. } => Command::MissionFinish,
            Self::MissionStart { .. } => Command::MissionStart,
            Self::StateSet { .. } => Command::StateSet,
            Self::DecisionAnswer { .. } => Command::DecisionAnswer,
            Self::TimerSet { .. } => Command::TimerSet,
            Self::TimerCancel { .. } => Command::TimerCancel,
            Self::ManagerAsk { .. } => Command::ManagerAsk,
            Self::Other { command, .. } => *command,
        }
    }

    /// The subjects of this effect. `session.start` has both its child name and its
    /// prompt, each a subject on its own, so renaming the child does not escape the
    /// refusal.
    #[must_use]
    pub fn subjects(&self, config: &Config) -> Vec<Subject> {
        match self {
            Self::SessionStart { child, prompt, .. } => {
                let mut out = vec![Subject::Child(child.name.clone())];
                if config.on(Rule::PromptIsASubject) {
                    out.push(Subject::Prompt(prompt.clone()));
                }
                out
            }
            Self::SessionPrompt { session, .. }
            | Self::SessionAnswer { session, .. }
            | Self::SessionStop { session, .. } => vec![Subject::Session(session.clone())],
            Self::MissionStart { name, .. } => vec![Subject::Child(name.clone())],
            Self::Other {
                subject: Some(s), ..
            } => vec![Subject::Key(s.clone())],
            _ => Vec::new(),
        }
    }

    /// The child this effect acts on, for the moved check at start.
    #[must_use]
    pub fn target_child(&self) -> Option<&ChildRef> {
        match self {
            Self::SessionPrompt { session, .. }
            | Self::SessionAnswer { session, .. }
            | Self::SessionStop { session, .. } => Some(session),
            Self::SessionStart { continues, .. } => continues.as_ref(),
            _ => None,
        }
    }

    /// The record a grant must cover.
    #[must_use]
    pub fn target(&self) -> String {
        match self {
            Self::SessionStart { child, .. } => format!("mission/self/child/{}", child.name),
            Self::MissionStart { name, .. } => format!("mission/self/child/{name}"),
            Self::SessionPrompt { .. } | Self::SessionAnswer { .. } | Self::SessionStop { .. } => {
                "mission/self/session".to_owned()
            }
            _ => "mission/self".to_owned(),
        }
    }

    /// The harness and folder a grant's `harness` and `paths` restrict.
    #[must_use]
    pub fn harness_and_path(&self) -> (Option<&str>, Option<&str>) {
        match self {
            Self::SessionStart { child, .. } => (child.harness.as_deref(), child.cwd.as_deref()),
            _ => (None, None),
        }
    }

    /// SHA-256 of the command and its arguments in canonical form (sorted keys).
    #[must_use]
    pub fn digest(&self) -> String {
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        format!("sha256:{}", hex(&Sha256::digest(&bytes)))
    }
}

/// Whether an `unknown` row refuses a new intent from the same mission: the same
/// command on a shared subject, an unknown prompt to a session against a continuation
/// of that session, and an unknown start against a prompt of the same text.
#[must_use]
pub fn blocked_by_unknown(intent: &Intent, row: &EffectRow, config: &Config) -> bool {
    let command = intent.command();
    if command.repeat_safe() || !config.on(Rule::UnknownBlocksSameSubject) {
        return false;
    }
    let subjects = intent.subjects(config);
    if row.command == command && row.subjects.iter().any(|s| subjects.contains(s)) {
        return true;
    }
    if !config.on(Rule::PromptBlocksContinue) {
        return false;
    }
    match intent {
        Intent::SessionStart {
            continues: Some(session),
            ..
        } => {
            matches!(row.command, Command::SessionPrompt | Command::SessionAnswer)
                && row.subjects.contains(&Subject::Session(session.clone()))
        }
        Intent::SessionPrompt { prompt, .. } => {
            row.command == Command::SessionStart
                && row.subjects.contains(&Subject::Prompt(prompt.clone()))
        }
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectState {
    Started,
    Planned,
    Unknown,
    Failed,
    Ok,
}

impl EffectState {
    #[must_use]
    pub fn settled(self) -> bool {
        matches!(self, Self::Ok | Self::Failed | Self::Unknown)
    }
}

/// Why a row is `failed` or `unknown`: the reasons every command shares, and a
/// command's own closed reasons by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Grant,
    Invalid,
    Reference,
    UnknownPending,
    Ending,
    Paused,
    Moved,
    Duplicate,
    /// A start under a name whose child is live.
    NameTaken,
    EphemeralDone,
    /// The queued request was fenced: cancelled before anyone took it.
    Cancelled,
    /// A model call found `started` at restart.
    Interrupted,
    /// The executor could not tell whether it happened.
    Unclear,
    /// The command names a vocabulary major the kernel does not serve.
    Version,
    /// The catalogue names the command, but the kernel does not carry it out yet.
    NotBuilt,
    /// A choice or act only the person may make.
    PersonOnly,
    /// The client that sent it was revoked.
    Revoked,
    /// The client's token or grant expired.
    Expired,
    /// A request id used again with other arguments.
    RequestReused,
    /// A kept mission asked for by a mission whose origin includes a client.
    ClientOrigin,
    /// A Decision asked by another writer.
    NotOwn,
    Named(String),
}

impl Reason {
    /// Every reason with a fixed word, in the vocabulary's spelling.
    pub const FIXED: [Reason; 21] = [
        Self::Grant,
        Self::Invalid,
        Self::Reference,
        Self::UnknownPending,
        Self::Ending,
        Self::Paused,
        Self::Moved,
        Self::Duplicate,
        Self::NameTaken,
        Self::EphemeralDone,
        Self::Cancelled,
        Self::Interrupted,
        Self::Unclear,
        Self::Version,
        Self::NotBuilt,
        Self::PersonOnly,
        Self::Revoked,
        Self::Expired,
        Self::RequestReused,
        Self::ClientOrigin,
        Self::NotOwn,
    ];

    /// Its word in the vocabulary (`unknown_pending`, `not_built`); a command's own
    /// reason is its name.
    #[must_use]
    pub fn word(&self) -> &str {
        match self {
            Self::Grant => "grant",
            Self::Invalid => "invalid",
            Self::Reference => "reference",
            Self::UnknownPending => "unknown_pending",
            Self::Ending => "ending",
            Self::Paused => "paused",
            Self::Moved => "moved",
            Self::Duplicate => "duplicate",
            Self::NameTaken => "name_taken",
            Self::EphemeralDone => "ephemeral_done",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
            Self::Unclear => "unclear",
            Self::Version => "version",
            Self::NotBuilt => "not_built",
            Self::PersonOnly => "person_only",
            Self::Revoked => "revoked",
            Self::Expired => "expired",
            Self::RequestReused => "request_reused",
            Self::ClientOrigin => "client_origin",
            Self::NotOwn => "not_own",
            Self::Named(name) => name,
        }
    }
}

/// Who wrote a result that replaced `unknown`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolvedBy {
    Observe,
    Decision(DecisionId),
}

/// Whose authority an effect carries. The kernel stamps it: a handler's effects
/// carry that handler's stage, and a `command` entry's effects carry its issuer. A
/// handler never chooses it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Origin {
    Kernel,
    Rule(String),
    Program,
    Manager,
    /// A `command` the person issued.
    Person,
    /// A `command` a session issued, which acts as that session.
    Session(ChildRef),
    /// A message a global rule of root's sent.
    RootRule(String),
    /// A `command` a client program sent with its own token.
    Client(String),
}

impl Origin {
    /// The Decision stage an answer with this authority is written at; `None` for
    /// authority that answers no Decision from a step.
    #[must_use]
    pub fn stage(&self) -> Option<crate::decisions::Stage> {
        use crate::decisions::Stage;
        match self {
            Self::Rule(_) => Some(Stage::Rules),
            Self::Program => Some(Stage::Program),
            Self::Manager => Some(Stage::Manager),
            Self::Person => Some(Stage::Person),
            Self::Kernel | Self::Session(_) | Self::RootRule(_) | Self::Client(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectRow {
    pub mission: MissionId,
    pub key: EffectKey,
    pub command: Command,
    pub class: Class,
    pub intent: Intent,
    pub digest: String,
    pub origin: Origin,
    pub once: Option<OnceKey>,
    pub subjects: Vec<Subject>,
    /// For a start: the child id minted when it was planned, which the executor
    /// creates the session under.
    pub child: Option<ChildRef>,
    pub state: EffectState,
    pub reason: Option<Reason>,
    pub result: Option<Value>,
    pub resolved_by: Option<ResolvedBy>,
    /// The step asked for an `effect.ok` entry.
    pub notify: bool,
}

/// What an executor saw when it looked at a request, at restart or later.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// It can tell exactly that it happened.
    Happened(Value),
    /// It was carried out and failed in a way the command names.
    FailedExact(String),
    /// The request is held somewhere and nobody has taken it yet.
    NotTaken,
    /// Nothing holds the request and nothing can carry it out any more (for
    /// `session.start`: no keyed record, and only the daemon that died could write it).
    Absent(String),
    /// Taken and not settled, or anything it cannot read.
    Unclear,
}

/// The result an executor writes, with its entry, in one transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settle {
    Ok(Value),
    Failed(Reason),
    Unknown(Reason),
}

/// What the executor does after looking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Judgement {
    /// Write this result.
    Write(Settle),
    /// Cancel the queued request by a conditional update in the same transaction,
    /// then write [`after_fence`]'s result.
    Fence,
}

/// `failed` needs a fence: "not taken yet" is not enough while another process can
/// still pick the request up.
#[must_use]
pub fn judge(command: Command, probe: Probe, config: &Config) -> Judgement {
    match probe {
        Probe::Happened(v) => Judgement::Write(Settle::Ok(v)),
        Probe::FailedExact(r) => Judgement::Write(Settle::Failed(Reason::Named(r))),
        Probe::Absent(r) => Judgement::Write(Settle::Failed(Reason::Named(r))),
        Probe::NotTaken if command.class() == Class::Model => {
            Judgement::Write(Settle::Failed(Reason::Interrupted))
        }
        Probe::NotTaken if !config.on(Rule::FenceBeforeFailed) => {
            Judgement::Write(Settle::Failed(Reason::Cancelled))
        }
        Probe::NotTaken => Judgement::Fence,
        Probe::Unclear if command.class() == Class::Model => {
            Judgement::Write(Settle::Failed(Reason::Interrupted))
        }
        Probe::Unclear => Judgement::Write(Settle::Unknown(Reason::Unclear)),
    }
}

/// The result after the fence: `failed` only when the conditional cancel changed a row;
/// if a claim won, `unknown`.
#[must_use]
pub fn after_fence(cancelled: bool) -> Settle {
    if cancelled {
        Settle::Failed(Reason::Cancelled)
    } else {
        Settle::Unknown(Reason::Unclear)
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}
