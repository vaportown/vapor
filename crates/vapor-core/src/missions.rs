// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What a mission does next.
//!
//! The daemon reads a mission and what its sessions do, as a [`View`], and asks what changes:
//! [`View::look`] every half minute and after every event, [`View::opened`] when it knows what
//! became of a pane, [`View::ended`] when a turn of the manager is over, and [`View::act`]
//! when the chat or the person asks for something. It stores the [`Step`] in one transaction.
//! Then it carries out what [`View::todo`] reads from the stored record. So a daemon that
//! stops in between carries on where it was, and doing a thing twice changes nothing.
//!
//! Nothing here reads a clock, a file, or the network.
//!
//! Two rules matter most.
//!
//! 1. An active mission always has a next check. Every step gets one in [`Work::finish`].
//! 2. A worker never runs twice. An opening is stored before a pane is asked for. A pane that
//!    doesn't come is stopped for good before there is another opening.

pub mod findings;
mod limit;
pub mod pacing;
pub mod recovery;
pub mod repairs;
pub mod scaling;
pub mod stop;
pub mod wake;
pub mod watches;

pub use limit::{Count, FUEL, Full, Held, Week, grouped, unclear, weekday, whole};
pub use stop::StopOutcome;

use crate::messaging::max_inbox_text_chars;
use crate::secrets::redact_secrets;
use crate::typed_input::typed_line;
use crate::{strength, usage_outlook};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use vapor_proto::dispatch::Started;
use vapor_proto::home::{Client, Effort, Family, MissionState, ModelRow, Secs, SessionState};
use vapor_proto::missions::{
    ANSWER, Act, Author, AutoStop, Entry, EntryKind, Limit, ManagerAnswer, MissionActivity,
    MissionRecord, MissionReport, MissionReview, MissionSummary, NO_ANSWER, Status,
};
use vapor_proto::settings::Quality;
use vapor_proto::{AccountId, MessageDeliveryMode};

const MINUTE: Secs = 60;
const HOUR: Secs = 60 * MINUTE;
const DAY: Secs = 24 * HOUR;

/// How long a pane may take to open.
const OPENING: Secs = 2 * MINUTE;
/// How long typed text may take to start a turn.
const TYPED: Secs = 2 * MINUTE;
/// A worker is silent when it shows no sign of life for this long in the middle of a turn.
const SILENT: Secs = 20 * MINUTE;
/// Rex can bring a closed pane back for about this long.
const UNDO: Secs = MINUTE;
/// A client can start its next turn by itself, so a worker is done after this long.
const REST: Secs = 20;
/// The person or the chat may still be writing.
const WRITING: Secs = 30;
/// How long one turn of the manager may take.
pub const TURN: Secs = 10 * MINUTE;
const TURNS_AN_HOUR: usize = 6;
const HOURLY_WAIT: &str = "At the hourly limit of six turns.";
/// How often one mission may use the usage that is held back for managers.
const RESERVE: Secs = 6 * HOUR;
/// After this many failures in a row, the person gets an item and the next try waits.
const FAILURES: u32 = 3;
/// Retry a worker once. The chat also gets a fresh conversation.
const WORKER_FAILURES: u32 = 2;
const RETRY_DELAY: Secs = 30;
const CHAT_FAILURES: u32 = WORKER_FAILURES + 1;
const SESSION_FAILURE: &str = "failure/";
/// How many turns in a row reports from workers or other missions may void.
const VOIDED: u32 = 2;
/// When the manager looks again after it found the brief met, in days.
const DONE: [u64; 4] = [1, 2, 4, 7];
/// A check later than this was set while the clock was wrong.
const FURTHEST: Secs = 8 * DAY;

/// An idempotent command has no effect and needs no new mission revision.
pub const NO_CHANGE: &str = "That changes nothing.";
/// [missions.turn] The manager applies a whole answer or none of it.
pub const MAX_ACTIONS: usize = 12;
const MAX_QUEUED: usize = 8;
const MAX_BRIEF: usize = 20_000;
const MAX_TOLD: usize = 8_000;
/// How much of a worker's last answer goes into the log. A turn gets all of it in a file.
const RESULT: usize = 2_000;
/// Maximum characters in a routine mission update, including the ellipsis.
pub const HEADLINE: usize = 240;
/// Ended workers that stay in the record.
const REMEMBERED: usize = 12;
/// This many pending entries call for a review even if none asks for one.
const BACKLOG: u64 = 100;

/// The key of the question that says that the manager fails. Its answer starts another try.
const FAILING: &str = "manager";
const PAUSE: &str = "Pause the mission";
/// The key of the question that follows when the person closes the whole group.
const GROUP: &str = "group";
const RESUME_ALL: &str = "Resume all";
const LEAVE_THEM: &str = "Leave them paused";
const CARRY_ON: &str = "This session ended in the middle of its work, and Vapor opened it again. Check what \
     already ran and verify uncertain writes at their destination. Leave completed work and \
     pending approvals alone. Confirm the assignment is current, then carry on.";

/// What the program remembers about a mission. The store keeps it as JSON.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Manager {
    pub plan: vapor_proto::missions::Plan,
    pub pace: pacing::Pace,
    pub scaling: scaling::Extra,
    pub wake: wake::Wake,
    pub watches: watches::State,
    pub findings: vapor_proto::missions::Findings,
    pub follow_up: vapor_proto::missions::repairs::FollowUp,
    /// Counts the manager reported before it could record each finding.
    pub expected_findings: Option<vapor_proto::missions::FindingTotals>,
    /// Recent questions and redacted answers, scoped to the brief and folder.
    pub decisions: Vec<recovery::Decision>,
    /// The first turn imported older manager answers within this brief.
    pub history_loaded: bool,
    pub workers: Vec<Worker>,
    /// How many workers there were, so that a name is never used twice.
    pub hired: u32,
    pub chat: Chat,
    /// The turn that waits for a place or runs.
    pub turn: Option<Turn>,
    /// The daemon has yet to confirm this turn's login and charge it.
    pub queued: bool,
    /// Last turn ID. Even a cancelled turn keeps its ID.
    #[serde(deserialize_with = "vapor_proto::missions::TurnCount::read")]
    pub turns: u64,
    /// When the last six turns counted against the limit, oldest first.
    pub began: Vec<Secs>,
    /// End of the log at the last start, even if that turn was interrupted.
    pub started_through: u64,
    /// Entries a successful turn read beyond a gap in the log.
    pub read_ahead: BTreeSet<u64>,
    /// Display only. Never base scheduling or authority on this record.
    #[serde(default, deserialize_with = "read_review")]
    pub review: Option<MissionReview>,
    /// Results of retired scheduled workers. Retirement must not turn a routine
    /// result into a request for review.
    pub scheduled_results: Vec<u64>,
    /// The manager's status while the screen explains the hourly wait.
    pub before_hourly_wait: Option<String>,
    /// When a turn last used the reserve.
    pub reserve_at: Option<Secs>,
    /// How many turns in a row ran because something went wrong.
    pub repairs: u32,
    /// How many turns in a row were void because the log changed.
    pub voided: u32,
    pub trouble: Trouble,
    /// When the manager wants to look again.
    pub look_at: Option<Secs>,
    /// The next check that was stored last. Somebody else set any other one.
    pub check_at: Option<Secs>,
    /// How many checks in a row found the brief met.
    pub done: u32,
    /// Since when a turn waits for usage, and when the first login resets.
    pub empty: Option<Empty>,
    /// How many texts were typed into workers.
    pub told: u32,
    /// The person closed the whole Rex group, which paused the mission.
    pub group: Option<Group>,
    pub limit: Held,
    pub stop: stop::Held,
    /// The newest answer that the program itself acted on.
    pub heard: u64,
    /// The sessions of an archived mission were told to close.
    pub archived: bool,
}

// A future display format must not stop a manager from doing its work.
fn read_review<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<MissionReview>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(value)
        .ok()
        .filter(MissionReview::valid))
}

// The encoding of the turn counter depends on the plan. Stream both in one
// pass, without building a second tree of the workers and their messages.
// Destructure exhaustively so a new field must join the saved record.
impl Serialize for Manager {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut row = serializer.serialize_map(None)?;
        macro_rules! fields {
            ($($name:ident),* $(,)?) => {{
                let Self { turns, scaling, watches, findings, follow_up, expected_findings, decisions, read_ahead, review, scheduled_results, $($name,)* } = self;
                $(row.serialize_entry(stringify!($name), $name)?;)*
                // A log cutoff survives removing the last rule. It grants no
                // authority and does not require an observer-aware scheduler.
                let count = if watches.dormant() {
                    if watches.ignore_through != 0 {
                        row.serialize_entry("watches", watches)?;
                    }
                    self.plan.turns(*turns)
                } else {
                    row.serialize_entry("watches", watches)?;
                    vapor_proto::missions::TurnCount::Watched { watched: *turns }
                };
                if !scaling.is_empty() {
                    row.serialize_entry("scaling", scaling)?;
                }
                let count = if findings.is_empty() && expected_findings.is_none() {
                    count
                } else {
                    row.serialize_entry("findings", findings)?;
                    if let Some(expected) = expected_findings {
                        row.serialize_entry("expected_findings", expected)?;
                    }
                    vapor_proto::missions::TurnCount::Findings { findings: *turns }
                };
                // A daemon that predates these records must leave the
                // mission alone on rollback. Each newer guard also
                // protects the older records this mission may contain.
                if !follow_up.is_empty() {
                    row.serialize_entry("follow_up", follow_up)?;
                    row.serialize_entry("turns", &vapor_proto::missions::TurnCount::FollowUp { follow_up: *turns })?;
                } else if self.extra_opening() {
                    row.serialize_entry("turns", &vapor_proto::missions::TurnCount::Scaling { scaling: *turns })?;
                } else {
                    row.serialize_entry("turns", &count)?;
                }
                if !decisions.is_empty() {
                    row.serialize_entry("decisions", decisions)?;
                }
                if !read_ahead.is_empty() {
                    row.serialize_entry("read_ahead", read_ahead)?;
                }
                if let Some(review) = review {
                    row.serialize_entry("review", review)?;
                }
                if !scheduled_results.is_empty() {
                    row.serialize_entry("scheduled_results", scheduled_results)?;
                }
            }};
        }
        fields!(
            plan,
            pace,
            wake,
            history_loaded,
            workers,
            hired,
            chat,
            turn,
            queued,
            began,
            started_through,
            before_hourly_wait,
            reserve_at,
            repairs,
            voided,
            trouble,
            look_at,
            check_at,
            done,
            empty,
            told,
            group,
            limit,
            stop,
            heard,
            archived,
        );
        row.end()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Empty {
    pub since: Secs,
    pub until: Option<Secs>,
}

/// What came of the group that the person closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Closed,
    /// The person was asked, once for all missions, whether they go on.
    Asked,
}

/// A session for one piece of work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worker {
    /// Such as `w2`.
    pub name: String,
    pub model: Family,
    #[serde(default)]
    pub effort: Option<Effort>,
    /// The reason shown while this worker runs below the mission's choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weaker: Option<String>,
    pub brief: String,
    /// The schedule started it. Only auto-stop needs a review of a routine result.
    #[serde(default)]
    pub scheduled: bool,
    /// One bounded task on a subscription. It cannot take follow-up instructions.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    pub stage: Stage,
    /// The key of its last opening.
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub panes: u32,
    #[serde(default)]
    pub session: Option<String>,
    /// Its client ran, so its next pane continues a conversation.
    #[serde(default)]
    pub ran: bool,
    /// What its next pane starts with. Without this, that is the brief.
    #[serde(default)]
    pub say: Option<String>,
    #[serde(default)]
    pub tell: Option<Tell>,
    /// It was given work and has not finished a turn since.
    #[serde(default)]
    pub owes: bool,
    /// How often it failed since it last finished a turn.
    #[serde(default)]
    pub failed: u32,
    /// The last cause, even after the manager's log window moves on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    /// Earliest time to try again, even if the manager sends more work.
    #[serde(default)]
    pub retry_at: Secs,
    /// The last turn already accounted for, including one from before a retry.
    #[serde(default)]
    pub reported: Option<String>,
    /// Last log entry before this worker started its current turn.
    #[serde(default)]
    pub result_after: u64,
    /// The worker logged a result that the manager has already read.
    #[serde(default)]
    pub wrote_result: bool,
    /// The log says that it is silent, or that it can't start yet.
    #[serde(default)]
    pub silent: bool,
    /// [missions.recover] The latest reason it couldn't start, even after the notice scrolls away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_wait: Option<String>,
    /// It can't start because no login has room for it.
    #[serde(default)]
    pub no_usage: bool,
    /// The newest failed check or merge that is in the log.
    #[serde(default)]
    pub landing: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Waits for a place, for its folder, or for Rex.
    Queued,
    /// Its pane opens.
    Opening {
        since: Secs,
        /// Rex has the request, so what the session does from here on belongs to this pane.
        asked: bool,
    },
    Open,
    Ended {
        why: Why,
        /// Its pane may still be open and has to close.
        closing: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// The manager, the chat, or the person stopped it.
    Stopped,
    /// The person closed its pane. Its work is cancelled.
    Closed,
    /// The person closed the whole group.
    Group,
    /// Its client ended by itself and reported no error.
    Finished,
    Failed,
    /// Another worker needed its place.
    MadeRoom,
    Archived,
    /// It opens again as soon as its pane is closed.
    Again,
}

/// Text for a worker.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tell {
    pub text: String,
    /// When the current wait for delivery began.
    #[serde(default)]
    pub at: Option<Secs>,
    /// The key under which it was typed.
    #[serde(default)]
    pub key: String,
    /// The newest finished turn before delivery.
    #[serde(default)]
    pub after: Option<String>,
    /// A live claim can still be settled. Recheck it on every read.
    #[serde(skip)]
    pub claimed: bool,
    /// The wrapper confirmed receipt of this key in this session.
    #[serde(default)]
    pub delivered: bool,
    /// The wrapper may have sent Enter. Ask the manager to check before trying again.
    #[serde(default)]
    pub uncertain: bool,
    /// Instructions that arrived before the wrapper's last receipt.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub later: String,
}

impl Tell {
    // [missions.recover] An expired claim can settle while the old pane closes.
    fn pending(&self, stage: &Stage, now: Secs) -> bool {
        self.claimed
            || (!self.delivered
                && self.at.is_some_and(|at| {
                    passed(now, at, TYPED) || matches!(stage, Stage::Ended { closing: true, .. })
                }))
    }

    // The wrapper can acknowledge only the words it claimed.
    fn append(&mut self, text: &str, pending: bool) -> &str {
        let words = if pending {
            &mut self.later
        } else {
            let old = std::mem::take(self);
            if !old.delivered {
                self.text = old.text;
            }
            &mut self.text
        };
        if !words.is_empty() {
            words.push('\n');
        }
        words.push_str(text);
        words
    }

    fn include_later(&mut self) {
        if !self.later.is_empty() {
            let later = std::mem::take(&mut self.later);
            self.append(&later, false);
        }
    }
}

/// What the program does about the mission's chat. The mission carries on without it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Chat {
    /// The first fallback waits here until the chat has a wrapper.
    pub weaker: Option<String>,
    pub weaker_queued: bool,
    pub opening: Option<ChatPane>,
    pub panes: u32,
    /// How often it was opened again since it last finished a turn.
    pub tries: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    /// Its newest finished turn.
    pub turn: Option<String>,
    /// Since when its pane is closed.
    pub closed: Option<Secs>,
    /// The program has dealt with that.
    pub dealt: bool,
    /// The mission was archived, so its pane has to close.
    pub closing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatPane {
    pub key: String,
    /// When to ask Rex, then when Rex took the request.
    pub since: Secs,
    pub asked: bool,
    /// A new conversation instead of the old one.
    pub fresh: bool,
}

/// One short run of a model, which ends with a [`ManagerAnswer`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    pub id: u64,
    pub since: Secs,
    pub login: AccountId,
    pub model: Family,
    pub reserve: bool,
    /// The end of the log when the turn started. A long log can have gaps in what it saw.
    pub read: u64,
    /// The new entries in this turn's snapshot. A later worker result can
    /// displace an earlier one from the store's next page.
    #[serde(default)]
    pub shown: Vec<u64>,
    /// The brief that it was given, by its revision.
    pub brief: u64,
    /// What woke the manager.
    pub why: String,
    pub repair: bool,
}

/// Failed turns in a row.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Trouble {
    pub failed: u32,
    /// The logins they ran on.
    pub logins: Vec<AccountId>,
    /// Why the last one failed. The next one reads this.
    pub why: String,
    pub retry_at: Option<Secs>,
    /// The end of the log when the last failed turn began.
    pub read: u64,
}

impl Trouble {
    fn action_limit() -> String {
        format!("More than {MAX_ACTIONS} actions.")
    }

    /// [missions.recover] Show a known refusal without quoting arbitrary client output.
    pub fn too_many_actions(&self) -> bool {
        self.failed > 0 && self.why == Self::action_limit()
    }
}

/// A mission as the daemon read it, and what it sees around it.
#[derive(Debug, Clone, Copy)]
pub struct View<'a> {
    pub mission: &'a MissionRecord,
    pub manager: &'a Manager,
    /// The oldest page and later decisions and results, including any read ahead.
    pub unread: &'a [Entry],
    pub seen: &'a Seen,
    pub now: Secs,
}

/// What the daemon sees outside the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// The chat and the workers, by session.
    pub sessions: BTreeMap<String, SeenSession>,
    /// The turn of this mission that runs in this daemon.
    pub turn: Option<u64>,
    pub room: Room,
    /// Rex takes requests.
    pub rex: bool,
    pub folder: Folder,
    /// The person's default before applying this mission's model list.
    pub usual: Family,
    /// Absent until Vapor has counted what the mission used.
    pub week: Option<Week>,
    /// Vapor has tried to count for minutes and couldn't.
    pub count_fails: bool,
}

/// Where the next turn of the manager could run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Room {
    Free(Login),
    /// Only the usage that is held back for managers is left, and this login has it.
    Reserve(Login),
    /// Every login is empty. The first one resets at this time.
    Empty {
        until: Option<Secs>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Login {
    pub id: AccountId,
    pub client: Client,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Folder {
    /// Git gives every worker a copy of its own.
    Own,
    /// One worker at a time works in it.
    Shared {
        /// A worker of another mission is in it.
        taken: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeenSession {
    pub doing: Doing,
    /// A worker outside the mission's current folder keeps its real directory.
    /// The flag says whether another mission is using that directory.
    pub elsewhere: Option<(std::path::PathBuf, bool)>,
    /// Its newest finished turn, and what it answered.
    pub turn: Option<(String, String)>,
    /// How long it has shown no sign of life. Time in which the computer sleeps doesn't count.
    pub silent: Secs,
    /// Its newest failed check or merge: a name for this failure, and what to write.
    pub landing: Option<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Doing {
    /// Its pane opens, and no client has answered yet.
    Opening,
    Working,
    /// A question is on its screen.
    Asking,
    WaitingForUsage,
    /// The turn ended, and the pane is open.
    Idle {
        since: Secs,
    },
    Closed(How),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum How {
    /// The person closed its pane.
    Person,
    /// The person closed the whole group.
    Group,
    /// The client ended and reported no error.
    Quit,
    /// The wrapper failed before it attached to this opening.
    LaunchFailed(String),
    /// The wrapper attached, but the client timed out before it could take the prompt.
    StartTimedOut {
        why: String,
        unsent: Option<String>,
    },
    Crashed(String),
    /// The pane went away with its Rex server.
    Lost,
}

impl SeenSession {
    fn open(&self) -> bool {
        !matches!(self.doing, Doing::Opening | Doing::Closed(_))
    }
}

/// A transcript visible before the client starts belongs to an earlier pane.
/// Remember its turn so it can't count as progress after a retry or restart.
fn remember_old_turn(session: Option<&SeenSession>, last: &mut Option<String>) {
    if let Some(SeenSession {
        doing: Doing::Opening | Doing::Closed(How::LaunchFailed(_) | How::StartTimedOut { .. }),
        turn: Some((id, _)),
        ..
    }) = session
        && last.as_ref() != Some(id)
    {
        *last = Some(id.clone());
    }
}

/// What became of the request for a pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pane {
    /// Rex has the request, and this is the session.
    Asked(String),
    /// A wrapper runs in it.
    Started(String),
    /// Nothing started and nothing will, and why.
    Never(String),
    /// No login has room for its model at the moment. Ask again later, under the same key.
    Later(String),
    /// A failing Git or a full disk stopped this attempt before it reached Rex.
    Stuck(String),
}

/// How a turn of the manager ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Its answer, and the time of the next check in it.
    Answer(ManagerAnswer, Secs),
    /// It has no answer that fits, and why.
    Failed(String),
    /// Its login has nothing left.
    Limit,
}

/// What to do outside the store. Doing it again changes nothing, because each has a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Do {
    /// Opens a pane for a worker.
    Open {
        key: String,
        worker: String,
        /// Its session, unless this is its first pane.
        session: Option<String>,
    },
    /// Opens the chat again, or a new one when there is no session.
    OpenChat {
        key: String,
        session: Option<String>,
    },
    /// The pane for this key is late. Finds out whether it runs, and otherwise stops it.
    Settle {
        key: String,
        /// Its session, once it has one.
        session: Option<String>,
    },
    Close {
        session: String,
    },
    Type {
        session: String,
        key: String,
        text: String,
    },
}

/// A line for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub author: Author,
    pub kind: EntryKind,
    pub text: String,
    pub session: Option<String>,
    pub key: Option<String>,
}

/// A question to the person. Asking again with the same key changes the open question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub key: String,
    pub question: String,
    pub choices: Vec<String>,
    /// When the question expires and its safe default takes effect.
    pub expires: Option<Secs>,
}

/// A mission report or a notice about a failed stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub key: String,
    pub title: String,
    pub body: String,
    pub failed: bool,
    pub choices: Vec<String>,
}

/// What changes in a mission in one transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub manager: Manager,
    pub status: Status,
    pub status_line: String,
    pub done: bool,
    pub check_at: Option<Secs>,
    pub run_at: Option<Secs>,
    pub read_to: u64,
    pub lines: Vec<Line>,
    /// The ID of another mission, and what to tell it.
    pub messages: Vec<(String, String)>,
    pub asks: Vec<Question>,
    pub withdraw: Vec<String>,
    pub notices: Vec<Notice>,
    pub clear_notices: Vec<String>,
    /// The person chose another limit.
    pub limit: Option<Limit>,
    /// The person or a resume extended an auto-stop bound.
    pub auto_stop: Option<AutoStop>,
}

impl Step {
    /// The program still has to look at this mission. Only an archived one whose panes are
    /// closed needs nothing more.
    pub fn busy(&self) -> bool {
        self.manager.busy(self.status)
    }
}

impl Worker {
    /// The first opening's key is its session ID. Rex can have that pane
    /// before the daemon has saved the reply. A retry keeps the session ID.
    pub fn observed_session(&self) -> Option<&str> {
        self.session
            .as_deref()
            .or_else(|| matches!(self.stage, Stage::Opening { .. }).then_some(self.key.as_str()))
    }

    fn expect_result(&mut self, after: u64) {
        self.result_after = after;
        self.wrote_result = false;
    }

    fn wrote(&self, entry: &Entry) -> bool {
        entry.seq > self.result_after
            && entry.author == Author::Worker
            && entry.kind == EntryKind::Result
            && entry.session.is_some()
            && entry.session == self.session
            // Vapor also attributes its copy of a finished turn to the worker.
            && !entry.key.as_deref().is_some_and(|key| key.starts_with("turn/"))
    }

    /// It has a pane, or will have one in a moment.
    pub fn holds_place(&self) -> bool {
        match self.stage {
            Stage::Opening { .. } | Stage::Open => true,
            Stage::Queued => false,
            Stage::Ended { closing, .. } => closing,
        }
    }

    fn ended(&self) -> bool {
        matches!(self.stage, Stage::Ended { why, .. } if why != Why::Again)
    }

    /// Its turn is over and in the log, and no typed text is on its way.
    fn rests(&self, session: Option<&SeenSession>) -> bool {
        self.stage == Stage::Open
            && !self.owes
            && session.is_some_and(|s| {
                matches!(s.doing, Doing::Idle { .. })
                    && s.turn.as_ref().map(|(id, _)| id) == self.reported.as_ref()
            })
    }

    /// A queued start has no claim. An open pane releases its directory only
    /// once its work has finished and the result is accounted for.
    pub fn uses_folder(&self, sessions: &BTreeMap<String, SeenSession>) -> bool {
        self.holds_place() && !self.rests(self.session.as_ref().and_then(|id| sessions.get(id)))
    }

    /// Keeps what it was told for its next pane.
    /// A session with no conversation starts with its saved brief if the
    /// person reopens it. Keep later instructions separate until we open it.
    fn keep_words(&mut self) {
        if let Some(tell) = &mut self.tell {
            tell.include_later();
        }
        if self.ran {
            // Resume a delivered instruction in its conversation without repeating it.
            let told = self.tell.take().filter(|t| !t.delivered).map(|t| t.text);
            let words: Vec<String> = self.say.take().into_iter().chain(told).collect();
            self.say = Some(if words.is_empty() {
                CARRY_ON.into()
            } else {
                words.join("\n\n")
            });
        } else if self.session.is_none() {
            self.add_to_brief();
        }
    }

    fn add_to_brief(&mut self) {
        if let Some(told) = self.tell.take().filter(|t| !t.delivered) {
            self.brief = format!("{}\n\n{}", self.brief, told.text);
        }
    }
}

impl Manager {
    fn automatic_chat(&self, mission: &MissionRecord) -> bool {
        !self.plan.notify_only && (!self.plan.quiet_start() || mission.chat.is_some())
    }

    /// Whether the last decision still needs the daemon to watch the mission.
    pub fn busy(&self, status: Status) -> bool {
        status != Status::Archived
            || !self.archived
            // [missions.reserve] A settled archive can still owe a debit
            // to another mission on the same subscription.
            || self.scaling.has_receipts()
            || self.chat.closing
            || self.workers.iter().any(Worker::holds_place)
    }

    /// Only a manager read in full may decide anything or release a folder.
    pub fn decode(json: &str) -> Result<Self, &'static str> {
        const WHY: &str = "Vapor can't read this mission's saved worker records. \
                           Vapor will keep trying. Its workers may still be running.";
        // Serde also accepts a positional array for a struct with default fields.
        if !json.trim_start().starts_with('{') {
            return Err(WHY);
        }
        // Use the same decoder as SQLite's final admission check.
        serde_json::from_slice(json.as_bytes()).map_err(|_| WHY)
    }

    /// For display only. Never write the fallback back to the store.
    pub fn read(json: &str, sessions: u32) -> (Self, Option<Line>) {
        match Self::decode(json) {
            Ok(manager) => (manager, None),
            Err(why) => (
                Self {
                    hired: sessions,
                    ..Self::default()
                },
                Some(Line {
                    author: Author::Vapor,
                    kind: EntryKind::Problem,
                    text: why.into(),
                    session: None,
                    key: None,
                }),
            ),
        }
    }

    pub fn json(&self) -> String {
        serde_json::to_string(self).expect("a manager is plain data")
    }

    /// A later decision can be context while an earlier report is still new.
    pub fn has_read(&self, mission: &MissionRecord, entry: &Entry) -> bool {
        entry.seq <= mission.read_to || self.read_ahead.contains(&entry.seq)
    }

    fn pending_entries(&self, read_to: u64, last_line: u64) -> u64 {
        last_line
            .saturating_sub(read_to)
            .saturating_sub(self.read_ahead.len() as u64)
    }

    /// Login selection and the turn must agree on whether this is another repair.
    /// A scheduled check after two repairs still uses the usual effort.
    pub fn repairs_for(&self, mission: &MissionRecord, unread: &[Entry]) -> Option<u32> {
        unread
            .iter()
            .any(|e| {
                e.kind == EntryKind::Problem
                    && e.author != Author::Manager
                    && !self.has_read(mission, e)
            })
            .then_some(self.repairs)
    }

    fn charge(&mut self, now: Secs) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        self.queued = false;
        turn.since = now;
        // A clock correction must neither erase a turn nor backdate a new one.
        let charged = now.max(self.began.last().copied().unwrap_or_default());
        self.began.retain(|at| now.saturating_sub(*at) < HOUR);
        self.began.push(charged);
        let older = self.began.len().saturating_sub(TURNS_AN_HOUR);
        self.began.drain(..older);
        self.started_through = turn.read;
        if turn.reserve {
            self.reserve_at = Some(charged);
        }
    }

    /// Whether a turn of this mission may use the usage that is held back for managers.
    pub fn may_use_reserve(&self, now: Secs) -> bool {
        self.reserve_free(now).is_none()
    }

    /// Until when this mission may not use the reserve again.
    fn reserve_free(&self, now: Secs) -> Option<Secs> {
        self.reserve_at
            .map(|at| at.saturating_add(RESERVE))
            .filter(|at| *at > now)
    }

    /// Whether a worker of this mission is busy in the mission's folder.
    pub fn works(&self, sessions: &BTreeMap<String, SeenSession>) -> bool {
        self.workers.iter().any(|w| w.uses_folder(sessions))
    }

    /// The logins to use only when nothing else has room. The one that failed last comes last.
    pub fn avoid(&self) -> &[AccountId] {
        &self.trouble.logins
    }
}

/// The chat, the schedule, and the manager use the same starting point.
/// OpenCode requires an explicit choice on this mission, even if saved elsewhere.
pub fn model_for(allowed: &[Family], default: Option<Family>) -> Family {
    default
        .filter(|family| {
            allowed.contains(family) || (allowed.is_empty() && family.client() != Client::OpenCode)
        })
        .or_else(|| allowed.first().copied())
        .unwrap_or(Family::Opus)
}

/// Both the manager's instructions and the check on its answer use this rule.
pub fn may_hire(allowed: &[Family], usual: Family, model: Family) -> bool {
    if model.client() == Client::OpenCode {
        return model != Family::DeepSeek && allowed.contains(&model);
    }
    if !allowed.is_empty() && !allowed.contains(&model) {
        return false;
    }
    let wanted = model_for(allowed, Some(usual));
    if model == wanted {
        return true;
    }
    let order = strength::models(model.client());
    if model.client() != wanted.client() {
        return order.first() == Some(&model);
    }
    let rank = |family| order.iter().position(|&m| m == family);
    matches!((rank(model), rank(wanted)), (Some(a), Some(b)) if a < b)
}

/// Compare with the person's choice, even if the manager asked for more.
fn weaker(wish: &Started, quality: Quality, start: &Started, allowed: &[Family]) -> bool {
    if !may_hire(allowed, wish.family, start.family) {
        return true;
    }
    let floor = worker_start(wish, quality, start.family, None);
    start.effort.is_some() && start.effort < floor.effort
}

/// Only a new worker may move to another model. Check all the clients before
/// settling for less, and leave the original request waiting if all are full.
/// Nobody chose a smaller model that the mission doesn't list, or less effort
/// in another client. The worker waits instead.
pub fn available_worker(
    wish: &Started,
    quality: Quality,
    wanted: &Started,
    rows: &[ModelRow],
    allowed: &[Family],
) -> Started {
    // Reject a retired request at launch instead of assigning its work to another login.
    if wanted.family == Family::DeepSeek {
        return wanted.clone();
    }
    let candidates = rows.iter().flat_map(|row| &row.models).filter_map(|model| {
        let family = model.family;
        if model.room != vapor_proto::home::Room::Ready
            || (!allowed.is_empty() && !allowed.contains(&family))
        {
            return None;
        }
        let other = family != wanted.family;
        let order = strength::models(family.client());
        // Fable and OpenCode are never automatic replacements.
        let rank = if other {
            order.iter().position(|f| *f == family)?
        } else {
            0
        };
        let mut start = worker_start(wish, quality, family, wanted.effort);
        if let Some(level) = start.effort {
            let enough = model
                .efforts
                .iter()
                .copied()
                .filter(|e| e.is_step() && *e >= level);
            start.effort = enough
                .min()
                .or_else(|| strength::level(level, &model.efforts));
        }
        let less = weaker(wish, quality, &start, allowed);
        if less && other && !allowed.contains(&family) {
            return None;
        }
        let elsewhere = family.client() != wanted.family.client();
        Some(((less, other, rank, elsewhere), start))
    });
    if let Some((_, start)) = candidates.min_by_key(|(order, _)| *order) {
        return start;
    }
    // The list can be another one since the worker was asked for.
    match allowed.first() {
        Some(first) if !allowed.contains(&wanted.family) => {
            worker_start(wish, quality, *first, wanted.effort)
        }
        _ => wanted.clone(),
    }
}

/// Record what the worker should ask for before a particular login's limits
/// are applied. A move can then recover the full level on another login.
pub fn worker_start(
    wish: &Started,
    quality: Quality,
    family: Family,
    named: Option<Effort>,
) -> Started {
    let client = family.client();
    let level = named.filter(|e| e.is_step());
    let target = strength::counterpart(wish, client, quality, |model| {
        (model == family && client != Client::OpenCode).then(|| Effort::ALL.to_vec())
    });
    let Some(target) = target else {
        // OpenCode has no automatic counterpart.
        return Started::new(family, level);
    };
    let highest = strength::usual(client, Quality::Best);
    let mut start = Started::new(
        family,
        target.runs.effort.max(level.map(|e| e.min(highest))),
    );
    start.ultra = target.runs.ultra;
    start
}

/// Use the session's saved start as proof, including after a lost reply.
pub fn weaker_notice(
    wish: &Started,
    quality: Quality,
    start: &Started,
    allowed: &[Family],
) -> Option<String> {
    if !weaker(wish, quality, start, allowed) {
        return None;
    }
    let wanted = worker_start(wish, quality, wish.family, None);
    let describe = |s: &Started| match s.effort {
        Some(level) => format!("{} at {}", s.family.name(), level.name()),
        None => s.family.name().to_owned(),
    };
    Some(format!(
        "uses {}. No login had room for {} or an equally strong choice.",
        describe(start),
        describe(&wanted)
    ))
}

/// Repairs can raise the effort, but never change which model's quota counts.
pub fn manager_model(client: Client, _repairs: u32) -> Option<Family> {
    match client {
        Client::Claude | Client::Codex => strength::models(client).first().copied(),
        Client::Antigravity | Client::Grok | Client::OpenCode => None,
    }
}

/// What a model may read of a log entry. The model can run on another login than the worker that
/// saw a password and wrote it down. What the person or the chat wrote stays whole, because the
/// manager passes it on to workers. Of an answer, that is the part behind the question. A
/// session that asked has its answer already, and the person may have picked its own words.
#[must_use]
pub fn for_a_model(entry: &Entry) -> String {
    let text = &entry.text;
    let own = match (&entry.author, entry.kind) {
        (Author::Person, EntryKind::Answer)
            if entry.session.is_some() || text.ends_with(NO_ANSWER) =>
        {
            None
        }
        (Author::Person, EntryKind::Answer) => text.rfind(ANSWER),
        (Author::Person | Author::Chat, _) => Some(0),
        _ => None,
    };
    let (others, own) = text.split_at(own.unwrap_or(text.len()));
    redact_secrets(others) + own
}

/// [missions.stop] A manager's answer can precede the last worker and its checks.
pub fn finished(mission: &MissionRecord, manager: &Manager) -> bool {
    mission.status == Status::Paused
        && mission.done
        && manager.stop.asked.is_none()
        && manager.stop.outcome == Some(StopOutcome::Finished)
        && !manager.has_pending_work()
}

/// [missions.stop] [missions.chat] A session can start another turn before
/// the manager sees it. A busy chat holds the result without undoing the stop.
pub fn finished_with_sessions(
    mission: &MissionRecord,
    manager: &Manager,
    session: impl Fn(&str) -> Option<SessionState>,
) -> bool {
    let busy = |id: &str| {
        matches!(
            session(id),
            Some(
                SessionState::Working
                    | SessionState::NeedsYou
                    | SessionState::WaitingForUsage { .. }
            )
        )
    };
    finished(mission, manager)
        && !mission.chat.as_deref().is_some_and(busy)
        && !manager.workers.iter().any(|w| {
            // A reopen keeps the worker's session ID. The manager adopts
            // that pane on its next pass, unless it is closing the old one.
            matches!(w.stage, Stage::Open | Stage::Ended { closing: false, .. })
                && w.session.as_deref().is_some_and(busy)
        })
}

/// [missions.stop] Only the recorded deadline of this plan explains a
/// report pause. An expired date on its own is not enough.
pub fn report_pause(shown: &vapor_proto::missions::Shown) -> Option<Secs> {
    if shown.mission.status != Status::Paused || shown.mission.done {
        return None;
    }
    let wake = &shown.progress.as_ref()?["wake"];
    shown
        .plan
        .as_ref()?
        .reported_deadline(wake["reported_at"].as_u64(), !wake["observed_at"].is_null())
}

/// [missions.list] Project on the daemon, or on the client when connected
/// to an older daemon. Never infer a disposition from a line of prose.
pub fn check_in(shown: &vapor_proto::missions::Shown) -> vapor_proto::missions::MissionCheckIn {
    use vapor_proto::missions::{MissionCheckIn, PauseReason};
    let m = &shown.mission;
    let progress = |key: &str| shown.progress.as_ref()?.get(key);
    let paused_for_report_at = report_pause(shown);
    let pause = if m.status != Status::Paused {
        None
    } else if progress("stop").is_some_and(|s| s["outcome"] == "failed") {
        Some(PauseReason::Failed)
    } else if shown.state == MissionState::Done
        || (m.done && progress("stop").is_some_and(|s| s["outcome"] == "finished"))
    {
        Some(PauseReason::Complete)
    } else if paused_for_report_at.is_some() {
        Some(PauseReason::Report)
    } else if progress("stop").is_some_and(|s| !s["asked"].is_null()) {
        Some(PauseReason::StopLimit)
    } else {
        None
    };
    let short = |s: &str| head(&redact_secrets(&one_line(s)), HEADLINE);
    let mut summary = shown.summary.clone();
    if m.status != Status::Archived
        && summary.is_empty()
        && let Some(objectives) = progress("watches").and_then(|w| w.get("objectives"))
    {
        summary.objectives = watches::State::earlier_objectives(objectives);
    }
    if summary.scalable.is_none() {
        summary.scalable = scaling::possible(
            m,
            shown.plan.as_ref(),
            shown.workers.len(),
            summary.objectives.as_ref(),
            &shown.findings,
        );
    }
    MissionCheckIn {
        id: m.id.clone(),
        title: m.title.clone(),
        status: m.status,
        state: shown.state,
        done: m.done,
        check_at: m.check_at,
        run_at: m.run_at,
        report_at: shown.plan.as_ref().and_then(|p| p.report_at),
        paused_for_report_at,
        pause,
        until: m.auto_stop.and_then(|s| s.until),
        checks_passed: m.checks.as_ref().map(|c| c.problem.is_none()),
        checks_summary: m.checks.as_ref().map(|c| short(&c.summary())),
        updated: m.updated,
        brief_revision: m.brief_revision,
        last_line: m.last_line,
        read_through: m.read_to,
        open_request: progress("open_request").and_then(serde_json::Value::as_bool),
        failures: progress("failures").and_then(serde_json::Value::as_u64),
        rejected_action_limit: progress("rejected_action_limit")
            .and_then(serde_json::Value::as_u64),
        working: shown
            .workers
            .iter()
            .filter(|w| w.state == Some(SessionState::Working))
            .count(),
        headline: short(&m.status_line),
        summary,
        expected_findings: shown.expected_findings,
        repairs: repairs::totals(&shown.findings, &shown.follow_up),
        findings_summary: (!shown.findings.is_empty()).then(|| findings::summary(&shown.findings)),
    }
}

/// [missions.list] Preserve the manager's answer and cursor. A worker's
/// update can arrive in the same second or while an earlier turn runs.
pub fn summary(
    mission: &MissionRecord,
    manager: &Manager,
    state: MissionState,
    landing: bool,
    reports: &[Entry],
) -> MissionSummary {
    let objectives = (mission.status != Status::Archived)
        .then(|| manager.watches.summary())
        .flatten();
    let activity = if state != MissionState::Resting {
        None
    } else if landing {
        Some(MissionActivity::Landing)
    } else if objectives.as_ref().is_some_and(|p| p.remaining > 0)
        && manager
            .watches
            .objectives
            .values()
            .all(|o| !o.open() || o.needs_review())
        && !manager
            .workers
            .iter()
            .any(|worker| stop::worker_busy(worker, None))
    {
        Some(MissionActivity::ManagerReview)
    } else if mission.run_at.is_some() && mission.run_at == mission.check_at {
        Some(MissionActivity::Scheduled)
    } else {
        None
    };
    let accepts_reports = mission.status == Status::Active
        || (state == MissionState::Paused
            && manager
                .plan
                .reported_deadline(manager.wake.reported_at, manager.wake.observed_at.is_some())
                .is_some());
    let report = |e: &Entry| {
        if !accepts_reports
            || manager.has_read(mission, e)
            || e.seq > mission.last_line
            || manager.watches.obsolete(e)
        {
            return None;
        }
        // Use the same redaction as the log before collapsing line breaks.
        // A problem can contain diagnostics that belong only in the log.
        let text = match e.kind {
            EntryKind::Problem if e.author == Author::Worker => String::new(),
            EntryKind::Result | EntryKind::Problem => {
                head(&redact_secrets(&one_line(&for_a_model(e))), HEADLINE)
            }
            _ => return None,
        };
        let by = match e.author {
            Author::Worker => e
                .by(&mission.id)
                .strip_prefix('w')
                .and_then(|n| n.parse::<u32>().ok())
                .map_or_else(|| "worker".into(), |n| format!("w{n}")),
            Author::Vapor => "vapor".into(),
            _ => return None,
        };
        let text = if text.trim().is_empty() {
            format!("See log entry {}.", e.seq)
        } else {
            text
        };
        Some(MissionReport {
            seq: e.seq,
            at: e.at,
            kind: e.kind,
            by,
            text,
        })
    };
    let latest = reports.first().and_then(report);
    let earlier = latest.as_ref().and_then(|last| {
        reports
            .get(1)
            .filter(|e| e.seq < last.seq && e.kind != last.kind)
            .and_then(report)
    });
    let review = manager
        .review
        .as_ref()
        .filter(|r| {
            r.brief_revision == mission.brief_revision
                && r.read_through <= mission.read_to
                && r.seq.is_none_or(|seq| seq <= mission.last_line)
        })
        .map(|r| MissionReview {
            headline: head(&redact_secrets(&one_line(&r.headline)), HEADLINE),
            ..r.clone()
        });
    MissionSummary {
        scalable: manager.scalability(mission, objectives.as_ref()),
        review,
        activity,
        latest,
        earlier,
        objectives,
        ..Default::default()
    }
}

/// What the list shows. `asked` says whether a question of this mission is open.
pub fn shown(
    mission: &MissionRecord,
    manager: &Manager,
    asked: bool,
    session: impl Fn(&str) -> Option<SessionState>,
) -> MissionState {
    match mission.status {
        // [missions.stop] The mailbox can close before the manager reads
        // the answer. A later edit can also need approval on a stopped brief.
        Status::Paused
            if asked
                && mission.auto_stop.is_some()
                && (manager.stop.asked.is_some()
                    || manager.stop.outcome == Some(StopOutcome::Finished)) =>
        {
            return MissionState::NeedsYou;
        }
        Status::Paused if !asked && finished_with_sessions(mission, manager, &session) => {
            return MissionState::Done;
        }
        Status::Paused => return MissionState::Paused,
        Status::Archived => return MissionState::Archived,
        Status::Active => {}
    }
    let live = manager.workers.iter().filter(|w| w.holds_place());
    let states: Vec<SessionState> = live
        .filter_map(|w| w.session.as_deref())
        .chain(mission.chat.as_deref())
        .filter_map(session)
        .collect();
    let opens = |w: &Worker| matches!(w.stage, Stage::Opening { asked: true, .. });
    let waits = states.iter().find_map(|state| match state {
        SessionState::WaitingForUsage { until } => Some(*until),
        _ => None,
    });
    let later = |w: &Worker| w.no_usage && matches!(w.stage, Stage::Opening { asked: false, .. });
    let waits = waits.or_else(|| manager.workers.iter().any(later).then_some(None));
    if asked || states.contains(&SessionState::NeedsYou) {
        MissionState::NeedsYou
    } else if manager.turn.is_some()
        || states.contains(&SessionState::Working)
        || manager.workers.iter().any(opens)
    {
        MissionState::Working
    } else if let Some(until) = manager.empty.as_ref().map(|e| e.until).or(waits) {
        MissionState::WaitingForUsage { until }
    } else if manager.pace.waiting {
        MissionState::WaitingForUsage {
            until: manager.pace.until,
        }
    } else if mission.done && mission.auto_stop.is_none() {
        MissionState::Done
    } else if let Some(full) = manager.limit.full {
        MissionState::WaitingForUsage {
            until: Some(full.until),
        }
    } else {
        MissionState::Resting
    }
}

impl<'a> View<'a> {
    fn new_entries(self) -> impl Iterator<Item = &'a Entry> + Clone {
        self.unread
            .iter()
            .filter(move |e| !self.manager.has_read(self.mission, e))
    }

    /// For a selected option the store gives us `[question key, choice]`. The log text
    /// can contain the same words in the question or a typed reply.
    fn answered(&self, key: &str, choice: &str) -> Option<u64> {
        self.unread.iter().rev().find_map(|entry| {
            if entry.seq <= self.manager.heard
                || entry.kind != EntryKind::Answer
                || entry.author != Author::Person
            {
                return None;
            }
            let selected: [&str; 2] = serde_json::from_str(entry.key.as_deref()?).ok()?;
            (selected == [key, choice]).then_some(entry.seq)
        })
    }

    /// The inbox keeps the same key if the daemon stopped before saving this.
    pub fn weaker_queued(self) -> Step {
        let mut step = unchanged(self);
        step.manager.chat.weaker_queued = true;
        step
    }

    /// A look when a new turn can start immediately, as in the simulation.
    pub fn look(self) -> Option<Step> {
        let mut step = self.plan()?;
        if step.manager.turns != self.manager.turns {
            step.manager.charge(self.now);
        }
        Some(step)
    }

    /// Time passed, or something happened. A new turn waits for a place.
    pub fn plan(self) -> Option<Step> {
        let mut work = Work::new(self);
        let decision = self
            .manager
            .decision(self.now, work.active(), self.mission.chat.is_some());
        if work.active() && decision.expired {
            work.report_deadline();
            return work.finish();
        }
        work.tidy();
        work.limit();
        if decision.chat {
            work.chat();
        }
        for i in 0..work.step.manager.workers.len() {
            work.worker(i);
        }
        work.answer();
        work.watch_tick();
        work.stop();
        if work.active() && !decision.blocked {
            work.schedule();
            work.start_workers();
            work.ask();
        }
        work.finish()
    }

    /// Charge a queued turn just before its client starts. If the choice
    /// changed, the next look can choose again with the full budget.
    pub fn begin(self, id: u64) -> Option<Step> {
        let turn = self.manager.turn.as_ref().filter(|t| t.id == id)?;
        if self.manager.blocks_assignments(self.now)
            || self
                .mission
                .auto_stop
                .is_some_and(|policy| policy.expired(self.now))
            || !self.manager.queued
            || self.seen.turn != Some(id)
            || self.mission.status != Status::Active
        {
            return None;
        }
        let login = match &self.seen.room {
            Room::Free(login) if !turn.reserve => login,
            Room::Reserve(login) if turn.reserve && self.manager.may_use_reserve(self.now) => login,
            _ => return None,
        };
        let mut work = Work::new(self);
        if login.id != turn.login
            || self.manager.turn_model(login.client, self.manager.repairs) != Some(turn.model)
            || work.void(turn)
            || work.held_back().is_some()
        {
            return None;
        }
        work.step.manager.charge(self.now);
        work.finish()
    }

    /// What became of the pane that was asked for under `key`.
    pub fn opened(self, key: &str, pane: Pane) -> Option<Step> {
        let mut work = Work::new(self);
        let chat = &mut work.step.manager.chat;
        if let Some(opening) = chat.opening.as_mut().filter(|o| o.key == key) {
            match pane {
                Pane::Asked(_) => {
                    (opening.asked, opening.since) = (true, self.now);
                    // If its pane is closed after this, that is news.
                    (chat.closed, chat.dealt) = (None, false);
                }
                Pane::Started(_) => chat.opening = None,
                Pane::Later(_) => {}
                Pane::Stuck(_) => opening.since = self.now + MINUTE,
                Pane::Never(why) => work.chat_failed(&why),
            }
            return work.finish();
        }
        let active = work.active();
        let workers = &mut work.step.manager.workers;
        let i = workers.iter().position(|w| w.key == key)?;
        let worker = &mut workers[i];
        let extra = self.manager.optional_start(worker);
        // A failed local check on replay says nothing about the earlier
        // request. Keep its place until the session opens or is fenced.
        let pane = if matches!(pane, Pane::Stuck(_) | Pane::Later(_))
            && matches!(worker.stage, Stage::Opening { asked: false, .. })
            && let Some(id) = worker.observed_session()
            && let Some(session) = self.seen.sessions.get(id)
            && !matches!(session.doing, Doing::Closed(_))
        {
            Pane::Asked(id.to_owned())
        } else {
            pane
        };
        match (pane, &mut worker.stage) {
            (Pane::Asked(session), Stage::Opening { since, asked }) => {
                (*asked, *since) = (true, self.now);
                worker.session = Some(session);
            }
            (Pane::Started(session), Stage::Opening { .. }) => {
                worker.stage = Stage::Open;
                worker.session = Some(session);
            }
            // [missions.reserve] A lost reply must settle under its original
            // key. Never downgrade a refused extra to queued ordinary work.
            (Pane::Later(_) | Pane::Stuck(_), Stage::Opening { since, asked }) if extra => {
                *asked = true;
                *since = self.now.saturating_sub(OPENING);
            }
            (Pane::Never(_), Stage::Opening { .. }) if extra => {
                worker.stage = Stage::Ended {
                    why: Why::Stopped,
                    closing: false,
                };
                worker.owes = false;
                let text = format!("Skipped {}. Extra work no longer fits.", worker.name);
                work.line(Author::Vapor, EntryKind::Note, text, None);
            }
            // It opens when the mission goes on.
            (Pane::Never(_), Stage::Opening { asked: false, .. }) if !active => {
                worker.stage = Stage::Queued;
            }
            (Pane::Never(why), Stage::Opening { .. }) => work.failed(i, &why),
            (Pane::Later(why), Stage::Opening { .. }) => {
                worker.no_usage = true;
                work.cant_start(i, &why);
            }
            // The next try has the same key, and begins with a new look at the folder.
            (Pane::Stuck(why), stage @ Stage::Opening { asked: false, .. }) => {
                *stage = Stage::Queued;
                worker.panes -= 1;
                worker.retry_at = self.now + MINUTE;
                work.cant_start(i, &why);
            }
            // The mission came to its limit while Rex opened this pane. Its worker has it.
            (Pane::Asked(session), stage @ Stage::Queued) => {
                *stage = Stage::Opening {
                    since: self.now,
                    asked: true,
                };
                worker.panes += 1;
                worker.session = Some(session);
            }
            // It was stopped while its pane opened. That pane has to close.
            (Pane::Asked(session) | Pane::Started(session), Stage::Ended { .. }) => {
                worker.session = Some(session);
            }
            (Pane::Never(_), Stage::Ended { why, closing }) if *closing => {
                *closing = false;
                if matches!(why, Why::Again | Why::Archived) {
                    worker.stage = Stage::Queued;
                }
            }
            _ => {}
        }
        work.finish()
    }

    /// A turn of the manager is over. An answer counts as a whole or not at all.
    pub fn ended(self, id: u64, outcome: Outcome) -> Option<Step> {
        let turn = self.manager.turn.as_ref().filter(|t| t.id == id)?;
        let mut work = Work::new(self);
        if work.active() && self.manager.expired(self.now) {
            work.report_deadline();
            return work.finish();
        }
        // A signal or timer can become due while the manager is thinking,
        // even before the daemon has made its next regular pass.
        work.watch_tick();
        work.step.manager.turn = None;
        if work.active() {
            // A new decision invalidates the answer. A failed attempt still
            // counts toward the warning and the delay between retries.
            let stale = work.void(turn)
                || (!work.step.lines.is_empty() && self.manager.voided < VOIDED)
                || (matches!(&outcome, Outcome::Answer(answer, _) if answer.done)
                    && (!work.step.lines.is_empty()
                        || self.unread.iter().any(|e| {
                            e.seq > turn.read
                                && (peer_message(e)
                                    || (e.seq > self.manager.watches.ignore_through
                                        && watch_message(e)))
                        })));
            if stale {
                work.retry_turn();
            }
            match outcome {
                Outcome::Limit => {}
                Outcome::Failed(why) => work.trouble(turn, why),
                Outcome::Answer(..) if stale => {}
                Outcome::Answer(answer, next) => {
                    if let Err(why) = work.apply(turn, &answer, next) {
                        work = Work::new(self);
                        work.step.manager.turn = None;
                        work.trouble(turn, why);
                    } else {
                        work.stop();
                    }
                }
            }
        }
        work.finish()
    }

    /// The chat or the person asks for something. Returns the name of a worker that starts.
    pub fn act(self, by: &Author, act: &Act) -> Result<(Step, Option<String>), String> {
        let mut work = Work::new(self);
        if matches!(act, Act::Scale { .. }) {
            return Err("Only a manager answer can offer extra work.".into());
        }
        if self.manager.blocks_assignments(self.now)
            && matches!(act, Act::Start { .. } | Act::Tell { .. })
        {
            return Err(
                "This mission is waiting for its wake source or has reached its report time."
                    .into(),
            );
        }
        let name = work.act(by, act)?;
        // [missions.stop] Reconcile a provisional answer against a changed
        // report. Once published, the report keeps its date and actions
        // until someone assigns new work. A repeated rule adds no line.
        let invalidates_answer = match act {
            Act::Finding { state, .. } => {
                *state == vapor_proto::missions::Disposition::Open
                    || (work.active() && work.step.done)
            }
            Act::Start { .. } | Act::Tell { .. } | Act::Wait { .. } | Act::Repair { .. } => true,
            Act::Track { key, .. } => work
                .step
                .manager
                .watches
                .objectives
                .get(key)
                .is_some_and(watches::Objective::open),
            _ => false,
        };
        if invalidates_answer && !work.step.lines.is_empty() {
            match act {
                Act::Finding { .. } | Act::Repair { .. } => {
                    work.step.manager.request_check(self.mission, self.now)
                }
                Act::Track { key, .. } => work.review_objective(key),
                _ => {}
            }
            work.retire_completion();
        }
        let step = work.finish().ok_or(NO_CHANGE)?;
        Ok((step, name))
    }

    /// A resumed worker and a follow-up use the session's directory. New
    /// workers use the mission's current folder, or a new Git worktree.
    fn folder_free(&self, workers: &[Worker], index: usize) -> bool {
        let place = |worker: &Worker| {
            let session = self.seen.sessions.get(worker.observed_session()?)?;
            session.elsewhere.as_ref()
        };
        let here = place(&workers[index]);
        match here {
            Some((_, true)) => return false,
            None => match self.seen.folder {
                Folder::Own => return true,
                Folder::Shared { taken: true } => return false,
                Folder::Shared { taken: false } => {}
            },
            _ => {}
        }
        let pending = |w: &Worker| matches!(w.stage, Stage::Opening { asked: false, .. });
        !workers.iter().enumerate().any(|(i, worker)| {
            // Several starts planned for separate worktrees can now share
            // one directory. Let the first open and the others wait.
            if i == index || (i > index && pending(worker) && pending(&workers[index])) {
                return false;
            }
            place(worker).map(|p| &p.0) == here.map(|p| &p.0)
                && worker.uses_folder(&self.seen.sessions)
        })
    }

    /// What the stored record asks for outside the store.
    pub fn todo(self) -> Vec<Do> {
        let View {
            mission,
            manager,
            now,
            ..
        } = self;
        let may_open = mission.status == Status::Active && !manager.expired(now) && self.seen.rex;
        let new_work = !manager.blocks_assignments(now)
            && manager.limit.full.is_none()
            && !self.uncounted(manager);
        let mut todo = Vec::new();
        if let Some(pane) = &manager.chat.opening {
            let key = pane.key.clone();
            let session = mission.chat.clone().filter(|_| !pane.fresh);
            if pane.asked && passed(now, pane.since, OPENING) {
                todo.push(Do::Settle { key, session });
            } else if !pane.asked
                && manager.automatic_chat(mission)
                && may_open
                && now >= pane.since
            {
                todo.push(Do::OpenChat { key, session });
            }
        }
        if manager.chat.closing
            && let Some(chat) = &mission.chat
        {
            todo.push(Do::Close {
                session: chat.clone(),
            });
        }
        for (i, worker) in manager.workers.iter().enumerate() {
            let (key, session) = (worker.key.clone(), worker.session.clone());
            match &worker.stage {
                Stage::Opening { asked: false, .. }
                    if manager.optional_start(worker)
                        && self.extra_login(&worker.name).is_none() =>
                {
                    todo.push(Do::Settle { key, session });
                }
                Stage::Opening { asked: false, .. }
                    if may_open
                        && !manager.blocks_assignments(now)
                        && self.folder_free(&manager.workers, i) =>
                {
                    todo.push(Do::Open {
                        key,
                        worker: worker.name.clone(),
                        session,
                    })
                }
                // Vapor may have asked for it, and stopped before it could note that.
                Stage::Opening { asked: false, .. } if mission.status != Status::Active => {
                    todo.push(Do::Settle { key, session });
                }
                Stage::Opening { since, asked: true } if passed(now, *since, OPENING) => {
                    todo.push(Do::Settle { key, session });
                }
                Stage::Ended { closing: true, .. } => todo.push(match session {
                    Some(session)
                        if worker.tell.as_ref().is_some_and(|t| t.claimed)
                            && self
                                .seen
                                .sessions
                                .get(&session)
                                .is_none_or(|s| matches!(s.doing, Doing::Closed(_))) =>
                    {
                        continue;
                    }
                    Some(session) => Do::Close { session },
                    // It was stopped before Rex answered.
                    None => Do::Settle { key, session },
                }),
                Stage::Open if mission.status == Status::Active && new_work && worker.owes => {
                    if let (Some(session), Some(tell)) = (&worker.session, &worker.tell)
                        && self.folder_free(&manager.workers, i)
                        && !tell.claimed
                        && !tell.delivered
                        && !tell.uncertain
                        && tell.at.is_some_and(|at| !passed(now, at, TYPED))
                        && let Some(seen) = self.seen.sessions.get(session)
                        && matches!(seen.doing, Doing::Idle { .. })
                        && seen.turn.as_ref().map(|(id, _)| id) == tell.after.as_ref()
                    {
                        todo.push(Do::Type {
                            session: session.clone(),
                            key: tell.key.clone(),
                            text: tell.text.clone(),
                        });
                    }
                }
                _ => {}
            }
        }
        todo
    }
}

/// The person closed the whole Rex group. Every mission pauses, and one of them asks for all
/// of them whether they go on. Returns the steps to store. Call it again until there are none.
pub fn group(missions: &[View<'_>]) -> Vec<(String, Step)> {
    let any = |group| missions.iter().any(|v| v.manager.group == Some(group));
    let heard = |words| {
        let asked = |v: &&View<'_>| v.manager.group == Some(Group::Asked);
        let mut asked = missions.iter().filter(asked);
        asked.any(|v| v.answered(GROUP, words).is_some())
    };
    let (closed, before) = (any(Group::Closed), any(Group::Asked));
    let (go, stay) = (heard(RESUME_ALL), heard(LEAVE_THEM));
    let mut steps = Vec::new();
    let finish = |work: Work<'_>| {
        let id = work.view.mission.id.clone();
        work.finish().map(|step| (id, step))
    };
    if closed && !before {
        let active = |v: &&View<'_>| v.mission.status == Status::Active;
        for view in missions.iter().filter(active) {
            let mut work = Work::new(*view);
            work.group_closed();
            steps.extend(finish(work));
        }
        if !steps.is_empty() {
            return steps;
        }
    }
    // Each mission commits separately. Leave the answer available for a retry
    // until a fresh read shows every other mission has acted on it.
    let mut answered = Vec::new();
    let mut asked = before;
    for view in missions {
        let mut work = Work::new(*view);
        match view.manager.group {
            None => continue,
            Some(_) if go || stay => {
                let answer = view
                    .answered(GROUP, RESUME_ALL)
                    .max(view.answered(GROUP, LEAVE_THEM));
                if go && view.mission.status == Status::Paused {
                    // The next look takes the flag away and brings the chat back.
                    work.step.status = Status::Active;
                    work.step.manager.look_at = Some(view.now);
                    let text = "The person resumed every mission.";
                    work.line(Author::Person, EntryKind::Note, text.into(), None);
                } else if go && view.mission.status == Status::Active && answer.is_none() {
                    // Already resumed. Leave the flag for Work::back.
                    continue;
                } else {
                    work.step.manager.group = None;
                }
                if let Some(seq) = answer {
                    work.step.manager.heard = seq;
                    answered.extend(finish(work));
                    continue;
                }
            }
            Some(_) => {
                work.step.manager.group = Some(Group::Asked);
                if !asked {
                    asked = true;
                    work.step.asks.push(Question {
                        key: GROUP.into(),
                        question: "You closed the Missions group in Rex, so all missions are \
                                   paused. Do they go on?"
                            .into(),
                        choices: vec![RESUME_ALL.into(), LEAVE_THEM.into()],
                        expires: None,
                    });
                }
            }
        }
        steps.extend(finish(work));
    }
    if steps.is_empty() { answered } else { steps }
}

/// One step in the making.
struct Work<'a> {
    view: View<'a>,
    step: Step,
    /// What the turn that is wanted waits for.
    wait: Option<Secs>,
}

impl<'a> Work<'a> {
    fn new(view: View<'a>) -> Self {
        let mut step = unchanged(view);
        // A command can arrive between the receipt and the next look.
        for worker in &mut step.manager.workers {
            // [missions.recover] A stale composer is not proof of non-delivery.
            // Retire the attempted words and report the uncertainty in the
            // same save. Leave a timeout's close in flight. Rex can show the
            // pane before it closes, and later words belong to its successor.
            if let Some(tell) = worker.tell.take_if(|tell| tell.uncertain) {
                let name = &worker.name;
                step.lines.push(Line {
                    author: Author::Vapor,
                    kind: EntryKind::Problem,
                    text: format!(
                        "Vapor couldn't confirm that {name} received its instruction. \
                         Check its work before sending the instruction again."
                    ),
                    session: worker.session.clone(),
                    key: None,
                });
                worker.owes = false;
                if !tell.later.is_empty() {
                    worker.tell = Some(Tell {
                        text: tell.later,
                        ..Tell::default()
                    });
                }
            }
            if let Some(tell) = &mut worker.tell
                && !tell.later.is_empty()
                && !tell.pending(&worker.stage, view.now)
            {
                tell.include_later();
            }
        }
        Self {
            view,
            step,
            wait: None,
        }
    }

    fn active(&self) -> bool {
        self.step.status == Status::Active
    }

    fn line(&mut self, author: Author, kind: EntryKind, text: String, session: Option<String>) {
        self.step.lines.push(Line {
            author,
            kind,
            text,
            session,
            key: None,
        });
    }

    fn vapor(&mut self, kind: EntryKind, i: usize, text: String) {
        let session = self.step.manager.workers[i].session.clone();
        self.line(Author::Vapor, kind, text, session);
    }

    fn seen(&self, session: Option<&String>) -> Option<&'a SeenSession> {
        self.view.seen.sessions.get(session?)
    }

    /// Takes over what others changed in the record since the last step.
    fn tidy(&mut self) {
        self.remember_decisions();
        self.retire_failure_questions();
        let View {
            mission, seen, now, ..
        } = self.view;
        let m = &mut self.step.manager;
        if mission.status == Status::Active {
            m.check_repairs(now);
        }
        if let Some(status) = m.before_hourly_wait.take()
            && self.step.status_line == HOURLY_WAIT
        {
            self.step.status_line = status;
        }
        if mission.check_at != m.check_at && mission.check_at != mission.run_at {
            m.look_at = mission.check_at.or(m.look_at);
        }
        // [missions.start-once] The first due worker already has its assignment.
        // Leave the manager asleep until an entry requests a review.
        if m.look_at.is_none() && mission.run_at.is_some() && mission.effort.is_some() {
            m.look_at = Some(now + 7 * DAY);
        }
        // An older manager could request a long quiet wait even with an
        // unresolved obstacle. Bound that wait on the first scheduler pass.
        if m.watches.needs_review()
            && let Some(at) = &mut m.look_at
        {
            *at = (*at).min(now.saturating_add(DAY));
        }
        if m.look_at.is_none_or(|at| {
            at > now + FURTHEST
                && Some(at) != mission.run_at
                && Some(at) != m.watches.earlier
                && at > now.saturating_add(m.watches.review_days(mission.run_at.is_some()) * DAY)
        }) {
            m.look_at = Some(now);
        }
        if let Some(turn) = self.view.manager.turn.as_ref() {
            if self.void(turn) {
                self.retry_turn();
            } else if seen.turn != Some(turn.id) {
                // The daemon stopped in the middle of the turn. It changed nothing.
                self.step.manager.turn = None;
            }
        }
        if mission.status != Status::Archived {
            self.back();
        }
    }

    /// The person brought the mission back. If its chat was closed with it, the chat comes
    /// back too. The chat of a paused mission opens only when the person wants to see it.
    fn back(&mut self) {
        let chat = self.seen(self.view.mission.chat.as_ref());
        let closed = chat.is_none_or(|s| matches!(s.doing, Doing::Closed(_)));
        let active = self.active();
        let m = &mut self.step.manager;
        let back = m.archived || (active && m.group.is_some());
        // Vapor's own close may still be under way.
        if !back || (m.chat.closing && !closed) {
            return;
        }
        (m.archived, m.chat.closing) = (false, false);
        m.chat.dealt = closed;
        if !active {
            return;
        }
        if m.group.take() == Some(Group::Asked) {
            self.step.withdraw.push(GROUP.into());
        }
        if closed {
            m.chat.tries = 0;
            m.chat.failure = None;
            self.open_chat();
        }
    }

    fn chat(&mut self) {
        let now = self.view.now;
        let session = self.seen(self.view.mission.chat.as_ref());
        let active = self.active();
        let chat = &mut self.step.manager.chat;
        let doing = session.map(|s| &s.doing);
        remember_old_turn(session, &mut chat.turn);
        if let Some((id, _)) = session.and_then(|s| s.turn.as_ref())
            && chat.turn.as_ref() != Some(id)
        {
            chat.failure = None;
            chat.tries = 0;
            chat.turn = Some(id.clone());
        }
        // Its pane opened, whatever became of it since.
        if !matches!(doing, None | Some(Doing::Opening)) {
            chat.opening = chat.opening.take().filter(|opening| !opening.asked);
        }
        let how = match doing {
            None => {
                chat.closing = false;
                return;
            }
            Some(Doing::Closed(how)) => how,
            Some(Doing::Opening) => return,
            // Vapor closes it itself, so that is no news.
            Some(_) if chat.closing => {
                chat.dealt = true;
                return;
            }
            Some(_) => {
                // The person may have reopened the chat while its next try waited.
                chat.opening = None;
                (chat.closed, chat.dealt) = (None, false);
                return;
            }
        };
        chat.closing = false;
        let since = *chat.closed.get_or_insert(now);
        if chat.dealt || self.step.status == Status::Archived {
            return;
        }
        match how {
            How::Person if !passed(now, since, UNDO) => {}
            How::Person => {
                chat.dealt = true;
                self.step.status = Status::Archived;
                let text = "The person closed the chat, so this mission is archived.";
                self.line(Author::Person, EntryKind::Note, text.into(), None);
            }
            How::Group => {
                chat.dealt = true;
                self.group_closed();
            }
            How::Quit => chat.dealt = true,
            How::LaunchFailed(why) | How::StartTimedOut { why, .. } | How::Crashed(why)
                if active =>
            {
                self.chat_failed(why)
            }
            How::Lost if active => {
                chat.dealt = true;
                self.open_chat();
            }
            // A paused mission starts nothing. It deals with this when it goes on.
            How::LaunchFailed(_) | How::StartTimedOut { .. } | How::Crashed(_) | How::Lost => {}
        }
    }

    fn chat_failed(&mut self, why: &str) {
        let chat = &mut self.step.manager.chat;
        // Settlement and the session record can both report the same failed opening.
        chat.dealt = true;
        chat.opening = None;
        chat.tries = chat.tries.saturating_add(1);
        if self.step.status == Status::Archived {
            return;
        }
        let cause = failure_reason(why);
        chat.failure = Some(cause.clone());
        if chat.tries == CHAT_FAILURES {
            self.line(
                Author::Vapor,
                EntryKind::Problem,
                format!("The mission chat failed {CHAT_FAILURES} times. Vapor will retry. Last error: {cause}"),
                self.view.mission.chat.clone(),
            );
        }
        self.open_chat();
    }

    /// [missions.recover] Try the conversation once. Further failures get a
    /// fresh chat with the same capped delay as a worker's retries.
    fn open_chat(&mut self) {
        // [missions.start-once] Reopening a watch must not start a client.
        if !self.step.manager.automatic_chat(self.view.mission) {
            return;
        }
        let chat = &mut self.step.manager.chat;
        chat.panes += 1;
        chat.opening = Some(ChatPane {
            // The chat's first session is `<mission>-chat`.
            key: format!("{}-chat-{}", self.view.mission.id, chat.panes + 1),
            since: retry_at(self.view.now, chat.tries),
            asked: false,
            fresh: chat.tries >= CHAT_FAILURES - 1 || self.view.mission.chat.is_none(),
        });
    }

    fn group_closed(&mut self) {
        if self.active() {
            self.step.status = Status::Paused;
            self.step.manager.group = Some(Group::Closed);
            let text = "The person closed the whole Missions group in Rex, so every mission is \
                        paused.";
            self.line(Author::Person, EntryKind::Note, text.into(), None);
        }
    }

    fn worker(&mut self, i: usize) {
        let seen = self.view.seen;
        let worker = &mut self.step.manager.workers[i];
        let session = worker.session.as_ref().and_then(|id| seen.sessions.get(id));
        remember_old_turn(session, &mut worker.reported);
        let doing = session.map(|s| &s.doing);
        match &mut worker.stage {
            Stage::Queued if session.is_some_and(SeenSession::open) => {
                // A manual resume opens a conversation without a prompt. A
                // first start already has the brief and needs only later words.
                if worker.ran {
                    worker.keep_words();
                    worker.tell = worker.say.take().map(|text| Tell {
                        text,
                        ..Tell::default()
                    });
                }
                worker.owes = !worker.ran;
                worker.stage = Stage::Open;
            }
            Stage::Queued | Stage::Opening { asked: false, .. } => return,
            Stage::Opening { .. } => match doing {
                // `todo` settles it when it takes too long.
                None | Some(Doing::Opening) => return,
                Some(_) => worker.stage = Stage::Open,
            },
            // The result can arrive before the wrapper's acknowledgement.
            // Keep the preceding turn as the boundary until the claim settles.
            Stage::Open if worker.tell.as_ref().is_some_and(|t| t.claimed) => return,
            Stage::Open => {}
            Stage::Ended { why, closing } => {
                let gone = matches!(doing, None | Some(Doing::Closed(_)));
                if *closing && gone && worker.session.is_some() {
                    // Keep an archive busy until its last claim settles, even
                    // when the pane has already closed.
                    if *why == Why::Again {
                        if worker.tell.as_ref().is_some_and(|t| t.claimed) {
                            return;
                        }
                        if worker.tell.is_some() {
                            worker.keep_words();
                        }
                        // An uncertain receipt can retire the last instruction
                        // after Vapor asked Rex to close this pane.
                        worker.stage = if worker.ran && worker.say.is_none() {
                            Stage::Ended {
                                why: Why::Failed,
                                closing: false,
                            }
                        } else {
                            Stage::Queued
                        };
                        // Record the old pane's answer before a failed reopen
                        // can mistake it for completion of the next prompt.
                        if let Some(session) = session {
                            self.report(i, session);
                        }
                    } else {
                        *closing = false;
                    }
                } else if !*closing && session.is_some_and(SeenSession::open) {
                    // Reopening an idle pane doesn't restart its old assignment.
                    if matches!(doing, Some(Doing::Idle { .. })) {
                        worker.owes = false;
                    }
                    worker.stage = Stage::Open;
                }
                return;
            }
        }
        let Some(session) = session else {
            // [missions.stop] A missing session after a finished pause is not
            // another assignment. Keep observing it for a late report.
            if worker.ran
                && worker.session.is_some()
                && worker.say.is_none()
                && finished(self.view.mission, self.view.manager)
            {
                return;
            }
            return self.failed(i, "Vapor has no record of its session");
        };
        if session.open() {
            worker.ran = true;
            worker.say = None;
        }
        if let Some(tell) = &mut worker.tell
            && tell.delivered
        {
            // End the timeout and save the receipt in this step. The inbox
            // retains it for only a week, and a worker can wait longer.
            tell.at = None;
            worker.owes = true;
        }
        self.report(i, session);
        self.silence(i, session);
        self.landing(i, session);
        match &session.doing {
            Doing::Idle { .. } => self.tell(i, session),
            Doing::Closed(how) => self.closed(i, how),
            Doing::Opening | Doing::Working | Doing::Asking | Doing::WaitingForUsage => {}
        }
    }

    /// Writes a finished turn into the log, once.
    fn report(&mut self, i: usize, session: &SeenSession) {
        let worker = &mut self.step.manager.workers[i];
        let Some((turn, answer)) = &session.turn else {
            return;
        };
        if worker.reported.as_ref() == Some(turn) {
            return;
        }
        let own = worker.wrote_result || self.view.unread.iter().any(|e| worker.wrote(e));
        match session.doing {
            Doing::Closed(_) => {}
            Doing::Idle { since } if passed(self.view.now, since, REST) => {}
            // A follow-up can start before the rest ends. Account for the worker's
            // own result before typing, so it cannot hide the next turn's answer.
            Doing::Idle { .. } if own && worker.tell.is_some() => {}
            _ => return,
        }
        worker.expect_result(self.view.mission.last_line);
        worker.reported = Some(turn.clone());
        // The worker may have finished and lost its pane between two looks.
        // Settle the instruction before deciding whether to reopen the pane.
        if worker
            .tell
            .as_ref()
            .is_some_and(|tell| tell.delivered && tell.after.as_ref() != Some(turn))
        {
            worker.tell = None;
        }
        worker.owes = worker
            .tell
            .as_ref()
            .is_some_and(|tell| tell.delivered || tell.at.is_some());
        worker.failure = None;
        worker.failed = 0;
        worker.retry_at = 0;
        if !own {
            let id = worker.session.clone();
            let text = match answer.trim() {
                "" => "It finished without an answer.".into(),
                answer => head(answer, RESULT),
            };
            self.step.lines.push(Line {
                author: Author::Worker,
                kind: EntryKind::Result,
                text,
                key: id.as_ref().map(|id| format!("turn/{id}/{turn}")),
                session: id,
            });
        }
    }

    fn silence(&mut self, i: usize, session: &SeenSession) {
        let worker = &mut self.step.manager.workers[i];
        // An idle one that never began owes its work too.
        let works = match session.doing {
            Doing::Working | Doing::Opening => true,
            Doing::Idle { .. } => worker.owes && worker.tell.as_ref().is_none_or(|t| t.delivered),
            _ => false,
        };
        let silent = works && session.silent >= SILENT;
        if silent && !worker.silent {
            let text = format!("{} has been silent for 20 minutes.", worker.name);
            self.vapor(EntryKind::Problem, i, text);
        }
        self.step.manager.workers[i].silent = silent;
    }

    fn landing(&mut self, i: usize, session: &SeenSession) {
        let worker = &mut self.step.manager.workers[i];
        let key = session.landing.as_ref().map(|(key, _)| key.clone());
        // When it is fixed and then fails in the same way, that is news again.
        let before = std::mem::replace(&mut worker.landing, key);
        if let Some((_, text)) = &session.landing
            && worker.landing != before
        {
            let text = format!("{}: {text}", worker.name);
            self.vapor(EntryKind::Problem, i, text);
        }
    }

    /// Types waiting text into an idle worker. If that starts no turn, its pane closes and
    /// opens again with the text as the first prompt.
    fn tell(&mut self, i: usize, session: &SeenSession) {
        let now = self.view.now;
        let turn = session.turn.as_ref().map(|(id, _)| id.clone());
        let ready = self.active()
            && !self.step.manager.blocks_assignments(now)
            && !self.view.uncounted(&self.step.manager);
        let ready = ready && self.view.folder_free(&self.step.manager.workers, i);
        let ready = ready && self.pace_slot(i);
        let manager = &mut self.step.manager;
        let ready = ready && manager.limit.full.is_none();
        let worker = &mut manager.workers[i];
        let ready = ready && now >= worker.retry_at;
        let Some(tell) = &mut worker.tell else {
            return;
        };
        if tell.delivered {
            return;
        }
        match tell.at {
            // A different turn ran before delivery. Keep the same inbox key and
            // give the wrapper time to type at this new prompt.
            Some(_) if turn.is_some() && tell.after != turn => {
                tell.after = turn;
                tell.at = Some(now);
                worker.owes = true;
            }
            // Text that started nothing waits, and leaves the folder to others.
            Some(at) if !ready && passed(now, at, TYPED) => worker.owes = false,
            _ if !ready => {}
            Some(at) if !passed(now, at, TYPED) => {}
            None if can_be_typed(&tell.text) => {
                manager.told += 1;
                tell.at = Some(now);
                tell.after = turn;
                tell.key = format!("mission/{}/{}", self.view.mission.id, manager.told);
                worker.owes = true;
                worker.expect_result(self.view.mission.last_line);
            }
            _ => {
                // Keep the key until the old pane has closed. A late receipt
                // can remove these words from the next prompt.
                worker.stage = Stage::Ended {
                    why: Why::Again,
                    closing: true,
                };
            }
        }
    }

    fn closed(&mut self, i: usize, how: &How) {
        let extra = self.step.manager.workers[i].optional && self.step.manager.workers[i].owes;
        let worker = &mut self.step.manager.workers[i];
        let (name, owes) = (worker.name.clone(), worker.owes);
        let why = match how {
            How::Person => Why::Closed,
            How::Group => Why::Group,
            How::LaunchFailed(why) => return self.failed(i, why),
            How::Quit if owes && worker.tell.as_ref().is_none_or(|t| t.delivered) => Why::Finished,
            // Nothing is lost when its work was done.
            _ if !owes && worker.tell.is_none() => Why::Finished,
            How::StartTimedOut { why, unsent } => {
                // Registration can precede the timeout by a minute. Restore the
                // opening's prompt before keep_words adds any later instruction.
                if let Some(prompt) = unsent {
                    worker.say = Some(prompt.clone());
                } else if worker.reported.is_none() {
                    worker.ran = false;
                }
                self.failed(i, why);
                let worker = &mut self.step.manager.workers[i];
                if worker.failed == 1 {
                    worker.retry_at = self.view.now.saturating_add(RETRY_DELAY);
                }
                return;
            }
            How::Crashed(why) => return self.failed(i, why),
            How::Lost if extra => return self.failed(i, "the optional worker lost its pane"),
            // It goes on where it was, or with what it was told.
            How::Quit | How::Lost => {
                worker.keep_words();
                worker.stage = Stage::Queued;
                return;
            }
        };
        (worker.tell, worker.owes) = (None, false);
        worker.stage = Stage::Ended {
            why,
            closing: false,
        };
        match how {
            How::Person => {
                let session = worker.session.clone();
                let text = format!("The person closed {name}. Ask before its work starts again.");
                self.line(Author::Person, EntryKind::Decision, text, session);
            }
            How::Group => self.group_closed(),
            How::Quit if owes => {
                let text = format!("{name} ended without finishing its work.");
                self.vapor(EntryKind::Problem, i, text);
            }
            _ => {}
        }
    }

    /// The manager hears of it once, and may choose another model or another way.
    fn cant_start(&mut self, i: usize, why: &str) {
        let worker = &mut self.step.manager.workers[i];
        // A later check can find a different obstacle without needing another manager turn.
        let why = failure_reason(why);
        worker.start_wait = Some(why.clone());
        if std::mem::replace(&mut worker.silent, true) {
            return;
        }
        let (name, why) = (&worker.name, why.trim_end_matches('.'));
        let text = format!("{name} can't start yet: {why}. Vapor keeps trying.");
        self.vapor(EntryKind::Problem, i, text);
    }

    /// [missions.recover] Retry once. A second failure belongs to the manager.
    fn failed(&mut self, i: usize, why: &str) {
        if self.step.manager.workers[i].optional {
            let worker = &mut self.step.manager.workers[i];
            worker.stage = Stage::Ended {
                why: Why::Failed,
                closing: false,
            };
            worker.owes = false;
            worker.failure = Some(failure_reason(why));
            if worker.ran {
                let text = format!(
                    "{} couldn't finish the extra work. Review it before another attempt.",
                    worker.name
                );
                self.vapor(EntryKind::Problem, i, text);
            } else {
                // A reservation is optional. Its expiry or refusal must not
                // wake the manager or move the next scheduled review.
                let text = format!("Skipped {}. The extra pass did not start.", worker.name);
                self.vapor(EntryKind::Note, i, text);
            }
            return;
        }
        let when = if self.active() {
            ""
        } else {
            " when the mission goes on"
        };
        let worker = &mut self.step.manager.workers[i];
        worker.failed = worker.failed.saturating_add(1);
        worker.start_wait = None;
        let why = failure_reason(why);
        worker.failure = Some(why.clone());
        worker.retry_at = retry_at(self.view.now, worker.failed);
        worker.keep_words();
        let (name, why) = (worker.name.clone(), why.trim_end_matches('.'));
        if worker.failed < WORKER_FAILURES {
            worker.stage = Stage::Queued;
            let text = format!("{name} failed: {why}. Vapor opens it again{when}.");
            self.vapor(EntryKind::Note, i, text);
        } else {
            worker.stage = Stage::Ended {
                why: Why::Failed,
                closing: false,
            };
            let text = format!(
                "{name} failed again: {why}. Its manager will review the failure before another attempt."
            );
            self.vapor(EntryKind::Problem, i, text);
        }
    }

    fn answer(&mut self) {
        if let Some(seq) = self.view.answered(FAILING, PAUSE) {
            self.step.manager.heard = seq;
            if self.active() {
                self.step.status = Status::Paused;
            }
        }
    }

    /// Starts a worker with the mission's brief when its time comes. Several missed times
    /// make one run.
    fn schedule(&mut self) {
        let View { mission, now, .. } = self.view;
        let (Some(every), Some(run_at)) = (mission.every_secs, mission.run_at) else {
            return;
        };
        if run_at > now {
            return;
        }
        let every = every.max(MINUTE);
        self.step.run_at =
            Some(run_at.saturating_add(((now - run_at) / every + 1).saturating_mul(every)));
        if !self.step.manager.plan.judge
            && self.step.manager.look_at == Some(run_at)
            && !self.step.manager.watches.needs_review()
        {
            self.step.manager.look_at = self.step.run_at;
        }
        // [missions.stop] A final report waiting for the chat must not cost
        // another scheduled check. Keep the next tick if the brief changes.
        if self.chat_holds_result() {
            return;
        }
        if self.step.manager.plan.judge {
            let manager = &mut self.step.manager;
            if manager.turn.is_none() && !manager.wake.judging {
                manager.wake.judging = true;
                manager.wake.reason =
                    "Scheduled check. Start work only for an actionable change.".into();
                manager.look_at = Some(now);
            }
            return;
        }
        let model = model_for(&mission.models, Some(self.view.seen.usual));
        if model == Family::DeepSeek {
            self.line(
                Author::Vapor,
                EntryKind::Problem,
                "DeepSeek Flash is unavailable. Choose another model for this schedule.".into(),
                None,
            );
            return;
        }
        for i in 0..self.step.manager.workers.len() {
            let worker = &self.step.manager.workers[i];
            if !worker.scheduled || worker.ended() {
                continue;
            }
            // A follow-up can be waiting for the folder even after the
            // previous result has been recorded.
            if worker.tell.is_some() || !self.at_rest(i) {
                let text = format!("{} isn't done yet, so Vapor skips this run.", worker.name);
                self.vapor(EntryKind::Note, i, text);
                return;
            }
            self.end(i, Why::MadeRoom);
        }
        let name = self.hire(model, mission.effort, &mission.brief, true);
        let effort = mission
            .effort
            .map_or(String::new(), |e| format!(" at {} effort", e.name()));
        let text = format!("Queued {name} on schedule with {}{effort}.", model.name());
        self.line(Author::Vapor, EntryKind::Decision, text, None);
    }

    fn hire(
        &mut self,
        model: Family,
        effort: Option<Effort>,
        brief: &str,
        scheduled: bool,
    ) -> String {
        let manager = &mut self.step.manager;
        manager.hired += 1;
        let name = format!("w{}", manager.hired);
        manager.workers.push(Worker {
            name: name.clone(),
            model,
            effort: effort.filter(|e| e.is_step()),
            weaker: None,
            brief: brief.into(),
            scheduled,
            optional: false,
            stage: Stage::Queued,
            key: String::new(),
            panes: 0,
            session: None,
            ran: false,
            say: None,
            tell: None,
            owes: false,
            failed: 0,
            failure: None,
            retry_at: 0,
            reported: None,
            result_after: 0,
            wrote_result: false,
            silent: false,
            start_wait: None,
            no_usage: false,
            landing: None,
        });
        name
    }

    /// Ends a worker and closes its pane, if it has one.
    fn end(&mut self, i: usize, why: Why) {
        let worker = &mut self.step.manager.workers[i];
        if why != Why::Again {
            worker.tell = None;
        }
        worker.owes = false;
        worker.stage = Stage::Ended {
            why,
            // The daemon may have asked for the pane of one that can't start, and stopped before
            // it could note that.
            closing: worker.holds_place() || worker.silent,
        };
    }

    fn at_rest(&self, i: usize) -> bool {
        let worker = &self.step.manager.workers[i];
        worker.rests(self.seen(worker.session.as_ref()))
    }

    /// Opens a pane for every worker that waits, as long as there are places.
    fn start_workers(&mut self) {
        let manager = &self.step.manager;
        let held = manager.limit.full.is_some() || self.view.uncounted(manager);
        if !self.view.seen.rex || held {
            return;
        }
        loop {
            let workers = &self.step.manager.workers;
            let Some(i) = (0..workers.len()).find(|&i| {
                let worker = &workers[i];
                worker.stage == Stage::Queued
                    && worker.retry_at <= self.view.now
                    && self.view.folder_free(workers, i)
            }) else {
                return;
            };
            if !self.pace_slot(i) {
                return;
            }
            let open = workers.iter().filter(|w| w.holds_place()).count();
            if open >= self.view.mission.max_workers.max(1) as usize {
                return self.make_room();
            }
            let worker = &mut self.step.manager.workers[i];
            if !worker.ran {
                worker.add_to_brief();
            }
            worker.panes += 1;
            worker.key = format!("{}-{}", self.view.mission.id, worker.name);
            if worker.panes > 1 {
                worker.key += &format!("-{}", worker.panes);
            }
            worker.owes = true;
            worker.no_usage = false;
            worker.expect_result(self.view.mission.last_line);
            worker.stage = Stage::Opening {
                since: self.view.now,
                asked: false,
            };
        }
    }

    /// Closes a worker that is done, once the manager has read its result.
    fn make_room(&mut self) {
        if let Some(i) = self.finished_slot(false) {
            self.end(i, Why::MadeRoom);
        }
    }

    fn finished_slot(&self, extra: bool) -> Option<usize> {
        let workers = &self.step.manager.workers;
        let closes = |w: &Worker| w.ended() && w.holds_place();
        // A result of this very step is in the log at the next look.
        if workers.iter().any(closes) || !self.step.lines.is_empty() {
            return None;
        }
        let news = |w: &Worker, e: &Entry| e.kind == EntryKind::Result && e.session == w.session;
        workers.iter().enumerate().position(|(i, w)| {
            let read = (w.scheduled && !extra) || !self.view.new_entries().any(|e| news(w, e));
            read && (!extra || w.reported.is_some()) && w.tell.is_none() && self.at_rest(i)
        })
    }

    /// Whether an entry asks for a turn of the manager.
    fn wakes(&self, e: &Entry) -> bool {
        if self.step.manager.watches.obsolete(e) {
            return false;
        }
        match e.kind {
            // The first check is for the first brief.
            EntryKind::Brief => e.seq > 1,
            EntryKind::Answer if limit::settles(e) => false,
            EntryKind::Answer | EntryKind::Message | EntryKind::Problem => {
                e.author != Author::Manager
            }
            // [missions.stop] A progress report stays in the log across a
            // resume. It must not wake a quiet wait as if a worker finished.
            EntryKind::Result if e.author == Author::Vapor && e.session.is_none() => false,
            // [missions.stop] A scheduled result can meet the brief. Wait for the
            // worker to finish before asking the manager to decide.
            EntryKind::Result => {
                if self
                    .seen(e.session.as_ref())
                    .is_some_and(|s| s.doing == Doing::Working)
                {
                    return false;
                }
                if self.view.mission.auto_stop.is_some() {
                    return true;
                }
                let manager = &self.step.manager;
                !manager.scheduled_results.contains(&e.seq)
                    && !manager
                        .workers
                        .iter()
                        .any(|w| w.scheduled && e.session.is_some() && w.session == e.session)
            }
            EntryKind::Decision => e.author == Author::Person && !permission(e),
            EntryKind::Note | EntryKind::Question => false,
        }
    }

    /// Whether the brief or the log changed so much that an answer no longer fits. The person
    /// always wins. After two interruptions, save newer reports and peer
    /// messages for the next turn. A late peer message still vetoes completion.
    fn void(&self, turn: &Turn) -> bool {
        if self.view.mission.brief_revision != turn.brief {
            return true;
        }
        let patient = self.step.manager.voided < VOIDED;
        self.view.unread.iter().any(|e| {
            if e.seq <= turn.read {
                return false;
            }
            // Pausing and reopening both leave notes, even if the status is active again.
            e.author == Author::Person
                || e.kind == EntryKind::Answer
                || (e.author == Author::Chat && e.kind == EntryKind::Decision)
                || (self.wakes(e)
                    && (patient
                        || !(matches!(e.author, Author::Worker | Author::Vapor)
                            || peer_message(e))))
        })
    }

    fn retry_turn(&mut self) {
        let manager = &mut self.step.manager;
        manager.turn = None;
        manager.voided += 1;
        // The reason for the first turn may be gone, and a decision by the
        // chat doesn't by itself wake the manager.
        manager.look_at = Some(self.view.now);
    }

    /// Starts a turn of the manager if something asks for one and nothing holds it back.
    fn ask(&mut self) {
        let View {
            mission, seen, now, ..
        } = self.view;
        // Entries of this step have to be in the log first. The next look follows at once.
        if self.step.manager.turn.is_some() || !self.step.lines.is_empty() {
            return;
        }
        self.step.manager.empty = None;
        let unread = self.view.new_entries();
        let waking: Vec<&Entry> = unread.clone().filter(|e| self.wakes(e)).collect();
        let due = self
            .step
            .manager
            .repair_deadline()
            .is_some_and(|at| at <= now)
            || ((!self.step.manager.watches.waits_quietly() || self.step.manager.wake.judging)
                && self.step.manager.look_at.is_some_and(|at| at <= now));
        let pending = self
            .view
            .manager
            .pending_entries(mission.read_to, mission.last_line);
        if !due && waking.is_empty() {
            // All personal decisions are in the snapshot, even beyond the
            // first page. Permission receipts don't fill the backlog either.
            let permissions = unread.clone().filter(|e| permission(e)).count() as u64;
            if pending.saturating_sub(permissions) < BACKLOG {
                return;
            }
        }
        if let Some(at) = self.held_back() {
            self.wait = Some(at);
            return;
        }
        let manager = &mut self.step.manager;
        let (login, reserve) = match &seen.room {
            Room::Free(login) => (login, false),
            Room::Reserve(login) => {
                if let Some(at) = manager.reserve_free(now) {
                    self.wait = Some(at);
                    return;
                }
                (login, true)
            }
            Room::Empty { until } => {
                let since = self.view.manager.empty.as_ref().map_or(now, |e| e.since);
                manager.empty = Some(Empty {
                    since,
                    until: *until,
                });
                // Without a known reset, look now and then. The time shown must not run away.
                let soon = |at: &Secs| *at > now;
                let known = until.filter(soon).or(manager.check_at.filter(soon));
                self.wait = Some(known.unwrap_or(now + HOUR / 2));
                return;
            }
        };
        let repairs = self.view.manager.repairs_for(mission, self.view.unread);
        let Some(model) = manager.turn_model(login.client, repairs.unwrap_or_default()) else {
            self.wait = Some(now + HOUR / 2);
            return;
        };
        manager.watches.quiet = false;
        manager.queued = true;
        manager.turns += 1;
        let mut why = reasons(due, &waking);
        if manager.repair_deadline().is_some_and(|at| at <= now) {
            why = format!("Review urgent findings. {why}");
        }
        if manager.wake.judging {
            why = format!("Scheduled judgment. {why}");
        }
        if let Some(entry) = waking.iter().rev().find(|e| watch_message(e)) {
            why = format!("{} {why}", head(&entry.text, HEADLINE));
        }
        manager.wake.reason = why.clone();
        let shown: Vec<_> = unread.map(|entry| entry.seq).collect();
        let omitted = pending.saturating_sub(shown.len() as u64);
        match omitted {
            0 => {}
            1 => why.push_str(" Vapor left 1 log entry for a later turn."),
            n => why.push_str(&format!(" Vapor left {n} log entries for a later turn.")),
        }
        manager.turn = Some(Turn {
            id: manager.turns,
            since: now,
            login: login.id.clone(),
            model,
            reserve,
            read: mission.last_line,
            shown,
            brief: mission.brief_revision,
            why,
            repair: repairs.is_some(),
        });
    }

    /// Until when no turn may start, whoever has room.
    fn held_back(&mut self) -> Option<Secs> {
        let (now, unread) = (self.view.now, self.view.new_entries());
        let manager = &mut self.step.manager;
        let trouble = &manager.trouble;
        let person =
            |e: &&Entry| matches!(e.author, Author::Person | Author::Chat) && !permission(e);
        // A person's log command writes a Message. Pause and resume write Notes.
        // Only a new request earns an extra turn, even across a crash or a failed reply.
        let requested = unread.clone().any(|e| {
            e.seq > manager.started_through
                && e.author == Author::Person
                && matches!(e.kind, EntryKind::Message | EntryKind::Answer)
        });
        // A request can arrive while the previous turn is failing.
        let news = requested || unread.clone().filter(person).any(|e| e.seq > trouble.read);
        let retry = trouble.retry_at.filter(|at| !news && *at <= now + 6 * HOUR);
        let hour = manager
            .began
            .iter()
            .nth_back(TURNS_AN_HOUR - 1)
            .filter(|_| !requested)
            .map(|at| at.saturating_add(HOUR));
        let writing = unread
            .filter(person)
            .filter(|e| e.at <= now)
            .map(|e| e.at + WRITING)
            .max();
        let until = [retry, hour, writing]
            .into_iter()
            .flatten()
            .filter(|at| *at > now)
            .max();
        if until.is_some() && until == hour {
            manager.before_hourly_wait = Some(std::mem::replace(
                &mut self.step.status_line,
                HOURLY_WAIT.into(),
            ));
        }
        until
    }

    /// A turn failed. It runs again on another login. After three failures, the person gets
    /// an item, the program carries on without a model, and the next try waits.
    fn trouble(&mut self, turn: &Turn, why: String) {
        // Even a failure writing the prompt uses the request's first try.
        self.step.manager.started_through = turn.read;
        let trouble = &mut self.step.manager.trouble;
        trouble.failed += 1;
        // An edit that arrived during this attempt still needs its first try.
        trouble.read = turn.read;
        trouble.logins.retain(|login| *login != turn.login);
        trouble.logins.push(turn.login.clone());
        trouble.why = why;
        if trouble.failed >= FAILURES {
            let hours = (1u64 << (trouble.failed - FAILURES).min(3)).min(6);
            trouble.retry_at = Some(self.view.now + hours * HOUR);
            if trouble.failed > FAILURES {
                return;
            }
            let question = format!(
                "The manager of this mission failed {} times in a row. Its workers carry on, \
                 and Vapor retries automatically at intervals of one to six hours. The last error: {}",
                trouble.failed,
                failure_reason(&trouble.why),
            );
            self.step.asks.push(Question {
                key: FAILING.into(),
                question,
                choices: vec!["Try again now".into(), PAUSE.into()],
                expires: None,
            });
        }
    }

    /// [missions.turn] The manager can request completion, but only Field
    /// evidence can satisfy pinned requirements. A note does not wake the
    /// manager immediately and spend another turn on the same missing result.
    fn block_unverified_completion(&mut self) -> bool {
        if !self.step.done || !self.active() {
            return false;
        }
        if let Some(why) = self.step.manager.supervision() {
            self.step.done = false;
            self.step.manager.done = 0;
            self.step.status_line = why.into();
            return true;
        }
        let Some(why) = self
            .view
            .mission
            .checks
            .as_ref()
            .and_then(|c| c.problem.as_deref())
        else {
            return false;
        };
        let status = head(
            &format!("Waiting for checks. {}", redact_secrets(&one_line(why))),
            HEADLINE,
        );
        if status != self.view.mission.status_line {
            self.line(Author::Vapor, EntryKind::Note, status.clone(), None);
        }
        self.step.status_line = status;
        self.step.done = false;
        self.step.manager.done = 0;
        self.step.manager.look_at = Some(self.view.now + 5 * MINUTE);
        true
    }

    fn apply(&mut self, turn: &Turn, answer: &ManagerAnswer, next: Secs) -> Result<(), String> {
        let View { mission, now, .. } = self.view;
        // Every session can read it, on any login.
        let mut status = redact_secrets(&one_line(&answer.status));
        // A worker can delay the notice past a restart. Save the final result
        // with the mission so the notice and the log have the same words.
        let final_report = answer.done && mission.auto_stop.is_some();
        if final_report {
            if status.len() > Entry::MAX_BYTES {
                status.truncate(status.floor_char_boundary(Entry::MAX_BYTES - '…'.len_utf8()));
                status.push('…');
            }
        } else {
            // The screen only has room for a headline. Keep the same
            // amount of detail in the log as for a worker's answer.
            status = head(&status, RESULT);
        }
        if status.is_empty() {
            return Err("The status is empty.".into());
        }
        if answer.actions.len() > MAX_ACTIONS {
            return Err(Trouble::action_limit());
        }
        // An offer lasts at most one accepted answer, even when the
        // manager keeps the same status and check time.
        self.step.manager.scaling.offer = None;
        for (i, act) in answer.actions.iter().enumerate() {
            if matches!(act, Act::CorrectCount { .. }) && answer.totals.is_none() {
                return Err("Give the corrected P0 and P1 totals.".into());
            }
            // Storage withdraws old questions before opening new ones. A
            // later withdrawal cancels this ask, including its log entry.
            if let Act::Ask { key, .. } = act
                && answer.actions[i + 1..]
                    .iter()
                    .any(|later| matches!(later, Act::Withdraw { key: other } if other == key))
            {
                continue;
            }
            self.act(&Author::Manager, act)?;
        }
        self.step.manager.reviewed_repairs(turn.since, now);
        self.pace_decision(turn, answer);
        self.step
            .manager
            .watches
            .reviewed(&self.view.manager.watches);
        // A pending wait vetoes completion. Keep the chosen next review
        // instead of repeatedly calling the manager to check the same veto.
        let held = answer
            .done
            .then(|| self.step.manager.supervision())
            .flatten();
        // [missions.stop] A turn holds at most twelve actions. Preserve a
        // partial batch and ask for the missing records before auto-stop.
        let missing = self.step.manager.reconcile(answer);
        let recount = held.is_none() && missing.is_some();
        let note = held.map(str::to_owned).or(missing).unwrap_or(status);
        self.step.done = answer.done && held.is_none() && !recount;
        let blocked = self.block_unverified_completion();
        let mut note_seq = None;
        if !blocked {
            let status = if final_report {
                note.clone()
            } else {
                head(&note, HEADLINE)
            };
            // Equal headlines don't imply equal conclusions. Only skip
            // an update when the saved line contains the entire note.
            if note != mission.status_line {
                self.line(Author::Manager, EntryKind::Note, note, None);
                // The entire step commits against this exact revision.
                // An idempotent receipt can reuse an earlier line, so
                // never predict a sequence across one.
                if self.step.lines.iter().all(|line| line.key.is_none()) {
                    note_seq = mission.last_line.checked_add(self.step.lines.len() as u64);
                }
            }
            self.step.status_line = status;
        }
        // Only an accepted answer consumes the snapshot. Close gaps as
        // their missing entries arrive, even across a daemon restart.
        let ahead = &mut self.step.manager.read_ahead;
        ahead.extend(turn.shown.iter().copied());
        while ahead.remove(&(self.step.read_to + 1)) {
            self.step.read_to += 1;
        }
        if !blocked && held.is_none() && !recount {
            self.step.manager.review = Some(MissionReview {
                at: now,
                brief_revision: turn.brief,
                read_through: self.step.read_to,
                seq: note_seq,
                headline: head(&self.step.status_line, HEADLINE),
            });
        }
        for entry in self.view.unread {
            if entry.seq > turn.read {
                break;
            }
            // A manager can read a result while the worker is still resting.
            if entry.kind == EntryKind::Result
                && let Some(worker) = self
                    .step
                    .manager
                    .workers
                    .iter_mut()
                    .find(|w| w.wrote(entry))
            {
                worker.wrote_result = true;
            }
        }
        let manager = &mut self.step.manager;
        let before = if mission.done { manager.done } else { 0 };
        manager.done = if self.step.done { before + 1 } else { 0 };
        if mission.auto_stop.is_some() && !self.step.done {
            manager.stop.checks = manager.stop.checks.saturating_add(1);
        }
        manager.look_at = Some(if blocked || recount {
            now + 5 * MINUTE
        } else if self.step.done {
            now + DONE[(before as usize).min(DONE.len() - 1)] * DAY
        } else {
            // Watches can replace a periodic review. Keep checking stalled work.
            let days = manager.watches.review_days(self.step.run_at.is_some());
            next.clamp(now + 5 * MINUTE, now + days * DAY)
        });
        if manager.wake.judging {
            manager.wake.judging = false;
            if answer.actions.is_empty()
                && !blocked
                && !recount
                && let Some(next_run) = self.step.run_at
            {
                // A quiet judgment can omit an objective. Do not let it
                // replace the follow-up above with a distant run date.
                let earlier = if manager.watches.needs_review() {
                    next.clamp(now + 5 * MINUTE, now + DAY)
                } else {
                    next.max(now.saturating_add(5 * MINUTE))
                };
                manager.watches.earlier = (earlier < next_run).then_some(earlier);
                manager.look_at = Some(earlier.min(next_run));
            }
        }
        manager.repairs = if turn.repair { manager.repairs + 1 } else { 0 };
        manager.voided = 0;
        if manager.trouble.failed >= FAILURES {
            self.step.withdraw.push(FAILING.into());
        }
        manager.trouble = Trouble::default();
        Ok(())
    }

    fn act(&mut self, by: &Author, act: &Act) -> Result<Option<String>, String> {
        let mission = self.view.mission;
        if self.step.status == Status::Archived {
            return Err("This mission is archived. Reopen it first.".into());
        }
        let find = |work: &Self, name: &str| {
            let workers = &work.step.manager.workers;
            let found = workers.iter().position(|w| w.name == name);
            found.ok_or_else(|| format!("This mission has no worker {name}."))
        };
        match act {
            Act::Repair {
                key,
                stage,
                detail,
                pr,
            } => {
                if let Some(line) = self.step.manager.record_repair(
                    by,
                    key,
                    *stage,
                    detail,
                    pr.as_deref(),
                    self.view.now,
                )? {
                    self.line(by.clone(), EntryKind::Decision, line, None);
                }
            }
            Act::CorrectCount { reason } => {
                let line = self.step.manager.correct_count(by, reason)?;
                self.line(by.clone(), EntryKind::Decision, line, None);
            }
            Act::Finding {
                key,
                priority,
                title,
                state,
                detail,
            } => {
                let previous = self.step.manager.findings.get(key).map(|f| f.state);
                let line = self.step.manager.record_finding(
                    by,
                    key,
                    *priority,
                    title.as_deref(),
                    *state,
                    detail,
                )?;
                use vapor_proto::missions::Disposition;
                if previous == Some(Disposition::Reported) && *state == Disposition::Open {
                    self.step.manager.accepted_repair(key, None, self.view.now);
                } else if previous != Some(*state) {
                    self.step.manager.changed_disposition(key, self.view.now);
                }
                if let Some(line) = line {
                    self.line(by.clone(), EntryKind::Decision, line, None);
                }
            }
            Act::Watch { .. }
            | Act::Wait { .. }
            | Act::Track { .. }
            | Act::Cancel { .. }
            | Act::Signal { .. } => self.arrange(by, act)?,
            Act::Scale {
                client,
                model,
                effort,
                brief,
                ..
            }
            | Act::Start {
                client,
                model,
                effort,
                brief,
            } => {
                let brief = brief.trim();
                if model.client() != *client {
                    let (model, client) = (model.name(), client.name());
                    return Err(format!("{client} doesn't run {model}."));
                }
                if !may_hire(&mission.models, self.view.seen.usual, *model) {
                    return Err(format!("This mission may not use {}.", model.name()));
                }
                if brief.is_empty() || brief.len() > MAX_BRIEF {
                    return Err("A worker's brief has 1 to 20,000 bytes.".into());
                }
                if let Act::Scale { by, .. } = act {
                    self.offer(*by, *model, *effort, brief)?;
                    return Ok(None);
                }
                let workers = &self.step.manager.workers;
                let queued = workers.iter().filter(|w| w.stage == Stage::Queued).count();
                if queued >= MAX_QUEUED {
                    return Err(format!("{queued} workers wait already."));
                }
                let name = self.hire(*model, *effort, brief, false);
                let work = head(brief, HEADLINE);
                let text = format!("{name} starts with {}: {work}", model.name());
                self.line(by.clone(), EntryKind::Decision, text, None);
                return Ok(Some(name));
            }
            Act::Tell { session, text } => {
                let text = text.trim();
                let i = find(self, session)?;
                if text.is_empty() || text.len() > MAX_TOLD {
                    return Err("Text for a worker has 1 to 8,000 bytes.".into());
                }
                if self.step.manager.workers[i].optional {
                    return Err(
                        "This worker has one optional task. Give the next task to another worker."
                            .into(),
                    );
                }
                let worker = &mut self.step.manager.workers[i];
                let tell = worker.tell.get_or_insert_default();
                let words = tell.append(text, tell.pending(&worker.stage, self.view.now));
                let text = format!("Told {}: {}", worker.name, head(words, HEADLINE));
                match worker.stage {
                    Stage::Opening { .. }
                    | Stage::Open
                    | Stage::Ended {
                        why: Why::Again, ..
                    } => {}
                    Stage::Ended {
                        why: Why::Closed, ..
                    } if *by == Author::Manager => {
                        return Err(format!(
                            "The person closed {session}. Ask before its work starts again."
                        ));
                    }
                    Stage::Queued => worker.keep_words(),
                    Stage::Ended { closing, .. } => {
                        worker.keep_words();
                        worker.stage = if closing {
                            Stage::Ended {
                                why: Why::Again,
                                closing,
                            }
                        } else {
                            Stage::Queued
                        };
                    }
                }
                let session = worker.session.clone();
                self.line(by.clone(), EntryKind::Decision, text, session);
            }
            Act::Stop { session } => {
                let i = find(self, session)?;
                if !self.step.manager.workers[i].ended() {
                    self.end(i, Why::Stopped);
                    let its = self.step.manager.workers[i].session.clone();
                    let text = format!("Stopped {session}.");
                    self.line(by.clone(), EntryKind::Decision, text, its);
                }
            }
            // Only the rules that asked these questions can take them back.
            Act::Ask { key, .. } | Act::Withdraw { key } if recovery::reserved(key) => {
                return Err(format!("Use another key than {key}."));
            }
            Act::Ask {
                key,
                question,
                choices,
            } => {
                let question = question_text(question, true);
                let choices: Vec<_> = choices
                    .iter()
                    .map(|choice| question_text(choice, false))
                    .collect();
                if *by == Author::Manager && self.repeat_question(key, &question, &choices) {
                    return Ok(None);
                }
                let mut text = format!("Asked the person ({key}): {question}");
                if !choices.is_empty() {
                    text += &format!(" [{}]", choices.join(" / "));
                }
                self.step.asks.push(Question {
                    key: key.clone(),
                    question,
                    choices,
                    expires: None,
                });
                self.line(by.clone(), EntryKind::Question, text, None);
            }
            Act::Withdraw { key } => {
                self.step
                    .manager
                    .decisions
                    .retain(|d| d.key != *key || d.reply.is_some());
                self.step.withdraw.push(key.clone());
                let text = format!("Took back the question {key}.");
                self.line(by.clone(), EntryKind::Decision, text, None);
            }
            Act::Message { mission: to, text } => {
                let text = text.trim();
                if *to == mission.id {
                    return Err("A mission can't write to itself.".into());
                }
                if text.is_empty() || text.len() > MAX_TOLD {
                    return Err("A message has 1 to 8,000 bytes.".into());
                }
                self.step.messages.push((to.clone(), text.into()));
                let text = format!("Wrote to the mission {to}: {}", head(text, HEADLINE));
                self.line(by.clone(), EntryKind::Decision, text, None);
            }
        }
        Ok(None)
    }

    /// Gives an active mission its next check. This is the only place that sets one.
    fn finish(mut self) -> Option<Step> {
        // A group pause or an answer to a question must not need a pass.
        // Discard the pending completion and look again when resumed.
        if self.view.mission.checks.is_some()
            && self.view.mission.status == Status::Active
            && self.step.status == Status::Paused
            && self.step.manager.stop.outcome != Some(StopOutcome::Finished)
        {
            self.step.done = false;
            self.step.manager.done = 0;
        }
        if self.step.status != Status::Active {
            self.step.manager.turn = None;
            self.step.manager.empty = None;
        }
        // The chat can reopen and be archived again between looks while
        // an earlier close is still waiting for a worker.
        if self.step.status == Status::Archived {
            self.step.manager.archived = true;
            for i in 0..self.step.manager.workers.len() {
                let worker = &mut self.step.manager.workers[i];
                // Close panes, but keep work that hadn't reached a worker yet.
                if matches!(worker.stage, Stage::Queued | Stage::Ended { .. }) {
                    continue;
                }
                if worker.tell.is_some() {
                    self.end(i, Why::Again);
                } else {
                    self.end(i, Why::Archived);
                }
            }
            let chat = self.seen(self.view.mission.chat.as_ref());
            let closed = |s: &SeenSession| matches!(s.doing, Doing::Closed(_));
            self.step.manager.chat.closing = chat.is_some_and(|s| !closed(s));
            self.step.manager.chat.opening = None;
        }
        let manager = &mut self.step.manager;
        // Retire requests queued before a plan change. A request already
        // sent to Rex must settle so a delayed pane keeps its identity.
        if !manager.automatic_chat(self.view.mission)
            && manager
                .chat
                .opening
                .as_ref()
                .is_some_and(|pane| !pane.asked)
        {
            manager.chat.opening = None;
        }
        let quiet = &mut manager.scheduled_results;
        quiet.retain(|seq| *seq > self.step.read_to);
        let mut spare = manager.workers.iter().filter(|w| w.ended()).count();
        manager.workers.retain_mut(|w| {
            // A pane can open by request, by hand, or before a saved reply arrives.
            if !matches!(w.stage, Stage::Queued | Stage::Opening { asked: false, .. }) {
                w.start_wait = None;
            }
            if spare <= REMEMBERED || !w.ended() || w.holds_place() {
                return true;
            }
            spare -= 1;
            if w.scheduled && w.session.is_some() {
                for e in self.view.unread {
                    // Bound the record even if there's no login for the review.
                    if quiet.len() >= BACKLOG as usize {
                        break;
                    }
                    if e.seq > self.step.read_to
                        && e.kind == EntryKind::Result
                        && e.author == Author::Worker
                        && e.session == w.session
                    {
                        quiet.push(e.seq);
                    }
                }
            }
            false
        });
        let deadline = self
            .stop_deadline()
            .filter(|_| self.step.status == Status::Active);
        let manager = &mut self.step.manager;
        if manager.turn.is_none() {
            manager.queued = false;
        }
        let next = match &manager.turn {
            Some(turn) => turn.since + TURN,
            None => self.wait.or(manager.look_at).unwrap_or(self.view.now),
        };
        let next = if let Some(at) = manager.watches.next() {
            // Keep the scheduler's poll time separate from a paid manager review.
            let poll = if at <= self.view.now {
                // While a poll runs, keep its revision stable within this minute.
                self.view
                    .now
                    .saturating_add(MINUTE - (self.view.now - at) % MINUTE)
            } else {
                at
            };
            if manager.watches.waits_quietly() && manager.turn.is_none() && self.wait.is_none() {
                poll
            } else {
                next.min(poll)
            }
        } else {
            next
        };
        let next = if manager.turn.is_none()
            && self.wait.is_none()
            && !manager.blocks_assignments(self.view.now)
        {
            manager.repair_deadline().map_or(next, |at| next.min(at))
        } else {
            next
        };
        let next = self.step.run_at.map_or(next, |run| next.min(run));
        let next = if manager.plan.github_run.is_some() && manager.wake.observed_at.is_none() {
            manager.wake.poll_at.max(self.view.mission.created)
        } else {
            next
        };
        let next = manager.plan.report_at.map_or(next, |at| at.min(next));
        let next = deadline.map_or(next, |until| next.min(until));
        let next = manager
            .pace
            .until
            .filter(|at| *at > self.view.now)
            .map_or(next, |at| next.min(at));
        let workers = manager
            .workers
            .iter()
            .filter(|w| w.stage == Stage::Queued || w.tell.is_some());
        let chat = manager.chat.opening.as_ref().filter(|pane| !pane.asked);
        let next = workers
            .map(|w| w.retry_at)
            .chain(chat.map(|pane| pane.since))
            .filter(|at| *at > self.view.now)
            .fold(next, Secs::min);
        self.step.check_at = (self.step.status == Status::Active).then_some(next);
        manager.check_at = self.step.check_at;
        self.seal_offer();
        (self.step != unchanged(self.view)).then_some(self.step)
    }
}

/// The first retry is immediate unless a worker timed out at startup.
fn retry_at(now: Secs, failures: u32) -> Secs {
    if failures < 2 {
        return 0;
    }
    let delay = RETRY_DELAY.saturating_mul(2_u64.saturating_pow(failures - 2));
    now.saturating_add(delay.min(6 * HOUR))
}

// Other personal decisions, including closing a worker, also name a session.
fn permission(entry: &Entry) -> bool {
    entry.author == Author::Person
        && entry.kind == EntryKind::Decision
        && entry.session.is_some()
        && entry
            .key
            .as_deref()
            .is_some_and(|key| key.starts_with("permission/"))
}

// Preserve valid multiline questions and exact option labels. A client
// may also send terminal controls or CRLF.
fn question_text(text: &str, multiline: bool) -> String {
    if text
        .chars()
        .any(|c| c.is_control() && !(multiline && matches!(c, '\n' | '\t')))
    {
        one_line(text)
    } else {
        text.to_owned()
    }
}

fn failure_reason(why: &str) -> String {
    let reason = head(&one_line(&redact_secrets(why)), HEADLINE);
    if reason.trim().is_empty() {
        "The client gave no reason.".into()
    } else {
        reason
    }
}

/// The step that changes nothing.
fn unchanged(view: View<'_>) -> Step {
    let mission = view.mission;
    Step {
        manager: view.manager.clone(),
        status: mission.status,
        status_line: mission.status_line.clone(),
        done: mission.done,
        check_at: mission.check_at,
        run_at: mission.run_at,
        read_to: mission.read_to,
        lines: Vec::new(),
        messages: Vec::new(),
        asks: Vec::new(),
        withdraw: Vec::new(),
        notices: Vec::new(),
        clear_notices: Vec::new(),
        limit: None,
        auto_stop: None,
    }
}

fn reasons(due: bool, waking: &[&Entry]) -> String {
    let mut why = Vec::new();
    let mut reports = Vec::new();
    if due {
        why.push("The next check is due.");
    }
    for entry in waking {
        let reason = match entry.kind {
            EntryKind::Brief => "The brief changed.",
            EntryKind::Answer => "The person answered.",
            EntryKind::Message if entry.author == Author::Person => "The person wrote.",
            EntryKind::Message
                if entry.author == Author::Vapor && entry.text.starts_with("GitHub run ") =>
            {
                "The GitHub run finished."
            }
            EntryKind::Message
                if entry.author == Author::Vapor && entry.text.starts_with("Watch ") =>
            {
                "A watch needs review."
            }
            EntryKind::Message if entry.author == Author::Vapor => {
                "The mission reached its limit, or is below it again."
            }
            EntryKind::Message => "Another mission wrote.",
            EntryKind::Problem if entry.author == Author::Worker => {
                reports.push(entry.seq);
                continue;
            }
            EntryKind::Problem => "Something went wrong.",
            EntryKind::Result => "A worker finished.",
            EntryKind::Decision => "The person decided something.",
            EntryKind::Note | EntryKind::Question => continue,
        };
        if !why.contains(&reason) {
            why.push(reason);
        }
    }
    // [missions.recover] Keep worker text in the log. The reason goes to
    // both the person and the manager and can cover a full page of entries.
    let detail;
    if let Some(last) = reports.last() {
        detail = match reports.as_slice() {
            [n] => format!("A worker reported a problem in log entry {n}."),
            [a, b] => format!("Worker reports flagged problems in log entries {a} and {b}."),
            [a, b, c] => format!("Worker reports flagged problems in log entries {a}, {b}, {c}."),
            _ => format!(
                "{} worker reports flagged problems. See log entry {last} for the latest.",
                reports.len()
            ),
        };
        why.push(&detail);
    }
    if why.is_empty() {
        why.push("The log has many new entries.");
    }
    why.join(" ")
}

/// Whether this long has gone by since then. If the clock went back, it has.
fn passed(now: Secs, then: Secs, long: Secs) -> bool {
    now < then || now - then >= long
}

/// Whether text can be typed into a client as one line. Clients open a file picker at `@`.
fn can_be_typed(text: &str) -> bool {
    let most = max_inbox_text_chars(MessageDeliveryMode::MainTurn);
    !text.contains('@') && typed_line(text, false).is_ok_and(|line| line.chars().count() <= most)
}

fn peer_message(e: &Entry) -> bool {
    matches!(e.author, Author::Mission(_)) && e.kind == EntryKind::Message
}

fn watch_message(e: &Entry) -> bool {
    e.author == Author::Vapor && e.kind == EntryKind::Message && e.text.starts_with("Watch ")
}

fn one_line(text: &str) -> String {
    let mut line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    line.retain(|c| !c.is_control());
    line
}

/// The start of a text that is longer than `most` characters. The filter comes before the cut,
/// because it wouldn't know half of a password. A text that fits stays as it was written.
fn head(text: &str, most: usize) -> String {
    let fits = |text: &str| text.chars().count() <= most;
    if fits(text) {
        return text.into();
    }
    let text = redact_secrets(text);
    if fits(&text) {
        return text;
    }
    text.chars().take(most - 1).chain(['…']).collect()
}

#[cfg(test)]
#[path = "missions_tests.rs"]
mod tests;
