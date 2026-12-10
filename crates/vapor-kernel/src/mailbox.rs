// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The mailbox: one ordered inbox per mission. Every reason for a mission to act is
//! an entry before anything acts on it. An entry's key names one occurrence, so a
//! repeated delivery of the same occurrence changes nothing and a new occurrence is
//! never taken for a repeat.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::{ChildName, ChildRef, DecisionId, EffectKey, MissionId};
use crate::{Config, Rule};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lane {
    Control,
    Normal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Effect,
    Decision,
    Timer,
    Root,
    Kernel,
    Log,
    Child,
    Person,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryState {
    Done,
    Pending,
    Held,
    Dropped,
}

/// A change to a child, with what makes it one occurrence: the generation for what
/// happens once per generation, the log sequence for what can repeat within one, and
/// the due time for kernel timers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChildChange {
    Lost { generation: u32 },
    Stalled { due: u64 },
    Paused { log_seq: u64, generation: u32 },
    Exited { generation: u32 },
    Deadline { due: u64 },
    Started { generation: u32 },
    Resumed { log_seq: u64, generation: u32 },
}

impl ChildChange {
    fn word(&self) -> &'static str {
        match self {
            Self::Started { .. } => "started",
            Self::Lost { .. } => "lost",
            Self::Exited { .. } => "exited",
            Self::Paused { .. } => "paused",
            Self::Resumed { .. } => "resumed",
            Self::Stalled { .. } => "stalled",
            Self::Deadline { .. } => "deadline",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectResult {
    Ok,
    ManagerAnswered,
    Unknown,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionEvent {
    Asked,
    Answered,
    Expired,
}

/// Person commands on the control lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Control {
    Ending,
    Reopened,
    Paused,
    Resumed,
    GrantsChanged,
    DefinitionMoved,
}

/// Who an entry is from, set when it is admitted from the path it arrived by and
/// never from its content: the person's own token from outside a session, the
/// terminal interface, or the signed-in apps give the person; a session's token
/// gives that session; a client's own token gives that client; the router and the
/// child, timer, effect, and Decision paths give the router; a global rule's message
/// gives that rule of root's. It has no `Deserialize`, so no body or stored text
/// becomes one, and only [`Admission`] (the admitting code's handle) and the kernel
/// construct it. The kernel's own issuer, for its retries and ends, has no public
/// constructor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Issuer(IssuerKind);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IssuerKind {
    Session(ChildRef),
    Kernel,
    RootRule(String),
    Person,
    /// A client program, by its own token, outside any wrapped session (inside one,
    /// a client acts as that session).
    Client(String),
    /// The router and the child, timer, effect, and Decision paths. They deliver
    /// what happened, never a command or a control entry.
    Router,
}

impl Issuer {
    pub(crate) fn kernel() -> Self {
        Self(IssuerKind::Kernel)
    }

    pub(crate) fn person() -> Self {
        Self(IssuerKind::Person)
    }

    #[must_use]
    pub fn kind(&self) -> &IssuerKind {
        &self.0
    }

    /// The issuer's part of a request key: its kind, then, for a kind with a name,
    /// the name's length in bytes and the name (`person`, `kernel`, `router`,
    /// `session:<len>:<child ref>`, `client:<len>:<name>`, `root_rule:<len>:<rule>`).
    /// The kind words differ and the length fixes where the name ends, so no two
    /// issuers share a part and no part is a prefix of another followed by `/`.
    #[must_use]
    pub fn key_part(&self) -> String {
        let named = |kind: &str, name: &str| format!("{kind}:{}:{name}", name.len());
        match &self.0 {
            IssuerKind::Person => "person".to_owned(),
            IssuerKind::Kernel => "kernel".to_owned(),
            IssuerKind::Router => "router".to_owned(),
            IssuerKind::Session(s) => named("session", &s.to_string()),
            IssuerKind::Client(c) => named("client", c),
            IssuerKind::RootRule(r) => named("root_rule", r),
        }
    }

    /// The authority a `command` from this issuer carries.
    #[must_use]
    pub fn origin(&self) -> crate::effects::Origin {
        use crate::effects::Origin;
        match &self.0 {
            IssuerKind::Person => Origin::Person,
            IssuerKind::Session(s) => Origin::Session(s.clone()),
            IssuerKind::Kernel | IssuerKind::Router => Origin::Kernel,
            IssuerKind::RootRule(r) => Origin::RootRule(r.clone()),
            IssuerKind::Client(c) => Origin::Client(c.clone()),
        }
    }
}

/// The admitting code's handle: the daemon's routes hold one and make an [`Issuer`]
/// from the path a request came by. A step's handlers never receive one.
///
/// ```compile_fail
/// use vapor_kernel::mailbox::Admission;
/// let _person = Admission::for_admitting_code().person();
/// ```
#[derive(Debug)]
pub struct Admission(());

impl Admission {
    /// For the code that admits arrivals, once, at start-up.
    #[must_use]
    #[cfg(test)]
    pub(crate) fn for_admitting_code() -> Self {
        Self(())
    }

    /// A synthetic admission context for the dedicated deterministic simulator.
    #[cfg(feature = "simulation")]
    #[must_use]
    pub fn for_simulation() -> Self {
        Self(())
    }

    #[must_use]
    pub fn person(&self) -> Issuer {
        Issuer(IssuerKind::Person)
    }

    #[must_use]
    pub fn session(&self, session: ChildRef) -> Issuer {
        Issuer(IssuerKind::Session(session))
    }

    #[must_use]
    pub fn root_rule(&self, rule: &str) -> Issuer {
        Issuer(IssuerKind::RootRule(rule.to_owned()))
    }

    /// The router and the child, timer, effect, and Decision paths: logged events,
    /// child changes and moves, timers, results, Decision events, and the kernel's
    /// own bookkeeping entries; never a command, a control entry, or a message.
    #[must_use]
    pub fn router(&self) -> Issuer {
        Issuer(IssuerKind::Router)
    }

    /// A client program's own token (`client/<name>`).
    #[must_use]
    pub fn client(&self, name: &str) -> Issuer {
        Issuer(IssuerKind::Client(name.to_owned()))
    }
}

/// One occurrence, which fixes an entry's key, kind, lane, and source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Occurrence {
    /// A logged event within the mission's scope, by its log sequence.
    Log {
        seq: u64,
        kind: String,
    },
    Child {
        name: ChildName,
        change: ChildChange,
    },
    /// `child.joined` or `child.left`, by the `mission.moved` event's sequence.
    Moved {
        seq: u64,
        joined: bool,
    },
    Timer {
        key: String,
        due: u64,
    },
    Decision {
        id: DecisionId,
        event: DecisionEvent,
    },
    Effect {
        key: EffectKey,
        result: EffectResult,
    },
    Control {
        request: String,
        command: Control,
    },
    /// Any effect command sent to the mission; it carries its entry's issuer's
    /// authority.
    Command {
        request: String,
    },
    Message {
        firing: String,
    },
    Started,
    Idle {
        step: u64,
    },
    Overflow {
        kind: String,
        first_seq: u64,
    },
}

impl Occurrence {
    /// The entry key, unique per mission.
    #[must_use]
    pub fn key(&self, config: &Config) -> String {
        match self {
            Self::Log { seq, .. } => format!("log/{seq}"),
            Self::Child { name, change } => {
                let word = change.word();
                match change {
                    ChildChange::Started { generation }
                    | ChildChange::Lost { generation }
                    | ChildChange::Exited { generation } => {
                        format!("child/{name}/{word}/g{generation}")
                    }
                    ChildChange::Paused {
                        log_seq,
                        generation,
                    }
                    | ChildChange::Resumed {
                        log_seq,
                        generation,
                    } => {
                        if config.on(Rule::RepeatableKeysBySequence) {
                            format!("child/{name}/{word}/log/{log_seq}")
                        } else {
                            format!("child/{name}/{word}/g{generation}")
                        }
                    }
                    ChildChange::Stalled { due } | ChildChange::Deadline { due } => {
                        format!("child/{name}/{word}/t{due}")
                    }
                }
            }
            Self::Moved { seq, .. } => format!("move/{seq}"),
            Self::Timer { key, due } => format!("timer/{key}/{due}"),
            Self::Decision { id, event } => format!("decision/{id}/{}", decision_word(*event)),
            Self::Effect { key, result } => format!("fx/{key}/{}", result_word(*result)),
            Self::Control { request, .. } | Self::Command { request } => format!("req/{request}"),
            Self::Message { firing } => format!("root/{firing}"),
            Self::Started => "kernel/started".to_owned(),
            Self::Idle { step } => format!("kernel/idle/{step}"),
            Self::Overflow { kind, first_seq } => format!("kernel/overflow/{kind}/{first_seq}"),
        }
    }

    /// The entry kind a rule's `on` names.
    #[must_use]
    pub fn kind(&self) -> String {
        match self {
            Self::Log { kind, .. } => kind.clone(),
            Self::Child { change, .. } => format!("child.{}", change.word()),
            Self::Moved { joined: true, .. } => "child.joined".to_owned(),
            Self::Moved { joined: false, .. } => "child.left".to_owned(),
            Self::Timer { .. } => "timer.fired".to_owned(),
            Self::Decision { event, .. } => format!("decision.{}", decision_word(*event)),
            Self::Effect {
                result: EffectResult::ManagerAnswered,
                ..
            } => "manager.answered".to_owned(),
            Self::Effect { result, .. } => format!("effect.{}", result_word(*result)),
            Self::Control { command, .. } => match command {
                Control::Paused => "mission.paused",
                Control::Resumed => "mission.resumed",
                Control::Ending => "mission.ending",
                Control::DefinitionMoved => "definition.moved",
                Control::GrantsChanged => "grants.changed",
                Control::Reopened => "mission.reopened",
            }
            .to_owned(),
            Self::Command { .. } => "command".to_owned(),
            Self::Message { .. } => "message".to_owned(),
            Self::Started => "mission.started".to_owned(),
            Self::Idle { .. } => "children.idle".to_owned(),
            Self::Overflow { .. } => "mailbox.overflow".to_owned(),
        }
    }

    #[must_use]
    pub fn lane(&self) -> Lane {
        if matches!(self, Self::Control { .. }) {
            Lane::Control
        } else {
            Lane::Normal
        }
    }

    #[must_use]
    pub fn source(&self) -> Source {
        match self {
            Self::Log { .. } => Source::Log,
            Self::Child { .. } | Self::Moved { .. } => Source::Child,
            Self::Timer { .. } => Source::Timer,
            Self::Decision { .. } => Source::Decision,
            Self::Effect { .. } => Source::Effect,
            Self::Control { .. } | Self::Command { .. } => Source::Person,
            Self::Message { .. } => Source::Root,
            Self::Started | Self::Idle { .. } | Self::Overflow { .. } => Source::Kernel,
        }
    }
}

fn decision_word(event: DecisionEvent) -> &'static str {
    match event {
        DecisionEvent::Asked => "asked",
        DecisionEvent::Answered => "answered",
        DecisionEvent::Expired => "expired",
    }
}

fn result_word(result: EffectResult) -> &'static str {
    match result {
        EffectResult::Ok => "ok",
        EffectResult::Failed => "failed",
        EffectResult::Unknown => "unknown",
        EffectResult::ManagerAnswered => "answered",
    }
}

/// Kernel entry kinds and logged event types never mix: a logged event whose type is
/// a kernel family is never delivered.
pub const RESERVED_FAMILIES: [&str; 8] = [
    "decision.",
    "child.",
    "effect.",
    "timer.",
    "mailbox.",
    "manager.",
    "command",
    "message",
];

/// Pending plus held `normal` entries per mission; past it, occurrences fold into one
/// overflow entry per kind.
pub const MAX_NORMAL: usize = 256;
/// Pending `control` entries per mission; past it, the person's command is refused.
pub const MAX_CONTROL: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub seq: u64,
    pub issuer: Issuer,
    pub ready: u64,
    pub mission: MissionId,
    pub lane: Lane,
    pub key: String,
    pub kind: String,
    pub source: Source,
    pub log_seq: Option<u64>,
    pub subject: String,
    pub body: Value,
    pub occurrence: Occurrence,
    /// The coalescing key of a state event or a held rule match.
    pub coalesce: Option<String>,
    pub count: u64,
    pub first_at: u64,
    pub last_at: u64,
    pub state: EntryState,
    pub held_by: Option<ChildName>,
    /// Aborted step attempts on this entry.
    pub attempts: u32,
    pub step: Option<u64>,
    pub reason: Option<String>,
}

/// What arrives, before it is an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arrival {
    pub mission: MissionId,
    pub issuer: Issuer,
    pub occurrence: Occurrence,
    pub subject: String,
    pub body: Value,
    pub at: u64,
    /// Coalesce with a pending entry of the same kind and subject (a state event).
    pub coalesce_state: bool,
    /// Hold behind a running child that a rule with overlap `coalesce` started.
    pub hold: Option<(String, ChildName)>,
}

/// What accepting an arrival did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Accepted {
    New(u64),
    /// The same occurrence again: nothing changed.
    Duplicate,
    /// Folded into a pending entry, whose count rose.
    Coalesced(u64),
    /// Folded into the mission's overflow entry for this kind.
    Overflow(u64),
    /// Refused: too many control entries are waiting.
    ControlFull,
    /// Dropped on arrival, with a reason (the mission has ended).
    Dropped(u64),
    /// No such mission.
    NoMission,
    /// A `command` refused at admission, with its reason: an unknown name or
    /// version, a command outside its issuer's column, or one not built yet.
    Refused(crate::effects::Reason),
}
