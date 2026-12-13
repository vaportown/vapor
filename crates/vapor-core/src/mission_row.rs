// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One row of the list of missions and sessions: its shape, its state word, its state
//! sentence, and how many things in it wait on the person.
//!
//! Every surface (the daemon's list, the terminal interface, and the app core for the
//! Mac and the phone) shows a mission's state with one word from [`RowState`] and one
//! sentence of at most [`SENTENCE_LIMIT`] characters, and this module is the only place
//! either is computed. It is pure: no store, no clock, no environment, and no locale. The
//! caller passes the mission's records as [`MissionRowInput`] and the time as [`Clock`].
//!
//! The input types are built in memory and serialize for logs and fixtures; none is
//! read back from bytes yet. The slice that reads them adds that, with a catch-all for
//! values it does not know.
//!
//! The sentence repeats only text the caller marks display-safe (see
//! [`DecisionInput::text`], [`Outcome`]). Every word it adds is in one table, [`say`],
//! so wording changes in one place.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use vapor_proto::missions::MissionStatus;
use vapor_proto::{AttentionKind, LandingPhase, TaskRecord, TaskState};

/// The longest state sentence, in characters (Unicode scalar values), as the activity
/// line counts them. Surfaces fit it to their width; this bounds what they receive.
pub const SENTENCE_LIMIT: usize = 80;

/// What a cut sentence ends with.
const CUT_MARK: char = '…';

const DAY_SECS: i128 = 86_400;

// ---------------------------------------------------------------------------
// Input
// ---------------------------------------------------------------------------

/// What one turn of a working session is doing. Nothing reports a phase yet;
/// [`Phase::Other`] is the catch-all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Other,
    Responding,
    Reviewing,
    Retrying,
    Tool,
    Thinking,
    Compacting,
    Switching,
}

impl Phase {
    pub const ALL: [Self; 8] = [
        Self::Thinking,
        Self::Responding,
        Self::Tool,
        Self::Reviewing,
        Self::Compacting,
        Self::Switching,
        Self::Retrying,
        Self::Other,
    ];
}

/// Why a session's turn is stopped. Today's attention kinds map onto five of these (see
/// [`From<AttentionKind>`](#impl-From<AttentionKind>-for-PauseKind)); the rest have no
/// producer yet. [`PauseKind::Other`] is the catch-all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseKind {
    Interrupted,
    Permission,
    Held,
    Lost,
    Lanes,
    Other,
    Question,
    Auth,
    Plan,
    Error,
    Limit,
    Budget,
}

impl PauseKind {
    pub const ALL: [Self; 12] = [
        Self::Permission,
        Self::Question,
        Self::Plan,
        Self::Auth,
        Self::Limit,
        Self::Error,
        Self::Interrupted,
        Self::Budget,
        Self::Lanes,
        Self::Held,
        Self::Lost,
        Self::Other,
    ];

    /// Whether this pause waits on the person. An interrupted turn waits on a prompt the
    /// person may never send, a fuel stop on its mission, lanes on themselves, and a lost
    /// process on its Decision (which, once open, counts on its own); an unknown kind is
    /// not assumed to need anyone.
    #[must_use]
    pub const fn needs_person(self) -> bool {
        matches!(
            self,
            Self::Permission
                | Self::Question
                | Self::Plan
                | Self::Auth
                | Self::Limit
                | Self::Error
                | Self::Held
        )
    }
}

impl From<AttentionKind> for PauseKind {
    fn from(kind: AttentionKind) -> Self {
        match kind {
            AttentionKind::Permission => Self::Permission,
            AttentionKind::Question => Self::Question,
            AttentionKind::Auth => Self::Auth,
            AttentionKind::Limit => Self::Limit,
            AttentionKind::Error => Self::Error,
        }
    }
}

/// A session's activity. [`ChildActivity::Unknown`] (no signal Vapor trusts) is shown
/// as working.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "activity", rename_all = "snake_case")]
pub enum ChildActivity {
    Working {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<Phase>,
    },
    Paused {
        pause: PauseKind,
    },
    Ready,
    Ended,
    Unknown,
}

impl ChildActivity {
    /// The activity a session record of today's wire shows, matching today's session
    /// list: attention on a live session waits on the person; a ready session whose pull
    /// request is still landing (checks running, a check failed, or the merge queued) is
    /// working; an exited or failed one has ended (its [`Outcome::from_task`] tells which).
    #[must_use]
    pub fn from_task(task: &TaskRecord) -> Self {
        match (task.state, task.attention.as_ref()) {
            (TaskState::Exited | TaskState::Failed, _) => Self::Ended,
            (_, Some(attention)) => Self::Paused {
                pause: attention.kind.into(),
            },
            (TaskState::Launching | TaskState::Working | TaskState::Waiting, None) => {
                Self::Working { phase: None }
            }
            (TaskState::Idle, None) if lands(task) => Self::Working { phase: None },
            (TaskState::Idle, None) => Self::Ready,
        }
    }
}

fn lands(task: &TaskRecord) -> bool {
    task.landing().is_some_and(|landing| {
        matches!(
            landing.phase,
            LandingPhase::Checking | LandingPhase::Failed | LandingPhase::Merging
        )
    })
}

/// One session record of the mission whose stay is open. A conversation that was resumed
/// or restarted can have several records; pass the older ones with `retired` set (or
/// leave them out): a retired record never drives the row. A session that moved out, or
/// whose record was removed, is not passed and counts only in
/// [`MissionRowInput::children_ever`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChildInput {
    /// The session's id, as Decisions name it.
    pub session: String,
    #[serde(flatten)]
    pub activity: ChildActivity,
    /// The session's prompt waits for a free slot (a pending dispatch); its activity is
    /// not read.
    #[serde(default)]
    pub queued: bool,
    /// A newer record continues this conversation.
    #[serde(default)]
    pub retired: bool,
}

impl ChildInput {
    /// Started, not ended, and not retired: what "open" means for the row.
    fn open(&self) -> bool {
        !self.retired && !self.queued && self.activity != ChildActivity::Ended
    }

    fn live(&self) -> bool {
        !self.retired
    }

    fn pause(&self) -> Option<PauseKind> {
        match self.activity {
            ChildActivity::Paused { pause } if self.open() => Some(pause),
            _ => None,
        }
    }

    fn working(&self) -> bool {
        self.open()
            && matches!(
                self.activity,
                ChildActivity::Working { .. } | ChildActivity::Unknown
            )
    }

    fn ready(&self) -> bool {
        self.open() && self.activity == ChildActivity::Ready
    }
}

/// A child mission, as its own row shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct ChildMissionInput {
    pub state: RowState,
    pub waiting_on_you: u32,
}

impl ChildMissionInput {
    /// Its count, read as at least one when its word is needs you, so the parent's word
    /// and count agree even when the two disagree in the input.
    fn waiting(self) -> u32 {
        if self.state == RowState::NeedsYou {
            self.waiting_on_you.max(1)
        } else {
            self.waiting_on_you
        }
    }

    /// Something in it is under way: not ended, idle, or waiting for a time.
    fn open(self) -> bool {
        self.state > RowState::Waiting
    }
}

/// A mission's lifecycle status. `Ending` is the state while the mission's children are
/// being stopped before it ends. Today's stored status has no `Ending`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Lifecycle {
    Ending,
    Paused,
    Active,
    Ended,
}

impl From<MissionStatus> for Lifecycle {
    fn from(status: MissionStatus) -> Self {
        match status {
            MissionStatus::Active => Self::Active,
            MissionStatus::Paused => Self::Paused,
            MissionStatus::Ended => Self::Ended,
        }
    }
}

/// Why a mission's own status is `paused`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum PauseReason {
    /// The person paused it.
    #[default]
    Person,
    /// Its fuel budget is spent; it continues at `until_secs` when that is known.
    Fuel {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until_secs: Option<u64>,
    },
    /// Any other reason the mission's kernel paused it.
    Other,
}

/// How an ended row ended. The texts are display-safe: a reason the caller already
/// reduced (as today's request headline is), and the destination's title.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    Finished,
    Failed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The person stopped it.
    Stopped,
    /// Its session moved to the mission titled `to`.
    Moved {
        to: String,
    },
}

impl Outcome {
    /// How a session record of today's wire ended, if it has.
    #[must_use]
    pub fn from_task(task: &TaskRecord) -> Option<Self> {
        match task.state {
            TaskState::Exited => Some(Self::Finished),
            TaskState::Failed => Some(Self::Failed { reason: None }),
            _ => None,
        }
    }
}

/// What a Decision is about.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecordSubject {
    Mission,
    Session { id: String },
}

/// Where a Decision is in its life. Only `open` ones count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionState {
    Withdrawn,
    Expired,
    Other,
    Open,
    Answered,
}

/// The handler stage a Decision has reached. Only `person` counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionStage {
    Rules,
    Program,
    Other,
    Manager,
    Person,
}

/// One Decision about the mission or one of its sessions, of any kind. The row counts
/// it when it is open and has reached the person: the stage decides, never the kind.
/// Until Decisions exist, an open notification of kind `needs_you` is passed as `open`
/// at the `person` stage; passive follow-ups are not passed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DecisionInput {
    pub subject: RecordSubject,
    pub state: DecisionState,
    pub stage: DecisionStage,
    /// Display-safe text, shown when this is the only thing waiting on the person: the
    /// Decision's kind label and subject ("Approve: publish 1.8.1?"), or a headline the
    /// caller already reduced as today's request headline is. Never a raw question,
    /// command, or transcript text. Control and bidirectional format characters are
    /// removed here; nothing else is redacted here.
    pub text: String,
}

impl DecisionInput {
    fn waits_on_person(&self) -> bool {
        self.state == DecisionState::Open && self.stage == DecisionStage::Person
    }
}

/// The next time a rule or a timer of the mission is due, as a window when it has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct NextDue {
    pub at_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_secs: Option<u64>,
}

/// Everything a row is computed from. Times are Unix seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MissionRowInput {
    pub status: Lifecycle,
    /// Read only while `status` is `paused`.
    #[serde(default)]
    pub pause_reason: PauseReason,
    pub kept: bool,
    /// Started from several questions at once.
    #[serde(default)]
    pub group: bool,
    /// The mission's title, or for a mission with no title of its own, its first
    /// session's title.
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The distinct conversations (child names) the mission has ever had, open or closed.
    /// A resume or restart continues a conversation under a new record and is not a
    /// second child.
    pub children_ever: u32,
    #[serde(default)]
    pub child_missions: Vec<ChildMissionInput>,
    #[serde(default)]
    pub children: Vec<ChildInput>,
    /// A rule, program, or manager of the mission is deciding.
    #[serde(default)]
    pub deciding: bool,
    #[serde(default)]
    pub decisions: Vec<DecisionInput>,
    /// Starts the mission planned that wait for a slot under its parallel limit and have
    /// no session record yet.
    #[serde(default)]
    pub starts_waiting: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_due: Option<NextDue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_work_secs: Option<u64>,
    /// The mission's limit on sessions running at once, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel: Option<u32>,
    /// How it ended, shown on an ended row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
}

/// The moment a sentence is written for, and the person's offset from UTC at that
/// moment. Every time in the sentence uses that one offset, so a time across a
/// daylight-saving change is shown an hour off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Clock {
    pub now_secs: u64,
    pub utc_offset_secs: i32,
}

// ---------------------------------------------------------------------------
// Output
// ---------------------------------------------------------------------------

/// Whether a row is drawn as a session or as a mission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    Session,
    Mission,
}

/// The one word a row shows: a closed list of eight, so a reader that meets another
/// word fails instead of guessing. Declared from lowest to highest precedence, so the
/// greater of two states is the one shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowState {
    Ended,
    Idle,
    Waiting,
    Ready,
    Queued,
    Paused,
    Working,
    NeedsYou,
}

impl RowState {
    /// Highest precedence first.
    pub const BY_PRECEDENCE: [Self; 8] = [
        Self::NeedsYou,
        Self::Working,
        Self::Paused,
        Self::Queued,
        Self::Ready,
        Self::Waiting,
        Self::Idle,
        Self::Ended,
    ];

    /// The word as surfaces show it.
    #[must_use]
    pub fn label(self) -> &'static str {
        say_static(Words::State(self))
    }
}

/// A computed row, ready to be sent as it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionRow {
    pub shape: Shape,
    pub state: RowState,
    pub sentence: String,
    /// How many things in the row wait on the person; above 0 exactly when the state is
    /// `needs_you`.
    pub waiting_on_you: u32,
    pub title: String,
    /// Absent on a session-shaped row, which shows no mission name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

// ---------------------------------------------------------------------------
// Computation
// ---------------------------------------------------------------------------

/// The row for `input` at `clock`.
// spec[impl mission.status.one-vocabulary]
// spec[impl mission.status.needs-you-first]
#[must_use]
pub fn row(input: &MissionRowInput, clock: Clock) -> MissionRow {
    let shape = shape(input);
    MissionRow {
        shape,
        state: state(input),
        sentence: sentence(input, clock),
        waiting_on_you: waiting_on_you(input),
        title: clean(&input.title, usize::MAX),
        name: match shape {
            Shape::Session => None,
            Shape::Mission => input.name.clone(),
        },
    }
}

/// A mission that is not kept, has had at most one conversation, and has no child
/// mission is drawn as that session; any other is drawn as a mission. Shape follows
/// history, never state: a mission that lost one of two conversations stays a mission.
#[must_use]
pub fn shape(input: &MissionRowInput) -> Shape {
    if !input.kept && input.children_ever <= 1 && input.child_missions.is_empty() {
        Shape::Session
    } else {
        Shape::Mission
    }
}

/// Whether the row has ended: the mission's status is ended, or a session-shaped row's
/// session has ended and nothing waits to start. Ended absorbs: nothing on an ended row,
/// not even a Decision opened late, makes it need you, as today's session line ignores
/// attention on an ended session.
#[must_use]
pub fn ended(input: &MissionRowInput) -> bool {
    if input.status == Lifecycle::Ended {
        return true;
    }
    // A start still waiting for a slot means the mission has work pending, so a
    // session-shaped row whose session ended is not over: it shows queued, or needs you
    // when something waits on the person.
    let mut live = input.children.iter().filter(|c| c.live()).peekable();
    shape(input) == Shape::Session
        && live.peek().is_some()
        && live.all(|c| !c.queued && c.activity == ChildActivity::Ended)
        && input.starts_waiting == 0
}

/// Decisions that count: open, at the person stage, about the mission or about a live
/// session of it, ended or not (a Decision the kernel opened about a session that ended
/// still waits on the person; those the session asked are withdrawn when it ends).
fn counted_decisions(input: &MissionRowInput) -> impl Iterator<Item = &DecisionInput> {
    input.decisions.iter().filter(|d| {
        d.waits_on_person()
            && match &d.subject {
                RecordSubject::Mission => true,
                RecordSubject::Session { id } => {
                    input.children.iter().any(|c| c.live() && &c.session == id)
                }
            }
    })
}

/// One pause per open session that needs the person and has no counted Decision.
fn uncovered_pauses(input: &MissionRowInput) -> impl Iterator<Item = (&ChildInput, PauseKind)> {
    let mut seen = BTreeSet::new();
    input.children.iter().filter_map(move |c| {
        let pause = c.pause().filter(|p| p.needs_person())?;
        if input.children.len() > 1 && !seen.insert(c.session.as_str()) {
            return None;
        }
        let covered = counted_decisions(input)
            .any(|d| matches!(&d.subject, RecordSubject::Session { id } if *id == c.session));
        (!covered).then_some((c, pause))
    })
}

/// How many things wait on the person: open Decisions at the person stage, sessions
/// paused for the person with no Decision yet, and what child missions count. Zero on
/// an ended row.
#[must_use]
pub fn waiting_on_you(input: &MissionRowInput) -> u32 {
    if ended(input) {
        return 0;
    }
    let own = counted_decisions(input).count() + uncovered_pauses(input).count();
    input
        .child_missions
        .iter()
        .fold(u32::try_from(own).unwrap_or(u32::MAX), |sum, m| {
            sum.saturating_add(m.waiting())
        })
}

fn queued_count(input: &MissionRowInput) -> usize {
    let starts = usize::try_from(input.starts_waiting).unwrap_or(usize::MAX);
    input
        .children
        .iter()
        .filter(|c| c.live() && c.queued)
        .count()
        .saturating_add(starts)
}

/// The row's one word. Ended when the row has ended (see [`ended`]); otherwise needs you
/// whenever something waits on the person. A
/// session-shaped row otherwise shows its session's own activity, which only the
/// mission's end changes. A mission-shaped row takes the highest of: working (a session
/// working, a handler deciding, or the mission ending), paused, queued (only when
/// nothing else is open), ready, and for a kept mission waiting or idle; else ended.
/// Child missions contribute their own state by the same precedence.
#[must_use]
pub fn state(input: &MissionRowInput) -> RowState {
    if ended(input) {
        return RowState::Ended;
    }
    if waiting_on_you(input) > 0 {
        return RowState::NeedsYou;
    }
    match shape(input) {
        Shape::Session => session_state(input),
        Shape::Mission => mission_state(input),
    }
}

fn session_state(input: &MissionRowInput) -> RowState {
    if input.status == Lifecycle::Ended {
        return RowState::Ended;
    }
    let live = || input.children.iter().filter(|c| c.live());
    if live().any(ChildInput::working) {
        RowState::Working
    } else if live().any(|c| c.pause().is_some()) {
        RowState::Paused
    } else if queued_count(input) > 0 {
        RowState::Queued
    } else if live().any(ChildInput::ready) {
        RowState::Ready
    } else if live().any(|c| c.activity == ChildActivity::Ended) {
        RowState::Ended
    } else {
        RowState::Idle
    }
}

fn mission_state(input: &MissionRowInput) -> RowState {
    let own = if input.deciding
        || input.status == Lifecycle::Ending
        || input.children.iter().any(ChildInput::working)
    {
        RowState::Working
    } else if input.status == Lifecycle::Paused
        || input.children.iter().any(|c| c.pause().is_some())
    {
        RowState::Paused
    } else if input.children.iter().any(ChildInput::ready) {
        RowState::Ready
    } else if queued_count(input) > 0 && !input.child_missions.iter().any(|m| m.open()) {
        RowState::Queued
    } else if input.status == Lifecycle::Ended || !input.kept {
        RowState::Ended
    } else if input.next_due.is_some() {
        RowState::Waiting
    } else {
        RowState::Idle
    };
    input
        .child_missions
        .iter()
        .map(|m| m.state)
        .fold(own, RowState::max)
}

/// The row's state sentence: at most [`SENTENCE_LIMIT`] characters, built only from
/// `input` and `clock`, the same every time for the same arguments.
#[must_use]
pub fn sentence(input: &MissionRowInput, clock: Clock) -> String {
    fit(
        &clean(&compose(input, clock), SENTENCE_LIMIT + 1),
        SENTENCE_LIMIT,
    )
}

fn count_where<T>(items: &[T], keep: impl Fn(&T) -> bool) -> usize {
    items.iter().filter(|item| keep(item)).count()
}

fn compose(input: &MissionRowInput, clock: Clock) -> String {
    let shape = shape(input);
    let children = &input.children;
    let missions = &input.child_missions;
    let answered = || {
        let live: Vec<&ChildInput> = children.iter().filter(|c| c.live()).collect();
        let done = count_where(&live, |c| {
            !c.queued && matches!(c.activity, ChildActivity::Ready | ChildActivity::Ended)
        });
        say(Words::Answered {
            done,
            total: live.len(),
        })
    };
    match state(input) {
        RowState::NeedsYou => {
            let head = needs_you_words(input);
            if !input.group {
                return head;
            }
            let progress = answered();
            let room = SENTENCE_LIMIT.saturating_sub(progress.chars().count() + 3);
            let head = fit(&clean(&head, room + 1), room);
            say(Words::WithProgress {
                head: &head,
                progress: &progress,
            })
        }
        RowState::Working => {
            if shape == Shape::Mission && input.status == Lifecycle::Ending {
                return say(Words::Ending(count_where(children, ChildInput::open)));
            }
            if input.group {
                return answered();
            }
            let working: Vec<&ChildInput> = children.iter().filter(|c| c.working()).collect();
            match (shape, working.as_slice()) {
                (Shape::Session, [one, ..]) => match one.activity {
                    ChildActivity::Working { phase: Some(phase) } => say(Words::Phase(phase)),
                    ChildActivity::Unknown => say(Words::NoSignal),
                    _ => say(Words::State(RowState::Working)),
                },
                (Shape::Mission, [_, ..]) => say(Words::SessionsWorking(working.len())),
                _ => match count_where(missions, |m| m.state == RowState::Working) {
                    0 => say(Words::Deciding),
                    n => say(Words::MissionsWorking(n)),
                },
            }
        }
        RowState::Paused => {
            if shape == Shape::Mission && input.status == Lifecycle::Paused {
                return match input.pause_reason {
                    PauseReason::Person | PauseReason::Other => say(Words::State(RowState::Paused)),
                    PauseReason::Fuel { until_secs } => {
                        match until_secs.filter(|t| *t > clock.now_secs) {
                            Some(t) => say(Words::FuelUntil(&until_time(t, clock))),
                            None => say(Words::Fuel),
                        }
                    }
                };
            }
            let pauses: Vec<PauseKind> = children.iter().filter_map(ChildInput::pause).collect();
            match pauses.as_slice() {
                [] => say(Words::MissionsPaused(count_where(missions, |m| {
                    m.state == RowState::Paused
                }))),
                [pause] => say(Words::Pause(*pause)),
                many => say(Words::SessionsPaused(many.len())),
            }
        }
        RowState::Queued => say(Words::Queued {
            queued: queued_count(input),
            limit: match shape {
                Shape::Mission => input.max_parallel,
                Shape::Session => None,
            },
        }),
        RowState::Ready => {
            if input.group {
                return answered();
            }
            let ready = count_where(children, ChildInput::ready);
            match shape {
                Shape::Session => say(Words::State(RowState::Ready)),
                Shape::Mission if ready > 0 => say(Words::SessionsReady(ready)),
                Shape::Mission => say(Words::MissionsReady(count_where(missions, |m| {
                    m.state == RowState::Ready
                }))),
            }
        }
        RowState::Waiting => match input.next_due {
            Some(due) => say(Words::Next(&next_time(due, clock))),
            None => say(Words::State(RowState::Waiting)),
        },
        RowState::Idle => match input.last_work_secs {
            Some(t) => say(Words::LastWork(&ago(t, clock))),
            None => say(Words::NoWork),
        },
        RowState::Ended => match &input.outcome {
            Some(Outcome::Finished) => say(Words::Finished),
            Some(Outcome::Failed { reason: None }) => say(Words::Failed),
            Some(Outcome::Failed {
                reason: Some(reason),
            }) => say(Words::FailedBecause(reason)),
            Some(Outcome::Stopped) => say(Words::Stopped),
            Some(Outcome::Moved { to }) => say(Words::MovedTo(to)),
            None => say(Words::State(RowState::Ended)),
        },
    }
}

/// The needs-you wording: the one thing's text or pause, or how many things.
fn needs_you_words(input: &MissionRowInput) -> String {
    let decisions: Vec<&DecisionInput> = counted_decisions(input).collect();
    let pauses: Vec<PauseKind> = uncovered_pauses(input).map(|(_, p)| p).collect();
    match (
        waiting_on_you(input),
        decisions.as_slice(),
        pauses.as_slice(),
    ) {
        (1, [one], []) => say(Words::NeedsYouOn(&one.text)),
        (1, [], [pause]) => say(Words::Pause(*pause)),
        (1, _, _) => say(Words::State(RowState::NeedsYou)),
        (n, _, _) => say(Words::ThingsNeedYou(n)),
    }
}

/// Invisible format characters display text never carries: bidirectional controls and
/// every other format character. The zero-width joiner and the tag characters are
/// decided by [`clean`] from their neighbours: kept inside an emoji sequence, removed
/// elsewhere.
fn is_hidden_format(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'
            | '\u{200C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
    )
}

const ZWJ: char = '\u{200D}';
const BLACK_FLAG: char = '\u{1F3F4}';
const CANCEL_TAG: char = '\u{E007F}';

/// The most tag letters and digits a subdivision flag may carry.
const MAX_TAG_SPEC: usize = 16;

/// The number of tag characters right after a black flag when they form a well-formed
/// emoji tag sequence: 1 to [`MAX_TAG_SPEC`] tag letters or digits, then the cancel tag.
/// Zero otherwise, and then every tag character of the run is removed.
fn tag_sequence_len(after_flag: impl Iterator<Item = char>) -> usize {
    for (spec, ch) in after_flag.take(MAX_TAG_SPEC + 1).enumerate() {
        if ch == CANCEL_TAG {
            return if spec > 0 { spec + 1 } else { 0 };
        }
        let letter_or_digit =
            ('\u{E0030}'..='\u{E0039}').contains(&ch) || ('\u{E0061}'..='\u{E007A}').contains(&ch);
        if !letter_or_digit {
            return 0;
        }
    }
    0
}

fn tag(ch: char) -> bool {
    ('\u{E0020}'..='\u{E007F}').contains(&ch)
}

/// A character an emoji sequence is built from: pictographs, symbols and arrows, the
/// emoji variation selector, and skin-tone modifiers.
fn emoji_part(ch: char) -> bool {
    matches!(
        ch,
        '\u{2190}'..='\u{2BFF}' | '\u{1F000}'..='\u{1FAFF}' | '\u{FE0F}'
    )
}

/// Control and hidden format characters are removed, runs of white space become one
/// space, and the ends are trimmed. A joiner is kept only between two parts of an emoji
/// sequence, and tag characters only in a well-formed emoji tag sequence (see
/// [`tag_sequence_len`]); any other tag character, which is invisible and can spell
/// hidden text, is removed. Stops reading once past `max` characters, looking at most
/// [`MAX_TAG_SPEC`] + 1 characters ahead of a black flag.
fn clean(text: &str, max: usize) -> String {
    let mut out = String::with_capacity(text.len().min(4 * SENTENCE_LIMIT + 4));
    let mut count = 0_usize;
    let mut space = false;
    let mut last: Option<char> = None;
    // Tag characters still to keep: the rest of a well-formed tag sequence.
    let mut tags_left = 0_usize;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == BLACK_FLAG {
            tags_left = tag_sequence_len(chars.clone());
        }
        let keep = if ch == ZWJ {
            last.is_some_and(emoji_part) && chars.peek().copied().is_some_and(emoji_part)
        } else if tag(ch) {
            let kept = tags_left > 0;
            tags_left = tags_left.saturating_sub(1);
            kept
        } else {
            if ch != BLACK_FLAG {
                tags_left = 0;
            }
            !is_hidden_format(ch)
        };
        if !keep {
            continue;
        }
        if ch.is_whitespace() || ch.is_control() {
            space = count > 0;
            continue;
        }
        if space {
            out.push(' ');
            count += 1;
            space = false;
        }
        out.push(ch);
        count += 1;
        last = Some(ch);
        if count > max {
            break;
        }
    }
    out
}

/// A character that attaches to the one before it: a combining mark of the common
/// blocks, a variation selector, an emoji skin-tone modifier, or a joiner. Marks of
/// other scripts are not recognized (this crate carries no Unicode tables), so a cut can
/// still fall before one of those.
fn attaches(ch: char) -> bool {
    matches!(
        ch,
        '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FE20}'..='\u{FE2F}'
            | '\u{1F3FB}'..='\u{1F3FF}'
            | '\u{E0100}'..='\u{E01EF}'
            | '\u{E0020}'..='\u{E007F}'
            | '\u{200D}'
    )
}

fn regional_indicator(ch: char) -> bool {
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&ch)
}

/// Cuts `text` to `limit` characters, ending a cut one with `…`. The cut
/// backs off so it never leaves a joiner at the end, never separates a character from a
/// mark or tag that attaches to it, and never splits a flag's pair of regional
/// indicators.
fn fit(text: &str, limit: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= limit {
        return text.to_owned();
    }
    let mut keep = limit.saturating_sub(1);
    loop {
        if keep == 0 {
            break;
        }
        let last = chars[keep - 1];
        let next = chars[keep];
        let split_flag = regional_indicator(last)
            && regional_indicator(next)
            && chars[..keep]
                .iter()
                .rev()
                .take_while(|c| regional_indicator(**c))
                .count()
                % 2
                == 1;
        if attaches(next) || last == ZWJ || split_flag {
            keep -= 1;
        } else {
            break;
        }
    }
    let mut out: String = chars[..keep].iter().collect();
    out.truncate(out.trim_end().len());
    out.push(CUT_MARK);
    out
}

// ---------------------------------------------------------------------------
// Time words
// ---------------------------------------------------------------------------

/// A local time as days since 1970-01-01 and seconds into that day.
fn local(secs: u64, clock: Clock) -> (i128, i128) {
    let t = i128::from(secs) + i128::from(clock.utc_offset_secs);
    (t.div_euclid(DAY_SECS), t.rem_euclid(DAY_SECS))
}

fn hh_mm(secs_of_day: i128) -> String {
    format!(
        "{:02}:{:02}",
        secs_of_day / 3_600,
        (secs_of_day % 3_600) / 60
    )
}

/// "tonight", "today", "tomorrow", a weekday, or a date, for a time after now.
fn day_word(secs: u64, clock: Clock) -> String {
    let (day, of_day) = local(secs, clock);
    let (today, now_of_day) = local(clock.now_secs, clock);
    let night = |s: i128| !(6 * 3_600..18 * 3_600).contains(&s);
    match day - today {
        0 if night(of_day) => say(Words::Tonight),
        0 => say(Words::Today),
        1 if of_day < 6 * 3_600 && now_of_day >= 6 * 3_600 => say(Words::Tonight),
        1 => say(Words::Tomorrow),
        2..=6 => say_static(Words::Weekday(weekday(day))).to_owned(),
        _ => {
            let (month, date) = month_day(day);
            say(Words::Date { month, date })
        }
    }
}

fn day_time(secs: u64, clock: Clock) -> String {
    say(Words::DayTime {
        day: &day_word(secs, clock),
        time: &hh_mm(local(secs, clock).1),
    })
}

/// When a fuel stop ends: the bare time within a day, a day word with it beyond.
fn until_time(secs: u64, clock: Clock) -> String {
    if i128::from(secs) - i128::from(clock.now_secs) < DAY_SECS {
        hh_mm(local(secs, clock).1)
    } else {
        day_time(secs, clock)
    }
}

fn next_time(due: NextDue, clock: Clock) -> String {
    let end = due.until_secs.filter(|end| *end > due.at_secs);
    if due.at_secs <= clock.now_secs {
        return match end.filter(|end| *end > clock.now_secs) {
            Some(end) => say(Words::DueUntil(&hh_mm(local(end, clock).1))),
            None => say(Words::Due),
        };
    }
    let start = day_time(due.at_secs, clock);
    match end {
        Some(end) if i128::from(end) - i128::from(due.at_secs) < DAY_SECS => say(Words::Window {
            start: &start,
            end: &hh_mm(local(end, clock).1),
        }),
        Some(end) => say(Words::WindowLong {
            start: &start,
            end: &day_time(end, clock),
        }),
        None => start,
    }
}

fn ago(secs: u64, clock: Clock) -> String {
    let elapsed = i128::from(clock.now_secs) - i128::from(secs);
    let days = local(clock.now_secs, clock).0 - local(secs, clock).0;
    let n = |v: i128| usize::try_from(v).unwrap_or(usize::MAX);
    if elapsed < 60 {
        say(Words::UnderAMinute)
    } else if elapsed < 3_600 {
        say(Words::MinutesAgo(n(elapsed / 60)))
    } else if days <= 0 {
        say(Words::HoursAgo(n(elapsed / 3_600)))
    } else if days == 1 {
        say(Words::Yesterday)
    } else {
        say(Words::DaysAgo(n(days)))
    }
}

/// 0 is Monday. 1970-01-01 was a Thursday.
fn weekday(day: i128) -> usize {
    usize::try_from((day + 3).rem_euclid(7)).unwrap_or(0)
}

/// Month (0 is January) and day of the month of a day count, by the civil calendar.
fn month_day(day: i128) -> (usize, u32) {
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let date = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 2 } else { mp - 10 };
    (
        usize::try_from(month).unwrap_or(0),
        u32::try_from(date).unwrap_or(1),
    )
}

// ---------------------------------------------------------------------------
// Wording: every word a row shows, in one place
// ---------------------------------------------------------------------------

enum Words<'a> {
    WindowLong { start: &'a str, end: &'a str },
    Due,
    NeedsYouOn(&'a str),
    UnderAMinute,
    Stopped,
    NoWork,
    NoSignal,
    State(RowState),
    Answered { done: usize, total: usize },
    MissionsPaused(usize),
    Tomorrow,
    Yesterday,
    DayTime { day: &'a str, time: &'a str },
    Ending(usize),
    Window { start: &'a str, end: &'a str },
    DaysAgo(usize),
    Next(&'a str),
    MinutesAgo(usize),
    Pause(PauseKind),
    Date { month: usize, date: u32 },
    Phase(Phase),
    Deciding,
    Weekday(usize),
    Failed,
    MovedTo(&'a str),
    Tonight,
    SessionsWorking(usize),
    MissionsReady(usize),
    SessionsPaused(usize),
    ThingsNeedYou(u32),
    DueUntil(&'a str),
    FailedBecause(&'a str),
    Finished,
    LastWork(&'a str),
    Fuel,
    SessionsReady(usize),
    WithProgress { head: &'a str, progress: &'a str },
    MissionsWorking(usize),
    HoursAgo(usize),
    Queued { queued: usize, limit: Option<u32> },
    Today,
    FuelUntil(&'a str),
}

const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

fn sessions(n: usize) -> String {
    plural(n, "session", "sessions")
}

fn missions(n: usize) -> String {
    plural(n, "mission", "missions")
}

/// The fixed words.
fn say_static(words: Words<'_>) -> &'static str {
    match words {
        Words::State(RowState::NeedsYou) => "Needs you",
        Words::State(RowState::Working) => "Working",
        Words::State(RowState::Paused) => "Paused",
        Words::State(RowState::Queued) => "Queued",
        Words::State(RowState::Ready) => "Ready",
        Words::State(RowState::Waiting) => "Waiting",
        Words::State(RowState::Idle) => "Idle",
        Words::State(RowState::Ended) => "Ended",
        Words::Phase(Phase::Thinking) => "Thinking",
        Words::Phase(Phase::Responding) => "Responding",
        Words::Phase(Phase::Tool) => "Running a tool",
        Words::Phase(Phase::Reviewing) => "Reviewing a request",
        Words::Phase(Phase::Compacting) => "Compacting",
        Words::Phase(Phase::Switching) => "Switching harness",
        Words::Phase(Phase::Retrying) => "Retrying",
        Words::Phase(Phase::Other) => "Working",
        Words::Pause(PauseKind::Permission) => "Needs approval",
        Words::Pause(PauseKind::Question) => "Asked you",
        Words::Pause(PauseKind::Plan) => "Plan to approve",
        Words::Pause(PauseKind::Auth) => "Sign-in needed",
        Words::Pause(PauseKind::Limit) => "Usage limit",
        Words::Pause(PauseKind::Error) => "Stopped on an error",
        Words::Pause(PauseKind::Interrupted) => "Interrupted",
        Words::Pause(PauseKind::Budget) => "Out of fuel for this mission",
        Words::Pause(PauseKind::Lanes) => "Waiting on its agents",
        Words::Pause(PauseKind::Held) => "Held by Vapor",
        Words::Pause(PauseKind::Lost) => "Lost contact",
        Words::Pause(PauseKind::Other) => "Paused",
        Words::NoSignal => "No recent signal",
        Words::Deciding => "Deciding the next step",
        Words::Fuel => "Paused for fuel",
        Words::Finished => "Finished",
        Words::Failed => "Failed",
        Words::Stopped => "Stopped by you",
        Words::Due => "due",
        Words::NoWork => "No work yet",
        Words::UnderAMinute => "under a minute ago",
        Words::Yesterday => "yesterday",
        Words::Tonight => "tonight",
        Words::Today => "today",
        Words::Tomorrow => "tomorrow",
        Words::Weekday(day) => WEEKDAYS.get(day).copied().unwrap_or("Mon"),
        _ => "",
    }
}

/// Every sentence a row can show.
fn say(words: Words<'_>) -> String {
    match words {
        Words::NeedsYouOn(text) if clean(text, 1).is_empty() => {
            say_static(Words::State(RowState::NeedsYou)).to_owned()
        }
        Words::NeedsYouOn(text) => format!("Needs you: {text}"),
        Words::ThingsNeedYou(n) => format!("{n} need you"),
        Words::SessionsWorking(n) => format!("{} working", sessions(n)),
        Words::MissionsWorking(n) => format!("{} working", missions(n)),
        Words::SessionsPaused(n) => format!("{} paused", sessions(n)),
        Words::MissionsPaused(n) => format!("{} paused", missions(n)),
        Words::SessionsReady(n) => format!("{} ready", sessions(n)),
        Words::MissionsReady(n) => format!("{} ready", missions(n)),
        Words::Answered { done, total } => format!("{done} of {total} answered"),
        Words::WithProgress { head, progress } => format!("{head} \u{b7} {progress}"),
        Words::Queued { queued, limit } => {
            let head = if queued <= 1 {
                "Queued for a free slot".to_owned()
            } else {
                format!("{queued} queued for a free slot")
            };
            match limit {
                Some(limit) => format!("{head} (limit {limit})"),
                None => head,
            }
        }
        Words::Ending(0) => "Ending".to_owned(),
        Words::Ending(n) => format!("Ending: stopping {}", sessions(n)),
        Words::FuelUntil(time) => format!("Paused for fuel until {time}"),
        Words::FailedBecause(reason) if clean(reason, 1).is_empty() => {
            say_static(Words::Failed).to_owned()
        }
        Words::FailedBecause(reason) => format!("Failed: {reason}"),
        Words::MovedTo(title) => format!("Moved to {title}"),
        Words::Next(when) => format!("Next: {when}"),
        Words::DueUntil(end) => format!("due until {end}"),
        Words::Window { start, end } => format!("{start}\u{2013}{end}"),
        Words::WindowLong { start, end } => format!("{start} to {end}"),
        Words::DayTime { day, time } => format!("{day} {time}"),
        Words::LastWork(when) => format!("Last work {when}"),
        Words::MinutesAgo(n) => format!("{} ago", plural(n, "minute", "minutes")),
        Words::HoursAgo(n) => format!("{} ago", plural(n, "hour", "hours")),
        Words::DaysAgo(n) => format!("{n} days ago"),
        Words::Date { month, date } => {
            format!("{} {date}", MONTHS.get(month).copied().unwrap_or("Jan"))
        }
        fixed => say_static(fixed).to_owned(),
    }
}

#[cfg(test)]
#[path = "mission_row_tests.rs"]
mod tests;
