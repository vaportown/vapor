// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What needs the person, and their answers.
//!
//! Every item is an open notification record, so the queue, its order, and what the person put
//! off survive a restart. For a permission prompt in a session's pane, [`menus`] adds the whole
//! request and the two answers that Vapor can press.

pub(super) mod below;
pub(crate) use below::{act as act_below, open, read as read_below};
mod held;
pub(crate) mod lost;
mod menus;
mod native;
pub(crate) use native::{ask as ask_client, opencode as opencode_question};
mod questions;
pub(super) use questions::read_answer;
pub(crate) use questions::report as report_question;
mod steps;
pub(crate) use steps::{SignIn, SignIns};

pub(crate) use held::Place;
pub(crate) use menus::{MAX_BODY as MENU_BODY, report, wrapper as verified_wrapper};

use super::{No, Reply, actions, sessions, touch};
use crate::notifications_v2::{self as records, now};
use crate::state::DaemonState;
use menus::{Delivery, Shown};
use serde_json::json;
use std::collections::HashSet;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use vapor_core::approval::needs_care;
use vapor_events::Timestamp;
use vapor_notify::machine::MAX_SNOOZE_MS;
use vapor_notify::{
    AnswerPath, Content, How, Need as Asks, Reason, Refs, Refusal as Refused, Request, Resolution,
    pause_key, record,
};
use vapor_proto::TaskRecord;
use vapor_proto::home::{self as wire, Answer, Given, HomeReply, Need, NeedKind, Refusal};
use vapor_proto::missions::mission_of;
use vapor_store::VaporStore;
use vapor_store::notifications::{NotificationRow, Step};

/// The answer that opens a text field. The screen knows this name too.
const OTHER: &str = "other";
const ALLOW: &str = "allow_once";
const REJECT: &str = "reject_once";

const CHANGED: &str = "It changed. Open the session.";
const CLOSED: &str = "The session is closed.";
const UNSURE: &str = "Vapor couldn't tell whether your answer arrived. Open the session.";

/// [queue.unsure] The blocking job can register a poll after the HTTP
/// call was cancelled. Only the handler that owns its cleanup can open it.
#[derive(Clone, Debug, Default)]
struct PollReady(Arc<AtomicBool>);

impl PollReady {
    fn open(&self) {
        self.0.store(true, Ordering::Release);
    }

    fn is_open(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// The live menus, why Vapor left requests to the person, and the last list this daemon could
/// show. The list is only for display. None of them survives a daemon restart.
#[derive(Default)]
pub(crate) struct Menus {
    live: menus::Menus,
    questions: questions::Questions,
    native: native::Calls,
    below: below::Below,
    pub(crate) held: held::Held,
    last: vapor_store::locks::Mutex<Vec<NotificationRow>>,
}

impl std::fmt::Debug for Menus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A question or command may contain private text.
        f.write_str("Menus")
    }
}

impl Menus {
    // [queue.changed] A form can arrive before its first status. Once a
    // prompt changes, only a fresh report can supply the next controls.
    pub(crate) fn status(&self, task: &TaskRecord, replaced: bool) {
        let kind = task.attention.as_ref().map(|a| a.kind);
        let question = task.attention.as_ref().is_some_and(|a| {
            a.kind == vapor_proto::AttentionKind::Question && client_question(Some(&a.message))
        });
        if replaced || !question {
            self.questions.retire(&task.id, question);
        }
        if replaced || kind != Some(vapor_proto::AttentionKind::Permission) {
            self.live.retire(&task.id);
        }
    }

    pub(crate) fn forget(&self, session: &str) {
        self.live.forget(session);
        self.questions.forget(session);
        self.native.forget(session);
        self.held.forget(session);
        self.below.forget(session);
    }
}

impl std::ops::Deref for Menus {
    type Target = menus::Menus;

    fn deref(&self) -> &Self::Target {
        &self.live
    }
}

/// In the order to answer them: what stops an agent, then what waited longest. What the person
/// put off comes last, in the order they put it off.
pub(crate) fn read(state: &DaemonState) -> Vec<Need> {
    crate::settings::report(state);
    // Order reads across feeds. An older read must not replace a newer one.
    // [queue.changed] Keep the stored requests across read errors. The
    // current clients supply their forms and choices on every read.
    let mut rows = state
        .notifications()
        .menus
        .last
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let recovering = state.notifications().recovering_results();
    let db = state.vapor_store().ok();
    if let Some(open) = db.as_ref().and_then(|db| db.home_queue(recovering).ok()) {
        *rows = open;
    } else {
        state.notifications().retry_read();
    }
    // Never cache an unverified result across the clock's startup retry.
    if recovering {
        rows.retain(|row| row.result_mission().is_none());
    }
    // A sign-in request can outlive a change to the machine policy. Keep
    // the question in the store, along with questions about active sessions.
    let login_item = |row: &NotificationRow| {
        row.content.refs.harness.is_some() && row.content.refs.session.is_none()
    };
    if rows.iter().any(login_item) && state.allow_subscriptions().is_err() {
        rows.retain(|row| !login_item(row));
    }
    // One item speaks for all of them when no login has room for hours.
    if rows.iter().any(|row| waits(&row.content)) && super::usage::all_empty(state) {
        rows.retain(|row| !waits(&row.content));
    }
    in_order(&mut rows);
    // Only login items need the local display names. Read them once for the queue.
    let logins = std::cell::LazyCell::new(|| {
        state
            .logins_now(DaemonState::now_secs())
            .unwrap_or_default()
    });
    let name = |id: &str| {
        logins.iter().find(|row| row.id.0 == id).map_or_else(
            || id.split_once(':').map_or(id, |(_, name)| name).to_owned(),
            |row| super::usage::items::name(row, &logins),
        )
    };
    let mut needs: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            let login = row.content.refs.harness.as_deref().map(name);
            need(state, db.as_ref(), row, login)
        })
        .collect();
    state
        .notifications()
        .menus
        .native
        .append(state, None, &mut needs);
    state.notifications().menus.below.offer(&mut needs);
    needs
}

fn in_order(rows: &mut [NotificationRow]) {
    let priority = |row: &NotificationRow| {
        (
            row.decision().is_some_and(|d| d.requested),
            row.life.snoozed_until,
            !stops_an_agent(&row.content),
            row.life.opened,
        )
    };
    // Keep ties in the same order across reads, even when the clock stands still.
    rows.sort_unstable_by(|a, b| priority(a).cmp(&priority(b)).then_with(|| a.id.cmp(&b.id)));
}

/// [queue.first] Two missions can both have a w1. Use the titles from
/// this frame for native prompts and stored requests alike.
pub(super) fn with_missions(needs: &mut Vec<Need>, missions: &[wire::Mission]) {
    if !needs.iter().any(|n| n.mission.is_some()) {
        return;
    }
    let by_id: std::collections::HashMap<_, _> = missions.iter().map(|m| (&m.id, m)).collect();
    needs.retain_mut(|need| {
        let Some(mission) = need.mission.as_ref().and_then(|id| by_id.get(id)) else {
            return need.kind != NeedKind::MissionResult;
        };
        // [queue.changed] An edit can commit between these two reads.
        if need.kind == NeedKind::MissionResult {
            if !need.failed && !mission.findings.is_empty() {
                // The dated manager report stays intact. Put current ownership
                // in the detail, which is read again with the mission list.
                // The Open mission button leads to the longer list and CLI
                // command. Keep the owners and counts above the manager's report.
                let details = mission
                    .findings
                    .iter()
                    .map(|line| line.text.as_str())
                    .take_while(|line| !line.starts_with("Details · vapor mission show "));
                need.detail = Some(details.collect::<Vec<_>>().join("\n"));
            }
            return if need.failed {
                mission.failed
            } else {
                mission.state == wire::MissionState::Done && mission.next_check.is_none()
            };
        }
        let title = &mission.title;
        if let Some(session) = &need.session
            && *title != need.from
        {
            need.from = match vapor_proto::missions::short_name(&mission.id, session) {
                Some(name) => {
                    let task = need
                        .from
                        .strip_prefix(&format!("{name}: "))
                        .unwrap_or(&need.from);
                    format!("{name} · {title} · {task}")
                }
                None => format!("{title} · {}", need.from),
            };
        }
        true
    });
}

/// An error stops one too. Work to look at can wait.
fn stops_an_agent(content: &Content) -> bool {
    (content.refs.session.is_some() || content.refs.mission.is_some())
        && !matches!(content.need, Asks::Review | Asks::Pending)
}

/// A pane may close before its client ends. Rex can still bring it back.
fn session_ended(refs: &Refs, task: Option<&TaskRecord>) -> bool {
    refs.session.is_some() && task.is_none_or(|task| actions::ended(task).is_some())
}

fn source(state: &DaemonState, refs: &Refs) -> Option<TaskRecord> {
    refs.session.as_deref().and_then(|id| state.get_task(id))
}

// [queue.changed] Only the session's status record follows its current prompt.
// Separately keyed requests can share a session and outlive the prompt.
fn current_session(state: &DaemonState, row: &NotificationRow) -> Result<Option<TaskRecord>, No> {
    let content = &row.content;
    let task = source(state, &content.refs);
    if row.has_question_deadline() {
        return Ok(task);
    }
    let pause = terminal_pause(row).is_some();
    if (pause || content.refs.mission.is_none()) && session_ended(&content.refs, task.as_ref()) {
        return Err(No::new(Refusal::Gone, CLOSED));
    }
    if pause
        && task
            .as_ref()
            .is_none_or(|task| !records::current_prompt(task, content))
    {
        return Err(changed());
    }
    Ok(task)
}

/// The minute sample for Usage only needs the session IDs. A client's
/// own questions can be waiting on a hook without a row in the store.
pub(super) fn waiting_sessions(state: &DaemonState) -> Option<HashSet<String>> {
    let db = state.vapor_store().ok()?;
    let open = db
        .home_queue(state.notifications().recovering_results())
        .ok()?;
    let waiting = open.into_iter().filter(|row| {
        row.content.refs.session.is_some()
            && kind(row.content.need).waits_for_person()
            && !row.decision().is_some_and(|d| d.requested)
            && current_session(state, row).is_ok()
    });
    let mut sessions: HashSet<_> = waiting.filter_map(|row| row.content.refs.session).collect();
    sessions.extend(state.notifications().menus.native_sessions(state)?);
    Some(sessions)
}

/// Mission questions and questions with a deadline can outlive their session.
fn need(
    state: &DaemonState,
    db: Option<&VaporStore>,
    row: &NotificationRow,
    login: Option<String>,
) -> Option<Need> {
    if state.notifications().awaiting_recovery(row) {
        return None;
    }
    let content = &row.content;
    let refs = &content.refs;
    let task = current_session(state, row).ok()?;
    let member = task.as_ref().and_then(mission_of).map(|(id, _)| id.into());
    let mission = refs.mission.clone().or(member);
    let mut need = Need {
        decision: row.decision(),
        id: row.id.clone(),
        kind: if row.result_mission().is_some() {
            NeedKind::MissionResult
        } else {
            kind(content.need)
        },
        from: from(state, db, login, task.as_ref(), mission.as_deref()),
        client: task.as_ref().map(sessions::client),
        session: refs.session.clone(),
        mission,
        text: text(content),
        detail: None,
        held: None,
        care: false,
        unchecked: unchecked(content),
        failed: content.need == Asks::Error,
        reply: reply(content),
        since: row.life.opened.millis() / 1000,
        until: content
            .request
            .as_ref()
            .and_then(|request| request.expires)
            .filter(|_| row.has_question_deadline())
            .map(|at| at.millis() / 1000),
        seen: row.life.updated.millis().to_string(),
    };
    // Keep the original title and edit intact. Only the person reading
    // the request gets context, never the notification or its receipt.
    if content.origin.signal == "mission_edit" && need.kind == NeedKind::Permission {
        need.detail = db.and_then(|db| super::missions::title_context(db, &row.id));
    }
    // [missions.stop] A result can survive an upgrade. Leave the saved
    // notification, its version, and the manager's own words intact.
    if need.kind == NeedKind::MissionResult
        && !need.failed
        && matches!(
            content.title.as_str(),
            "Mission finished" | "Mission paused. The manager marked the brief complete."
        )
        && let Some(report) = need.text.strip_prefix(&content.title)
    {
        need.text = format!("{}{report}", vapor_core::missions::stop::COMPLETION_TITLE);
        if let wire::Reply::One { answers } = &mut need.reply {
            for answer in answers {
                if answer.label == vapor_core::missions::stop::KEEP_PAUSED {
                    answer.label = vapor_core::missions::stop::KEEP_RESULT.into();
                }
            }
        }
    }
    if row.has_question_deadline() && session_ended(refs, task.as_ref()) {
        need.text.insert_str(0, "The session ended. ");
    }
    steps::offer(state, row, task.as_ref(), &mut need);
    if row.key == "rex/ended-sessions" {
        describe_interruptions(state, &mut need.text);
    }
    // [queue.unsure] A dialog can be a menu, a question, or another prompt.
    let hint = wire::client_prompt_hint(&need.text)
        .or_else(|| content.body.is_none().then_some(vapor_proto::CLIENT_DIALOG));
    if let Some(session) = question(row) {
        need.kind = NeedKind::CheckSession;
        if let Some(hint) = hint {
            need.text = hint.into();
        }
        state.notifications().menus.questions.show(
            session,
            task.as_ref().and_then(|t| t.pid),
            &mut need,
        );
    }
    if let Some(session) = prompt(row) {
        let menus = &state.notifications().menus;
        match menus.shown(session, task.as_ref().and_then(|task| task.pid)) {
            Shown::Menu { menu, seen } => {
                need.kind = NeedKind::Permission;
                let answers = [ALLOW, REJECT].into_iter().filter_map(known).collect();
                need.reply = wire::Reply::One { answers };
                let place = held::Place {
                    folder: task.as_ref().map_or("", |task| task.cwd.as_str()),
                    home: &state.effective_home_dir(),
                };
                let review = menus.held.why(session, &menu.text, place);
                // A named risk says more than any other words.
                let why = [review, menu.held].into_iter().flatten();
                let why = why.max_by_key(|why| needs_care(why));
                need.care = menu.care || why.as_deref().is_some_and(needs_care);
                need.held = why.as_deref().and_then(held::brief);
                (need.text, need.detail, need.seen) = (menu.text, menu.detail, seen);
            }
            Shown::Pressed => return None,
            Shown::Nothing if hint.is_none() => {}
            unread @ (Shown::Suspended(_) | Shown::Nothing) => {
                if let Shown::Suspended(seen) = unread {
                    need.seen = seen;
                }
                need.kind = NeedKind::CheckSession;
                // [queue.unsure] A model picker and an approval menu can
                // carry the same status. Only the live menu identifies an approval.
                need.text = match hint {
                    Some(vapor_proto::CLIENT_CHOICES) => vapor_proto::CLIENT_CHOICES,
                    _ => vapor_proto::CLIENT_DIALOG,
                }
                .into();
            }
        }
    }
    Some(need)
}

/// Use the sessions in the offer. Until the daemon has reconnected to Rex
/// after a restart, the marks on disk are all it knows about that offer.
fn describe_interruptions(state: &DaemonState, text: &mut String) {
    let guard = state.ended_with_rex().try_lock().ok();
    let named = guard.as_deref().and_then(Option::as_ref);
    let started = crate::rex_link::started(state);
    let count = state.count_tasks(|task| {
        if !crate::tasks::cut_off(task) || !lost::marked(task) {
            return false;
        }
        if let Some(ids) = named {
            return ids.contains(&task.id);
        }
        task.host_id.as_ref() == Some(state.host_id())
            && mission_of(task).is_none()
            && actions::lost_pane(task).is_some()
            && actions::conversation(task).is_some()
            && started.is_none_or(|at| {
                task.session_id
                    .as_ref()
                    .and_then(|id| id.began())
                    .is_some_and(|began| began <= at)
            })
    });
    if count > 0 {
        *text = text.trim_end_matches('.').to_owned();
        if !text.starts_with("1 ") {
            text.push_str(&format!(", {count} of them"));
        }
        text.push_str(" in the middle of work.");
    }
}

fn terminal_pause(row: &NotificationRow) -> Option<&str> {
    let content = &row.content;
    let session = content.refs.session.as_deref()?;
    (content.origin.how == How::Detected
        && content.origin.signal == "terminal"
        && row.key == pause_key(session, content.need))
    .then_some(session)
}

/// The session whose client asks for permission in its own pane.
fn prompt(row: &NotificationRow) -> Option<&str> {
    terminal_pause(row).filter(|_| row.content.need == Asks::Permission)
}

/// A review of a completed reply has no client form. It can only open
/// the session, even if a poll from an earlier dialog arrives late.
fn client_question(message: Option<&str>) -> bool {
    message != Some(wire::TurnEnd::Input.label())
}

fn question(row: &NotificationRow) -> Option<&str> {
    terminal_pause(row).filter(|_| {
        row.content.need == Asks::Question && client_question(row.content.body.as_deref())
    })
}

fn kind(need: Asks) -> NeedKind {
    match need {
        Asks::Question => NeedKind::Question,
        Asks::Permission => NeedKind::Permission,
        Asks::Auth => NeedKind::SignIn,
        Asks::Limit => NeedKind::Usage,
        _ => NeedKind::Review,
    }
}

fn from(
    state: &DaemonState,
    db: Option<&VaporStore>,
    login: Option<String>,
    task: Option<&TaskRecord>,
    mission: Option<&str>,
) -> String {
    let mission = || Some(db?.mission_record(mission?).ok()??.title);
    task.map(|task| sessions::title(state, task))
        .or_else(mission)
        .or(login)
        .unwrap_or_else(|| "Vapor".into())
}

/// All of a record's words. The screen shows a [`Need::detail`] with less weight, so only what a
/// client says about its own prompt goes there, and nothing that an agent wrote.
fn text(content: &Content) -> String {
    // The title of a prompt that Vapor saw only says what kind it is.
    let seen = content.origin.how == How::Detected && content.body.is_some();
    // A manager's question stores the full text alongside a one-line preview.
    let preview = content.need == Asks::Question
        && content.origin.signal == "manager"
        && content.refs.mission.is_some()
        && content
            .body
            .as_deref()
            .is_some_and(|body| vapor_store::missions::notification_title(body) == content.title);
    let title = (!seen && !preview).then_some(&content.title);
    let words = title
        .into_iter()
        .chain(&content.body)
        .chain(&content.detail);
    words.map(String::as_str).collect::<Vec<_>>().join("\n")
}

fn say(id: &str, label: &str) -> Answer {
    Answer {
        id: id.into(),
        label: label.into(),
        covers: None,
        opens: false,
    }
}

/// An answer that Vapor knows, called what it does.
fn known(id: &str) -> Option<Answer> {
    let label = match id {
        ALLOW => "Allow once",
        "allow_always" => "Always allow",
        REJECT => "Reject",
        "reject_always" => "Always reject",
        "approve" => "Approve",
        "decline" => "Decline",
        _ => return None,
    };
    Some(say(id, label))
}

/// Whether a session stopped at a limit, and goes on by itself when a login has room. One that
/// asks what to do about a limit waits for the answer.
fn waits(content: &Content) -> bool {
    let kept = |words: &String| words.ends_with(vapor_proto::KEPT_BY_TEXT);
    content.need == Asks::Limit
        && content.origin.how == How::Detected
        && content.refs.session.is_some()
        && !content.body.as_ref().is_some_and(kept)
}

/// Whether Vapor itself asks.
fn ours(content: &Content) -> bool {
    content.origin.signal == "daemon"
}

/// Whether somebody wrote a request for leave themself. Vapor checks only what a client shows
/// in its own pane.
fn unchecked(content: &Content) -> bool {
    let mut actions = content.request.iter().flat_map(|request| &request.actions);
    let leave = content.need == Asks::Permission || actions.any(|a| known(&a.id).is_some());
    leave && content.origin.how == How::Declared && !ours(content)
}

/// How a record can be answered. An option's ID is its place in the list.
fn reply(content: &Content) -> wire::Reply {
    let request = content.request.as_ref();
    let Some(request) = request.filter(|r| r.answer_path == AnswerPath::Mailbox) else {
        return wire::Reply::Pane;
    };
    // An asker can keep an answer for other places, and the record refuses it from here.
    let here = |s: &[String]| s.is_empty() || s.iter().any(|s| s == vapor_notify::TERMINAL);
    let actions = request.actions.iter().filter(|a| here(&a.surfaces));
    let offers = |id: &str| actions.clone().any(|action| action.id == id);
    // Only Vapor's own requests may have other words for an answer that it knows.
    let ours = ours(content);
    let mut answers: Vec<_> = actions
        .clone()
        .filter_map(|action| match known(&action.id) {
            Some(_) if ours => Some(say(&action.id, &action.label)),
            known => known,
        })
        .collect();
    // The asker's own words stand alone. Beside one of ours, they could say the opposite.
    let several = answers.is_empty() && offers("choose_many");
    if answers.is_empty() && (several || offers("choose")) {
        let options = request.answer.iter().flat_map(|answer| &answer.options);
        let options = options.enumerate();
        answers.extend(options.map(|(n, option)| say(&n.to_string(), option)));
    }
    if offers("reply") {
        if answers.is_empty() {
            return wire::Reply::Text;
        }
        answers.push(say(OTHER, "Other…"));
    } else if offers("dismiss") {
        // With words of their own, the person can say no in them.
        answers.push(say("dismiss", "Dismiss"));
    }
    if answers.is_empty() {
        wire::Reply::Pane
    } else if several {
        wire::Reply::Several { answers }
    } else {
        wire::Reply::One { answers }
    }
}

/// The reverse of [`reply`]. The record checks that it offers this.
fn given(request: &Request, given: Given) -> Result<vapor_notify::Given, No> {
    let options = request.answer.as_ref().map(|answer| &answer.options);
    let option = |id: &str| options?.get(id.parse::<usize>().ok()?);
    let (action, value, text) = match given {
        Given::Text(text) => ("reply".into(), None, Some(text.trim().into())),
        Given::WithText { .. } => return Err(changed()),
        Given::Several(ids) => {
            let picked: Vec<_> = ids.iter().map(|id| option(id)).collect();
            ("choose_many".into(), Some(json!(picked)), None)
        }
        Given::One(id) => match option(&id) {
            Some(option) => ("choose".into(), Some(json!(option)), None),
            None => (id, None, None),
        },
    };
    Ok(vapor_notify::Given {
        action,
        value,
        text,
    })
}

/// Refuses when `seen` no longer names what is waiting. The caller has checked that no session
/// sent this.
pub(crate) async fn answer(
    state: &DaemonState,
    need: String,
    seen: String,
    answer: Given,
) -> Reply {
    let seen = state.notifications().menus.below.original(&need, seen)?;
    if let Some(text) = answer.written()
        && !(1..=record::MAX_TEXT).contains(&text.trim().chars().count())
    {
        return Err(No::new(
            Refusal::Failed,
            "Write an answer of up to 4,000 characters.",
        ));
    }
    if need.starts_with("native-") {
        return state
            .notifications()
            .menus
            .native
            .answer(state, &need, &seen, answer)
            .await;
    }
    let row = find(state, need.clone()).await?;
    if let Given::Text(text) = &answer
        && let Some(say) = vapor_core::missions::unclear(&row.key, text)
    {
        return Err(No::new(Refusal::Failed, say));
    }
    if let Some(session) = question(&row) {
        return questions::submit(state, session, &row.id, &seen, answer).await;
    }
    let Some(session) = prompt(&row) else {
        if let Some(opened) = steps::start(state, &row, &seen, &answer).await {
            return opened;
        }
        lost::check(state, &row.key, &answer).await?;
        let step = move |_: &VaporStore, row: &NotificationRow| {
            let request = row.content.request.as_ref().ok_or_else(changed)?;
            Ok(Step::Answer {
                given: given(request, answer)?,
                seen: Some(Timestamp::from_millis(seen.parse().map_err(|_| changed())?)),
            })
        };
        return take(state, row, step).await;
    };
    let allow = match &answer {
        Given::One(id) if id == ALLOW => true,
        Given::One(id) if id == REJECT => false,
        _ => return Err(No::new(Refusal::Changed, CHANGED)),
    };
    let notes = state.notifications();
    let delivered = notes.menus.press(session, &seen, allow).await;
    if delivered == Delivery::Pressed {
        let state = state.clone();
        crate::spawn_background(async move {
            // The prompt comes back when the client asks for the same thing again.
            tokio::time::sleep(menus::SETTLE).await;
            touch(&state);
        });
        return Ok(HomeReply::Done);
    }
    // Someone may have answered in the pane.
    find(state, need).await?;
    Err(match delivered {
        Delivery::Unknown => No::new(Refusal::Failed, UNSURE),
        _ => No::new(Refusal::Changed, CHANGED),
    })
}

/// [queue.first] Check the live record, including Later on another screen. A
/// permission menu may have a newer version than the notification itself.
pub(crate) fn idle_source(
    state: &DaemonState,
    id: &str,
    seen: &str,
    at: Timestamp,
) -> Option<String> {
    let db = state.vapor_store().ok()?;
    let row = db.notification(id).ok()??;
    let age = at.millis().checked_sub(row.life.opened.millis())?;
    if row.life.state != vapor_notify::State::Open
        || row.life.snoozed_until.is_some()
        || row
            .content
            .request
            .as_ref()
            .and_then(|r| r.expires)
            .is_some_and(|t| t <= at)
        || !(wire::IDLE_MS..=wire::IDLE_MS + 3_000).contains(&age)
    {
        return None;
    }
    let n = need(state, Some(&db), &row, None)?;
    if n.seen != seen
        || !matches!(n.kind, NeedKind::Permission | NeedKind::Question)
        || n.reply == wire::Reply::Pane
    {
        return None;
    }
    let task = state.get_task(n.session.as_deref()?)?;
    if task.host_id.as_ref() != Some(state.host_id())
        || actions::ended(&task).is_some()
        // The person can answer it where they are.
        || state.notifications().menus.below.shows(&task.id, id)
    {
        return None;
    }
    task.rex_block
}

/// Puts an item last. The time only says in which order, so it comes after every other one, also
/// when the clock stands still or goes back.
pub(crate) async fn later(state: &DaemonState, need: String) -> Reply {
    if need.starts_with("native-") {
        return state.notifications().menus.native.later(state, &need);
    }
    let row = find(state, need).await?;
    let step = |db: &VaporStore, _: &NotificationRow| {
        let last = db.last_snooze().map_err(|_| failed())?;
        let next = last.map_or(0, |last| last.millis() + 1);
        let until = next.max(now().millis() + MAX_SNOOZE_MS / 2);
        Ok(Step::Snooze(Timestamp::from_millis(until)))
    };
    take(state, row, step).await
}

/// The open record with this ID.
async fn find(state: &DaemonState, need: String) -> Result<NotificationRow, No> {
    let store = state.clone();
    let row = crate::blocking::run(move || store.vapor_store().ok()?.notification(&need).ok());
    match row.await {
        Ok(Some(Some(row))) => match &row.life.resolution {
            Some(resolution) => Err(ended(state, resolution, &row)),
            None => current_session(state, &row).map(|_| row),
        },
        Ok(Some(None)) => Err(No::new(Refusal::Gone, "It was taken back.")),
        _ => Err(failed()),
    }
}

async fn take(
    state: &DaemonState,
    row: NotificationRow,
    step: impl FnOnce(&VaporStore, &NotificationRow) -> Result<Step, No> + Send + 'static,
) -> Reply {
    let state = state.clone();
    let done = crate::blocking::run(move || {
        let db = state.vapor_store().map_err(|_| failed())?;
        let step = step(&db, &row)?;
        match records::person_step(&state, &db, &row, &step).map_err(|_| failed())? {
            Ok(Some(_)) => Ok(HomeReply::Done),
            Ok(None) => Err(No::new(Refusal::Gone, "It was taken back.")),
            Err(Refused::Resolved(resolution)) => Err(ended(&state, &resolution, &row)),
            Err(Refused::Stale | Refused::Invalid(_)) => Err(changed()),
        }
    });
    done.await.unwrap_or_else(|_| Err(failed()))
}

// [queue.person-answers] A pane draft may wrap the version shown on Home. The
// store rechecks the id and version in the same operation as each read or write.
async fn decision_version(
    state: &DaemonState,
    id: String,
    seen: String,
) -> Result<(NotificationRow, Timestamp), No> {
    let seen = state.notifications().menus.below.original(&id, seen)?;
    let row = find(state, id).await?;
    row.decision().ok_or_else(changed)?;
    let version = Timestamp::from_millis(seen.parse().map_err(|_| changed())?);
    if version.millis().to_string() != seen {
        return Err(changed());
    }
    Ok((row, version))
}

pub(crate) async fn compare(state: &DaemonState, need: String, seen: String) -> Reply {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let (row, version) = decision_version(state, need, seen).await?;
    let state = state.clone();
    crate::blocking::run(move || {
        let db = state.vapor_store().map_err(|_| failed())?;
        let pair = db
            .decision_images(&row.id, version)
            .map_err(|_| failed())?
            .ok_or_else(changed)?;
        Ok(HomeReply::Comparison {
            images: Box::new(wire::Comparison {
                before: STANDARD.encode(pair.before),
                after: STANDARD.encode(pair.after),
            }),
        })
    })
    .await
    .unwrap_or_else(|_| Err(failed()))
}

pub(crate) async fn request_info(
    state: &DaemonState,
    need: String,
    seen: String,
    text: String,
) -> Reply {
    let (row, version) = decision_version(state, need, seen).await?;
    let state = state.clone();
    crate::blocking::run(move || {
        let db = state.vapor_store().map_err(|_| failed())?;
        match records::person_request_info(&state, &db, &row, version, &text)
            .map_err(|_| failed())?
        {
            Ok(()) => Ok(HomeReply::Done),
            Err(Refused::Invalid(why)) => Err(No::new(Refusal::Failed, why)),
            Err(Refused::Resolved(_) | Refused::Stale) => Err(changed()),
        }
    })
    .await
    .unwrap_or_else(|_| Err(failed()))
}

fn changed() -> No {
    No::new(Refusal::Changed, "It changed. Read it again.")
}

fn failed() -> No {
    No::new(Refusal::Failed, "Vapor couldn't save that. Try again.")
}

/// Why an item has no answer to give any more.
fn ended(state: &DaemonState, resolution: &Resolution, row: &NotificationRow) -> No {
    let content = &row.content;
    let words = match resolution.reason {
        Reason::Answered => "Already answered.",
        Reason::Cleared if content.origin.signal == "mission_edit" => {
            "The mission changed. This edit was canceled."
        }
        Reason::Cleared if question(row).is_some() || prompt(row).is_some() => "That prompt ended.",
        Reason::Cleared if content.refs.session.is_some() => "Answered in the session.",
        Reason::Cleared => "Already done.",
        Reason::Expired => "The time to answer is over.",
        Reason::Withdrawn
            if session_ended(&content.refs, source(state, &content.refs).as_ref()) =>
        {
            CLOSED
        }
        Reason::Withdrawn => "It was taken back.",
        Reason::Superseded => "The question was replaced.",
    };
    No::new(Refusal::Gone, words)
}

// [usage.login] [usage.forecast] A session that ran vapor ask looks busy
// in its own record. Reviews and requests for other sessions leave it working.
#[cfg(test)]
#[test]
fn working_agents_wait_for_their_own_questions_only() {
    let state = tests::state();
    for id in ["asking", "working"] {
        state.hold_tasks().upsert(sessions::tests::task(id));
    }
    tests::ask(&state, "Should we go on?", Some("asking"), 100, tests::TEXT);
    tests::ask(&state, "Which branch?", None, 110, tests::TEXT);
    let mut review = tests::content("Ready for review", Some("working"), tests::TEXT);
    review.need = Asks::Review;
    review.request = None;
    tests::open(&state, review, 120);
    assert_eq!(
        waiting_sessions(&state),
        Some(HashSet::from(["asking".to_owned()]))
    );
}

// [queue.first] [queue.changed]
#[cfg(test)]
#[tokio::test]
async fn an_unreadable_queue_keeps_the_question_until_a_good_read_says_it_is_gone() {
    let dir = crate::TempDir::new("queue-read");
    let pool = Some(dir.join("pool.json"));
    let state = DaemonState::new(Default::default(), pool, None).with_home_dir(dir.to_path_buf());
    let mut question = crate::resets::item(None, "New page".into(), "What name?".into(), None);
    question.need = Asks::Question;
    question.request = Some(
        serde_json::from_value(json!({
            "answer": {"kind": "text"}, "answer_path": "mailbox",
            "actions": [{"id": "reply", "label": "Reply"}]
        }))
        .unwrap(),
    );
    crate::claude_login::tell(&state, "page", question);
    let shown = read(&state);
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].reply, wire::Reply::Text);

    let db = state.vapor_store().unwrap();
    let raw = vapor_store::sqlite_ffi::open_raw_for_tests(state.database_path().unwrap()).unwrap();
    let interrupt = || {
        raw.execute_batch("ALTER TABLE notifications RENAME TO unavailable")
            .unwrap();
        assert!(db.needs_you().is_err());
    };
    interrupt();
    assert_eq!(read(&state.clone()), shown);
    let restarted = state.restarted().with_home_dir(dir.to_path_buf());
    assert!(read(&restarted).is_empty());
    // The list is for display only. An answer must still reach the store.
    let item = &shown[0];
    let words = Given::Text("Pages".into());
    assert_eq!(
        answer(&state, item.id.clone(), item.seen.clone(), words).await,
        Err(failed())
    );

    raw.execute_batch("ALTER TABLE unavailable RENAME TO notifications")
        .unwrap();
    // Without a new session report, a quiet feed must wake up to try the read again.
    let mut wake = state.home_signal().subscribe();
    records::tick(&state, now()).unwrap();
    assert!(wake.has_changed().unwrap());
    wake.borrow_and_update();
    records::tick(&state, now()).unwrap();
    assert!(!wake.has_changed().unwrap());
    assert_eq!(read(&state), shown);
    crate::claude_login::settle(&state, "page");
    assert!(read(&state).is_empty());
    interrupt();
    assert!(read(&state).is_empty());
}

#[cfg(test)]
#[path = "needs_tests.rs"]
pub(super) mod tests;
