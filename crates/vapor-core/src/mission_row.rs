//! One row of the list of missions and sessions: its shape, its state word, its state
//! sentence, and its needs-you count.
//!
//! Every surface (the daemon's list, the terminal interface, and the app core for the
//! Mac and the phone) shows a mission's state with one word from [`RowState`] and one
//! sentence of at most [`SENTENCE_LIMIT`] characters, and this module is the only place
//! either is computed. It is pure: no store, no clock, no environment, and no locale. The
//! caller passes the mission's records as [`MissionRowInput`] and the time as [`Clock`].
//!
//! Every word the sentence can contain is in one table, [`say`], so wording changes in
//! one place.

use serde::{Deserialize, Serialize};
use vapor_proto::missions::MissionStatus;
use vapor_proto::{AttentionKind, TaskState};

/// The longest state sentence, in characters (Unicode scalar values), as the activity
/// line counts them. Surfaces fit it to their width; this bounds what they receive.
pub const SENTENCE_LIMIT: usize = 80;

/// What a cut sentence ends with.
const CUT_MARK: char = '…';

const DAY_SECS: i128 = 86_400;

// ---------------------------------------------------------------------------
// Input
// ---------------------------------------------------------------------------

/// What one turn of a working session is doing. Nothing reports a phase yet; a value this
/// build does not know reads as [`Phase::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Thinking,
    Responding,
    Tool,
    Reviewing,
    Compacting,
    Switching,
    Retrying,
    #[serde(other)]
    Other,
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

/// Why a session's turn is stopped. Today's attention kinds map onto the first six (see
/// [`From<AttentionKind>`](#impl-From<AttentionKind>-for-PauseKind)); the rest have no
/// producer yet. A kind this build does not know reads as [`PauseKind::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseKind {
    Permission,
    Question,
    Plan,
    Auth,
    Limit,
    Error,
    Interrupted,
    Budget,
    Lanes,
    Held,
    Lost,
    #[serde(other)]
    Other,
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
    /// person may never send, a fuel stop on its mission, agents and lanes on themselves,
    /// and a lost process on nothing; an unknown kind is not assumed to need anyone (its
    /// needs-you record, if one was opened, raises the row on its own).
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

/// A session's activity. An activity this build does not know reads as
/// [`ChildActivity::Unknown`], which is shown as working.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "activity", rename_all = "snake_case")]
pub enum ChildActivity {
    Working {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<Phase>,
    },
    Paused {
        kind: PauseKind,
    },
    Ready,
    Ended,
    #[serde(other)]
    Unknown,
}

impl ChildActivity {
    /// The activity a session record of today's wire shows: its state, and its attention
    /// while it waits on a person. Attention on an ended session is ignored, as the
    /// session list does.
    #[must_use]
    pub fn from_task(state: TaskState, attention: Option<AttentionKind>) -> Self {
        match (state, attention) {
            (TaskState::Exited | TaskState::Failed, _) => Self::Ended,
            (_, Some(kind)) => Self::Paused { kind: kind.into() },
            (TaskState::Launching | TaskState::Working | TaskState::Waiting, None) => {
                Self::Working { phase: None }
            }
            (TaskState::Idle, None) => Self::Ready,
        }
    }
}

/// One session record whose stay in the mission is open. A conversation that was resumed
/// or restarted can have several records, each passed here; a session that moved out,
/// or whose record was removed, is not passed and counts only in
/// [`MissionRowInput::children_ever`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildInput {
    /// The session's id, as needs-you records name it.
    pub session: String,
    #[serde(flatten)]
    pub activity: ChildActivity,
    /// The session's prompt waits for a free slot (a pending dispatch); its activity is
    /// not read.
    #[serde(default)]
    pub queued: bool,
}

impl ChildInput {
    /// Started and not ended: what "open" means for the row.
    fn open(&self) -> bool {
        !self.queued && self.activity != ChildActivity::Ended
    }
}

/// A mission's lifecycle status. `Ending` is the state while the mission's children are
/// being stopped before it ends. Today's stored status has no `Ending`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lifecycle {
    Active,
    Paused,
    Ending,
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

/// Why a mission's own status is `paused`. A reason this build does not know reads as
/// [`PauseReason::Other`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
    #[serde(other)]
    Other,
}

/// What a needs-you record is about.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecordSubject {
    Mission,
    Session { id: String },
}

/// Where a Decision is in its life. Only `open` ones count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionState {
    Open,
    Answered,
    Expired,
    Withdrawn,
    #[serde(other)]
    Other,
}

/// The handler stage a Decision has reached. Only `person` counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionStage {
    Rules,
    Program,
    Manager,
    Person,
    #[serde(other)]
    Other,
}

/// One Decision about the mission or one of its sessions, of any kind. The row counts
/// it when it is open and has reached the person: the stage decides, never the kind.
/// Until Decisions exist, an open notification of kind `needs_you` is passed as
/// `open` at the `person` stage; passive follow-ups are not passed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionInput {
    pub subject: RecordSubject,
    pub state: DecisionState,
    pub stage: DecisionStage,
    /// Its short text ("publish 1.8.1?"); shown when it is the only one counted.
    pub text: String,
}

impl DecisionInput {
    fn waits_on_person(&self) -> bool {
        self.state == DecisionState::Open && self.stage == DecisionStage::Person
    }
}

/// The next time a rule or a timer of the mission is due, as a window when it has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NextDue {
    pub at_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_secs: Option<u64>,
}

/// Everything a row is computed from. Times are Unix seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    pub child_missions: u32,
    #[serde(default)]
    pub children: Vec<ChildInput>,
    /// A rule, program, or manager of the mission is deciding.
    #[serde(default)]
    pub deciding: bool,
    #[serde(default)]
    pub decisions: Vec<DecisionInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_due: Option<NextDue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_work_secs: Option<u64>,
    /// Starts the mission planned that wait for a slot under its parallel limit and have
    /// no session record yet.
    #[serde(default)]
    pub starts_waiting: u32,
    /// The mission's limit on sessions running at once, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel: Option<u32>,
}

/// The moment a sentence is written for, and the person's offset from UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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

/// The one word a row shows. Declared from lowest to highest precedence, so the greater
/// of two states is the one shown.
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
    pub needs_you: u32,
    pub title: String,
    /// Absent on a session-shaped row, which shows no mission name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

// ---------------------------------------------------------------------------
// Computation
// ---------------------------------------------------------------------------

/// The row for `input` at `clock`.
// spec[verify mission.status.needs-you-first]
#[must_use]
pub fn row(input: &MissionRowInput, clock: Clock) -> MissionRow {
    let shape = shape(input);
    MissionRow {
        shape,
        state: state(input),
        sentence: sentence(input, clock),
        needs_you: needs_you(input),
        title: input.title.clone(),
        name: match shape {
            Shape::Session => None,
            Shape::Mission => input.name.clone(),
        },
    }
}

/// An ephemeral mission that has had one session and has no child mission is drawn as
/// that session; any other is drawn as a mission. Shape follows history, never state: a
/// mission that lost one of two sessions stays a mission.
#[must_use]
pub fn shape(input: &MissionRowInput) -> Shape {
    if !input.kept && input.children_ever <= 1 && input.child_missions == 0 {
        Shape::Session
    } else {
        Shape::Mission
    }
}

/// The open Decisions that reached the person, about the mission or about a session
/// whose stay is open in it. A Decision about a session that left the mission, one still
/// at an earlier stage, and one answered, expired, or withdrawn are not counted.
#[must_use]
pub fn needs_you(input: &MissionRowInput) -> u32 {
    u32::try_from(counted_records(input).count()).unwrap_or(u32::MAX)
}

fn counted_records(input: &MissionRowInput) -> impl Iterator<Item = &DecisionInput> {
    input.decisions.iter().filter(|record| {
        record.waits_on_person()
            && match &record.subject {
                RecordSubject::Mission => true,
                RecordSubject::Session { id } => input.children.iter().any(|c| &c.session == id),
            }
    })
}

/// Pending dispatches and planned starts waiting for a slot.
fn queued(input: &MissionRowInput) -> usize {
    let starts = usize::try_from(input.starts_waiting).unwrap_or(usize::MAX);
    input
        .children
        .iter()
        .filter(|c| c.queued)
        .count()
        .saturating_add(starts)
}

fn open_children(input: &MissionRowInput) -> impl Iterator<Item = &ChildInput> {
    input.children.iter().filter(|c| c.open())
}

fn paused_kind(child: &ChildInput) -> Option<PauseKind> {
    match child.activity {
        ChildActivity::Paused { kind } => Some(kind),
        _ => None,
    }
}

fn is_working(child: &ChildInput) -> bool {
    matches!(
        child.activity,
        ChildActivity::Working { .. } | ChildActivity::Unknown
    )
}

/// The row's one word, by precedence: needs you, working, paused, queued, ready,
/// waiting, idle, ended. An unknown activity counts as working and never as needs you.
#[must_use]
pub fn state(input: &MissionRowInput) -> RowState {
    if needs_you(input) > 0
        || open_children(input).any(|c| paused_kind(c).is_some_and(PauseKind::needs_person))
    {
        RowState::NeedsYou
    } else if input.deciding
        || input.status == Lifecycle::Ending
        || open_children(input).any(is_working)
    {
        RowState::Working
    } else if input.status == Lifecycle::Paused
        || open_children(input).any(|c| paused_kind(c).is_some())
    {
        RowState::Paused
    } else if queued(input) > 0 {
        RowState::Queued
    } else if open_children(input).any(|c| c.activity == ChildActivity::Ready) {
        RowState::Ready
    } else if input.status != Lifecycle::Ended && shape(input) == Shape::Mission {
        if input.next_due.is_some() {
            RowState::Waiting
        } else {
            RowState::Idle
        }
    } else {
        RowState::Ended
    }
}

/// The row's state sentence: at most [`SENTENCE_LIMIT`] characters, built only from
/// `input` and `clock`, the same every time for the same arguments.
#[must_use]
pub fn sentence(input: &MissionRowInput, clock: Clock) -> String {
    fit(&compose(input, clock))
}

fn compose(input: &MissionRowInput, clock: Clock) -> String {
    let shape = shape(input);
    let open: Vec<&ChildInput> = open_children(input).collect();
    let answered = || {
        let done = input
            .children
            .iter()
            .filter(|c| {
                !c.queued && matches!(c.activity, ChildActivity::Ready | ChildActivity::Ended)
            })
            .count();
        say(Words::Answered {
            done,
            total: input.children.len(),
        })
    };
    match state(input) {
        RowState::NeedsYou => {
            let records: Vec<&DecisionInput> = counted_records(input).collect();
            match records.as_slice() {
                [one] => say(Words::NeedsYouOn(&clean(&one.text))),
                [] => {
                    let kinds: Vec<PauseKind> = open
                        .iter()
                        .filter_map(|c| paused_kind(c))
                        .filter(|k| k.needs_person())
                        .collect();
                    match kinds.as_slice() {
                        [kind] => say(Words::Pause(*kind)),
                        _ => say(Words::SessionsNeedYou(kinds.len())),
                    }
                }
                many => say(Words::RecordsNeedYou(many.len())),
            }
        }
        RowState::Working => {
            if input.status == Lifecycle::Ending {
                return say(Words::Ending(open.len()));
            }
            if input.group {
                return answered();
            }
            let working: Vec<&&ChildInput> = open.iter().filter(|c| is_working(c)).collect();
            match (shape, working.as_slice()) {
                (_, []) => say(Words::Deciding),
                (Shape::Session, [one]) => match one.activity {
                    ChildActivity::Working { phase: Some(phase) } => say(Words::Phase(phase)),
                    ChildActivity::Unknown => say(Words::NoSignal),
                    _ => say(Words::State(RowState::Working)),
                },
                (_, many) => say(Words::SessionsWorking(many.len())),
            }
        }
        RowState::Paused => {
            if input.status == Lifecycle::Paused {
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
            let kinds: Vec<PauseKind> = open.iter().filter_map(|c| paused_kind(c)).collect();
            match kinds.as_slice() {
                [kind] => say(Words::Pause(*kind)),
                many => say(Words::SessionsPaused(many.len())),
            }
        }
        RowState::Queued => {
            let queued = queued(input);
            let limit = match shape {
                Shape::Mission => input.max_parallel,
                Shape::Session => None,
            };
            say(Words::Queued { queued, limit })
        }
        RowState::Ready => {
            if input.group {
                return answered();
            }
            let ready = open
                .iter()
                .filter(|c| c.activity == ChildActivity::Ready)
                .count();
            match shape {
                Shape::Session => say(Words::State(RowState::Ready)),
                Shape::Mission => say(Words::SessionsReady(ready)),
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
        RowState::Ended => say(Words::State(RowState::Ended)),
    }
}

/// Control characters and runs of white space become one space; the ends are trimmed.
fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(4 * SENTENCE_LIMIT));
    let mut space = false;
    for ch in text.chars() {
        if ch.is_whitespace() || ch.is_control() {
            space = !out.is_empty();
        } else {
            if space {
                out.push(' ');
                space = false;
            }
            out.push(ch);
        }
        if out.chars().count() > SENTENCE_LIMIT {
            break;
        }
    }
    out
}

/// Cuts `text` to [`SENTENCE_LIMIT`] characters, ending a cut one with `…`.
fn fit(text: &str) -> String {
    if text.chars().count() <= SENTENCE_LIMIT {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(SENTENCE_LIMIT - 1).collect();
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

/// When a fuel stop ends: the bare time within a day, a day word with it beyond.
fn until_time(secs: u64, clock: Clock) -> String {
    let (_, of_day) = local(secs, clock);
    if i128::from(secs) - i128::from(clock.now_secs) < DAY_SECS {
        hh_mm(of_day)
    } else {
        format!("{} {}", day_word(secs, clock), hh_mm(of_day))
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
    let start = format!(
        "{} {}",
        day_word(due.at_secs, clock),
        hh_mm(local(due.at_secs, clock).1)
    );
    match end {
        Some(end) if i128::from(end) - i128::from(due.at_secs) < DAY_SECS => say(Words::Window {
            start: &start,
            end: &hh_mm(local(end, clock).1),
        }),
        Some(end) => say(Words::WindowLong {
            start: &start,
            end: &format!("{} {}", day_word(end, clock), hh_mm(local(end, clock).1)),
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
    State(RowState),
    Phase(Phase),
    Pause(PauseKind),
    NoSignal,
    Deciding,
    NeedsYouOn(&'a str),
    RecordsNeedYou(usize),
    SessionsNeedYou(usize),
    SessionsWorking(usize),
    SessionsPaused(usize),
    SessionsReady(usize),
    Answered { done: usize, total: usize },
    Queued { queued: usize, limit: Option<u32> },
    Ending(usize),
    Fuel,
    FuelUntil(&'a str),
    Next(&'a str),
    Due,
    DueUntil(&'a str),
    Window { start: &'a str, end: &'a str },
    WindowLong { start: &'a str, end: &'a str },
    LastWork(&'a str),
    NoWork,
    UnderAMinute,
    MinutesAgo(usize),
    HoursAgo(usize),
    Yesterday,
    DaysAgo(usize),
    Tonight,
    Today,
    Tomorrow,
    Weekday(usize),
    Date { month: usize, date: u32 },
}

const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn sessions(n: usize) -> String {
    if n == 1 {
        "1 session".to_owned()
    } else {
        format!("{n} sessions")
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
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
        Words::Pause(PauseKind::Lost) => "Process lost",
        Words::Pause(PauseKind::Other) => "Paused",
        Words::NoSignal => "No recent signal",
        Words::Deciding => "Deciding the next step",
        Words::Fuel => "Paused for fuel",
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
        Words::NeedsYouOn("") => say_static(Words::State(RowState::NeedsYou)).to_owned(),
        Words::NeedsYouOn(text) => format!("Needs you: {text}"),
        Words::RecordsNeedYou(n) => format!("{n} need you"),
        Words::SessionsNeedYou(n) => format!("{} need you", sessions(n)),
        Words::SessionsWorking(n) => format!("{} working", sessions(n)),
        Words::SessionsPaused(n) => format!("{} paused", sessions(n)),
        Words::SessionsReady(n) => format!("{} ready", sessions(n)),
        Words::Answered { done, total } => format!("{done} of {total} answered"),
        Words::Ending(0) => "Ending".to_owned(),
        Words::Ending(n) => format!("Ending: stopping {}", sessions(n)),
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
        Words::FuelUntil(time) => format!("Paused for fuel until {time}"),
        Words::Next(when) => format!("Next: {when}"),
        Words::DueUntil(end) => format!("due until {end}"),
        Words::Window { start, end } => format!("{start}\u{2013}{end}"),
        Words::WindowLong { start, end } => format!("{start} to {end}"),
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
