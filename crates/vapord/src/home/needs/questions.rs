// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Volatile question content, tied to the authenticated process holding the
//! terminal. Only the long poll for this revision can take an answer.

use super::*;
use crate::{events_v2::HostRule, http::Peer, tokens::Writer};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{ConnectInfo, State},
    http::StatusCode,
};
use std::{collections::HashMap, time::Duration};
use tokio::{
    sync::oneshot,
    time::{Instant, timeout},
};
use vapor_notify::question::{self as q, Form, Input, Report, Value, WriteIn};
use vapor_proto::session_approval::valid_instance;
use vapor_store::locks::Mutex;

const HOLD: Duration = Duration::from_secs(20);

#[derive(Default)]
pub(super) struct Questions(Mutex<HashMap<String, Live>>);

// [queue.changed] Consecutive questions can occupy the same queue row.
enum Binding {
    BeforeStatus,
    Shown(String),
    ReceiptOnly,
}

struct Live {
    pid: u32,
    instance: String,
    revision: u128,
    binding: Binding,
    form: Form,
    hint: Option<String>,
    last: Instant,
    ready: PollReady,
    waiting: Option<oneshot::Sender<q::Answer>>,
    sent: Option<Sent>,
    reading: Option<(u64, oneshot::Sender<HomeReply>)>,
}

struct Sent {
    done: oneshot::Sender<bool>,
    control: bool,
}

impl Live {
    fn seen(&self) -> String {
        match self.form.controls() {
            Input::Reveal => wire::queued_version(self.revision, self.form.id),
            Input::Menu { answers, .. } => {
                wire::menu_version(self.revision, self.form.id, *answers)
            }
            input => vapor_proto::below::terminal_version(
                self.revision,
                self.form.id,
                matches!(input, Input::Native { .. }),
            ),
        }
    }

    fn dispatch(
        &mut self,
        pid: Option<u32>,
        request: &str,
        seen: &str,
        value: Value,
    ) -> Result<u64, No> {
        if Some(self.pid) != pid
            || !matches!(&self.binding, Binding::Shown(id) if id == request)
            || self.seen() != seen
            || !self.ready.is_open()
            || self.sent.is_some()
            || self.reading.is_some()
            || self.last.elapsed() >= HOLD
        {
            return Err(changed());
        }
        // [queue.changed] Keep the poll and revision when the terminal
        // could not verify the edit. Home can correct it in the same field.
        if let (Input::WithDraft { room, .. }, Value::Text(text)) = (&self.form.input, &value) {
            if let Some(why) = vapor_vt::question::edit_problem(text, *room) {
                return Err(No::new(
                    Refusal::Failed,
                    format!("{why} Choose Open to finish in Codex."),
                ));
            }
            if vapor_core::typed_input::check(text).is_err() {
                return Err(No::new(
                    Refusal::Failed,
                    "Choose Open to type this answer in Codex.",
                ));
            }
        }
        if matches!(self.form.input, Input::Native { .. })
            && let Value::Text(text)
            | Value::Several {
                text: Some(text), ..
            } = &value
            && let Some(why) = vapor_core::question::terminal_edit_problem(text)
        {
            return Err(No::new(Refusal::Failed, why));
        }
        if !self.form.accepts(&value) {
            return Err(changed());
        }
        let issued_ms = vapor_os::terminal::continuous_millis().ok_or_else(changed)?;
        self.waiting
            .take()
            .ok_or_else(changed)?
            .send(q::Answer {
                id: self.form.id,
                value,
                issued_ms,
            })
            .map_err(|_| changed())?;
        Ok(issued_ms)
    }
}

impl Questions {
    pub(super) fn forget(&self, session: &str) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session);
    }

    /// A status change ends the offer even if no screen ever read it.
    /// A dispatched answer can still get a receipt for the old request.
    pub(super) fn retire(&self, session: &str, another_question: bool) {
        let mut table = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(live) = table.get_mut(session) {
            if live.sent.is_some() {
                live.binding = Binding::ReceiptOnly;
            } else if another_question && matches!(live.binding, Binding::Shown(_)) {
                // [queue.changed] The second form can beat its status to Home.
                // Close the poll. Only the same wrapper renewing the exact
                // form in offer() can restore controls with this draft.
                live.waiting = None;
                live.reading = None;
            } else {
                table.remove(session);
            }
        }
    }

    pub(super) fn show(&self, session: &str, pid: Option<u32>, need: &mut Need) {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(live) = guard.get_mut(session).filter(|l| Some(l.pid) == pid) else {
            return;
        };
        let shown = match &live.binding {
            Binding::ReceiptOnly => return,
            Binding::Shown(id) if id != &need.id => return,
            Binding::Shown(_) => true,
            Binding::BeforeStatus => false,
        };
        // [queue.changed] A poll can time out before its renewal reaches us.
        // Retain only the version so the screen can keep a private draft.
        if !(live.ready.is_open() && live.waiting.is_some() && live.last.elapsed() < HOLD
            || live
                .sent
                .as_ref()
                .is_some_and(|sent| !sent.done.is_closed())
            || live
                .reading
                .as_ref()
                .is_some_and(|(_, reply)| !reply.is_closed()))
        {
            if shown {
                need.seen = live.seen();
            }
            return;
        }
        // [queue.changed] The first status can follow the form. A later
        // pause in the same process must never inherit these choices.
        if !shown {
            live.binding = Binding::Shown(need.id.clone());
        }
        need.seen = live.seen();
        if let Some(sent) = &live.sent {
            if sent.control {
                need.text.clone_from(&live.form.original);
                need.kind = NeedKind::Question;
            } else {
                need.text = "Waiting for the client to confirm your answer.".into();
            }
            need.reply = wire::Reply::One { answers: vec![] };
            return;
        }
        need.text = live.form.original.clone();
        let controls = live.form.controls();
        need.reply = match controls {
            Input::Choices(labels)
            | Input::Menu { labels, .. }
            | Input::WithOther(labels)
            | Input::Native { labels, .. }
            | Input::WithDraft { labels, .. } => {
                let many = matches!(controls, Input::Native { many: true, .. });
                let answers = labels
                    .iter()
                    .enumerate()
                    .map(|(i, label)| {
                        if many {
                            say(&i.to_string(), label)
                        } else {
                            say(&format!("pick-{}", i + 1), label)
                        }
                    })
                    .chain(match controls {
                        Input::WithOther(_)
                        | Input::Native {
                            write: WriteIn::Other,
                            ..
                        } => Some(say(OTHER, "Write an answer…")),
                        Input::WithDraft { .. }
                        | Input::Native {
                            write: WriteIn::Draft,
                            ..
                        } => Some(say(wire::EDIT_DRAFT, "Edit draft…")),
                        _ => None,
                    })
                    .collect();
                if many {
                    wire::Reply::Several { answers }
                } else {
                    wire::Reply::One { answers }
                }
            }
            Input::Reveal => wire::Reply::One {
                answers: vec![say(wire::REVEAL_QUESTION, "Show question")],
            },
            Input::Text => wire::Reply::Text,
            Input::Preview => {
                need.detail = Some(
                    match live
                        .hint
                        .as_deref()
                        .or_else(|| vapor_core::question::possible(&need.text))
                    {
                        Some(ask) => {
                            format!("Possible question · {ask}\nWaiting for the client’s controls.")
                        }
                        None => "Waiting for a complete question and its controls.".into(),
                    },
                );
                wire::Reply::Pane
            }
        };
        if need.reply != wire::Reply::Pane {
            need.kind = NeedKind::Question;
        }
    }

    fn offer(
        &self,
        session: &str,
        pid: u32,
        r: Report,
        ready: PollReady,
    ) -> Result<(bool, Option<oneshot::Receiver<q::Answer>>), StatusCode> {
        let mut table = self.0.lock().unwrap_or_else(|e| e.into_inner());
        table.retain(|_, l| l.last.elapsed() < HOLD + Duration::from_secs(10));
        let previous = table
            .get_mut(session)
            .filter(|l| l.pid == pid && l.instance == r.instance);
        let (tx, rx) = oneshot::channel();
        if let Some(l) = previous {
            if let Some(receipt) = r.took
                && l.form.id == receipt.id
                && let Some(sent) = l.sent.take()
            {
                let _ = sent.done.send(receipt.pressed);
            }
            if let Some(form) = &r.form {
                if form.id < l.form.id
                    || (form.id == l.form.id
                        && (l.form != *form
                            || matches!(l.binding, Binding::ReceiptOnly)
                            || l.sent.is_some()
                            || r.took.is_some()))
                {
                    return Err(StatusCode::CONFLICT);
                }
                if l.form == *form {
                    let reconnected = l.waiting.is_none();
                    l.ready = ready;
                    l.waiting = Some(tx);
                    l.last = Instant::now();
                    return Ok((reconnected, Some(rx)));
                }
            }
        }
        let Some(form) = r.form else {
            if let Some(receipt) = r.took
                && table.get(session).is_some_and(|l| l.form.id > receipt.id)
            {
                return Err(StatusCode::CONFLICT);
            }
            let changed = table
                .get(session)
                .is_some_and(|l| l.pid == pid && l.instance == r.instance);
            if changed {
                table.remove(session);
            }
            return Ok((changed, None));
        };
        let revision = menus::registration().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        table.insert(
            session.into(),
            Live {
                pid,
                instance: r.instance,
                binding: Binding::BeforeStatus,
                form,
                hint: None,
                revision,
                last: Instant::now(),
                ready,
                waiting: Some(tx),
                sent: None,
                reading: None,
            },
        );
        Ok((true, Some(rx)))
    }

    /// [queue.changed] A reply goes directly to the waiting screen once
    /// the same poll can accept an edit. Do not store it in the table.
    fn opened(&self, session: &str, ready: &PollReady, draft: Option<q::Draft>) {
        let mut table = self.0.lock().unwrap_or_else(|e| e.into_inner());
        ready.open();
        if let Some(live) = table.get_mut(session)
            && Arc::ptr_eq(&ready.0, &live.ready.0)
            && let Some((issued, reply)) = live.reading.take()
            && let Some(draft) = draft
            && draft.issued_ms == issued
            && live.form.accepts(&Value::ReadDraft)
            && (draft.text.is_empty() && !draft.picks.is_empty()
                || q::valid_draft(&draft.text) && vapor_core::question::shareable(&draft.text))
        {
            let text = wire::AnswerDraft(draft.text);
            let picks = draft.picks;
            let result = match &live.form.input {
                Input::WithDraft { room, .. } if picks.is_empty() => {
                    HomeReply::AnswerDraft { text, room: *room }
                }
                Input::Native { many, labels, .. }
                    if picks.is_empty() || *many && q::valid_picks(&picks, labels.len()) =>
                {
                    HomeReply::PaneDraft { text, picks }
                }
                _ => return,
            };
            let _ = reply.send(result);
        }
    }

    fn send(
        &self,
        session: &str,
        pid: Option<u32>,
        request: &str,
        seen: &str,
        answer: Given,
    ) -> Result<oneshot::Receiver<bool>, No> {
        let mut table = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let live = table.get_mut(session).ok_or_else(changed)?;
        let control = matches!(&answer, Given::One(id) if wire::question_control(seen, id));
        let value = match answer {
            Given::One(s) if s == wire::REVEAL_QUESTION => Value::Reveal,
            Given::One(s) => Value::Choice(
                s.strip_prefix("pick-")
                    .and_then(|n| n.parse().ok())
                    .ok_or_else(changed)?,
            ),
            Given::Text(s) => Value::Text(s),
            Given::WithText { picks, text } => Value::Several {
                picks,
                text: Some(text),
            },
            Given::Several(ids) => Value::Several {
                picks: ids
                    .iter()
                    .map(|id| id.parse().ok())
                    .collect::<Option<_>>()
                    .ok_or_else(changed)?,
                text: None,
            },
        };
        live.dispatch(pid, request, seen, value)?;
        let (done, rx) = oneshot::channel();
        live.sent = Some(Sent { done, control });
        Ok(rx)
    }

    fn read(
        &self,
        session: &str,
        pid: Option<u32>,
        request: &str,
        seen: &str,
    ) -> Result<oneshot::Receiver<HomeReply>, No> {
        let mut table = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let live = table.get_mut(session).ok_or_else(changed)?;
        let issued = live.dispatch(pid, request, seen, Value::ReadDraft)?;
        let (reply, rx) = oneshot::channel();
        live.reading = Some((issued, reply));
        Ok(rx)
    }
}

pub(crate) async fn read_answer(state: &DaemonState, need: String, seen: String) -> Reply {
    if vapor_proto::below::pane_draft(&seen) {
        return state
            .notifications()
            .menus
            .below
            .read_draft(state, &need, &seen)
            .await;
    }
    let row = find(state, need).await?;
    let session = question(&row).ok_or_else(changed)?;
    let task = state.get_task(session).ok_or_else(changed)?;
    let rx = state
        .notifications()
        .menus
        .questions
        .read(session, task.pid, &row.id, &seen)?;
    timeout(Duration::from_millis(q::LIFETIME_MS), rx)
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(changed)
}

// [queue.changed] [queue.answer-once]
pub(super) async fn submit(
    state: &DaemonState,
    session: &str,
    request: &str,
    seen: &str,
    value: Given,
) -> Reply {
    let task = state.get_task(session).ok_or_else(changed)?;
    let rx = state
        .notifications()
        .menus
        .questions
        .send(session, task.pid, request, seen, value)?;
    touch(state);
    let outcome = timeout(Duration::from_millis(q::LIFETIME_MS + 1000), rx).await;
    touch(state);
    match outcome {
        Ok(Ok(true)) => Ok(HomeReply::Done),
        Ok(Ok(false)) => Err(changed()),
        _ => Err(No::new(
            Refusal::Failed,
            "The client didn't confirm your answer. Vapor won't repeat it.",
        )),
    }
}

// [queue.changed] A cancelled or expired poll leaves the prompt in its pane.
// Keep its highest form id, and never affect a replacement poll.
struct Poll {
    state: DaemonState,
    session: String,
    receiver: oneshot::Receiver<q::Answer>,
}

impl Drop for Poll {
    fn drop(&mut self) {
        let mut table = self
            .state
            .notifications()
            .menus
            .questions
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.receiver.close();
        if let Some(live) = table.get_mut(&self.session)
            && live
                .waiting
                .as_ref()
                .is_some_and(oneshot::Sender::is_closed)
        {
            live.waiting = None;
            live.reading = None;
            drop(table);
            touch(&self.state);
        }
    }
}

pub(crate) async fn report(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    Extension(rule): Extension<HostRule>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    body: Bytes,
) -> Result<Json<q::Reply>, StatusCode> {
    let mut r: Report = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    if !matches!(rule, HostRule::Loopback(_) | HostRule::Socket)
        || !matches!(writer,Writer::Wrapper{session} if session==r.session_id)
        || !valid_instance(&r.instance)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    if r.form.as_ref().is_some_and(|f| !f.valid()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let reader = state.clone();
    let draft = r.draft.take();
    let ready = PollReady::default();
    let pending = ready.clone();
    let (changed, wait, id) = crate::blocking::run(move || {
        let _report = reader.report_lock();
        let (id, pid) = menus::wrapper(&reader, &r.session_id, peer.map(|p| p.0.0))
            .ok_or(StatusCode::FORBIDDEN)?;
        let (changed, wait) = reader
            .notifications()
            .menus
            .questions
            .offer(&id, pid, r, pending)?;
        // [queue.changed] A withdrawal has no poll to own the wake if the
        // HTTP call is cancelled. Publish it with the removal.
        if changed && wait.is_none() {
            touch(&reader);
        }
        drop(_report);
        let poll = wait.map(|rx| Poll {
            state: reader,
            session: id.clone(),
            receiver: rx,
        });
        Ok::<_, StatusCode>((changed, poll, id))
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)??;
    let Some(mut poll) = wait else {
        return Ok(Json(q::Reply { answer: None }));
    };
    state
        .notifications()
        .menus
        .questions
        .opened(&id, &ready, draft);
    touch(&state);
    if changed {
        let preview = state
            .notifications()
            .menus
            .questions
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .filter(|l| l.form.input == Input::Preview && l.hint.is_none())
            .map(|l| (l.revision, l.form.original.clone()));
        if let Some((revision, original)) = preview {
            let state = state.clone();
            crate::spawn_background(async move {
                let Some(hint) = crate::prompt_history::automatic::opencode::question_model::hint(
                    &state, &original,
                )
                .await
                else {
                    return;
                };
                let mut queue = state
                    .notifications()
                    .menus
                    .questions
                    .0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(live) = queue
                    .get_mut(&id)
                    .filter(|l| l.revision == revision && l.last.elapsed() < HOLD)
                {
                    live.hint = Some(hint);
                    drop(queue);
                    touch(&state);
                }
            });
        }
    }
    let answer = timeout(HOLD, &mut poll.receiver)
        .await
        .ok()
        .and_then(Result::ok);
    Ok(Json(q::Reply { answer }))
}

// [queue.changed] [queue.person-answers] The draft belongs only to
// the screen that asked for it while this revision was waiting.
#[test]
fn reading_a_draft_does_not_publish_it_or_consume_the_answer() {
    let questions = Questions::default();
    let mut need: Need = serde_json::from_value(json!({
        "id":"n", "kind":"check_session", "from":"Build", "text":"Open session",
        "since":1, "reply":{"with":"pane"}, "seen":"1"
    }))
    .unwrap();
    let mut report = json!({
        "session_id":"s", "instance":"0123456789abcdef0123456789abcdef",
        "form":{"id":7, "original":"Which size?", "input":{"with_draft":{"labels":["Small","Large"],"room":[6,70]}}}
    });
    let offer = |r: &serde_json::Value| {
        let ready = PollReady::default();
        let mut r: Report = serde_json::from_value(r.clone()).unwrap();
        let draft = r.draft.take();
        let poll = questions
            .offer("s", 1, r, ready.clone())
            .unwrap()
            .1
            .unwrap();
        (poll, ready, draft)
    };
    let (mut first, ready, _) = offer(&report);
    ready.open();
    questions.show("s", Some(1), &mut need);
    let seen = need.seen.clone();
    let read = |pid, seen: &str| questions.read("s", Some(pid), "n", seen);
    assert!(read(2, &seen).is_err());
    assert!(read(1, "old").is_err());
    let mut result = read(1, &seen).unwrap();
    let request = first.try_recv().unwrap();
    assert!(request.value == Value::ReadDraft);
    assert!(read(1, &seen).is_err());
    report["draft"] = json!({"issued_ms":request.issued_ms,"text":"My  size "});
    let (mut next, ready, draft) = offer(&report);
    assert!(matches!(
        result.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    questions.opened("s", &ready, draft);
    assert_eq!(
        result.try_recv().unwrap(),
        HomeReply::AnswerDraft {
            text: wire::AnswerDraft("My  size ".into()),
            room: (6, 70),
        }
    );
    questions.show("s", Some(1), &mut need);
    assert_eq!(need.seen, seen);
    assert!(!serde_json::to_string(&need).unwrap().contains("My  size"));
    for invalid in [
        &("Two  ".to_owned() + &"a".repeat(66)),
        "Other",
        &"x".repeat(71),
        &("abc ".repeat(249) + "abcd"),
    ] {
        let refused = questions
            .send("s", Some(1), "n", &seen, Given::Text(invalid.into()))
            .unwrap_err();
        assert_eq!(refused.0, Refusal::Failed);
        assert!(matches!(
            next.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
    }
    let _confirmation = questions
        .send("s", Some(1), "n", &seen, Given::Text("My choice".into()))
        .unwrap();
    assert!(next.try_recv().unwrap().value == Value::Text("My choice".into()));
    questions.forget("s");

    // A renewed poll, even for the same question, must not deliver
    // text to a screen that asked on the previous connection.
    let (mut first, ready, _) = offer(&report);
    ready.open();
    questions.show("s", Some(1), &mut need);
    let mut result = read(1, &need.seen).unwrap();
    report["draft"]["issued_ms"] = json!(first.try_recv().unwrap().issued_ms);
    let (_old, old, draft) = offer(&report);
    let (_new, new, _) = offer(&report);
    questions.opened("s", &old, draft);
    questions.opened("s", &new, None);
    assert!(matches!(
        result.try_recv(),
        Err(oneshot::error::TryRecvError::Closed)
    ));
    for text in [
        "password: synthetic",
        "A\u{2028}B",
        "first\nsecond",
        "    ",
        "  password: synthetic ",
    ] {
        questions.forget("s");
        let (mut waiting, ready, _) = offer(&report);
        ready.open();
        questions.show("s", Some(1), &mut need);
        let mut result = read(1, &need.seen).unwrap();
        let issued = waiting.try_recv().unwrap().issued_ms;
        report["draft"] = json!({"issued_ms":issued,"text":text});
        let (_next, ready, draft) = offer(&report);
        questions.opened("s", &ready, draft);
        assert!(matches!(
            result.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
    }
}

// [queue.unsure] A worker can register the poll while the handler is
// waiting for it, then the connection can close before the handler resumes.
#[test]
fn a_question_waits_for_its_call_to_take_ownership() {
    let questions = Questions::default();
    let mut row: Need = serde_json::from_value(json!({
        "id":"one", "kind":"check_session", "from":"Build", "text":"Open session",
        "since":1, "reply":{"with":"pane"}, "seen":"1"
    }))
    .unwrap();
    let report: Report = serde_json::from_value(json!({
        "session_id":"s1", "instance":"0123456789abcdef0123456789abcdef",
        "form":{"id":1, "original":"Which file?", "input":{"choices":["A","B"]}}
    }))
    .unwrap();
    let ready = PollReady::default();
    let (_, first) = questions
        .offer("s1", 7, report.clone(), ready.clone())
        .unwrap();
    questions.show("s1", Some(7), &mut row);
    assert_eq!(row.kind, NeedKind::CheckSession);
    assert_eq!(row.reply, wire::Reply::Pane);
    ready.open();
    questions.show("s1", Some(7), &mut row);
    assert_eq!(row.kind, NeedKind::Question);

    // A screen can have the version of a form that the same wrapper renews.
    let next = PollReady::default();
    let (_, second) = questions.offer("s1", 7, report, next.clone()).unwrap();
    let send = || {
        questions.send(
            "s1",
            Some(7),
            &row.id,
            &row.seen,
            Given::One("pick-1".into()),
        )
    };
    assert_eq!(send().unwrap_err(), changed());
    next.open();
    assert!(send().is_ok());
    drop((first, second));
}

// [queue.first] [queue.answer-once] Keep the prompt in place while
// Codex opens the editor. The shortcut is unavailable until it replies.
#[test]
fn opening_a_queued_question_keeps_the_original_prompt() {
    let questions = Questions::default();
    let mut row: Need = serde_json::from_value(json!({
        "id":"one", "kind":"check_session", "from":"Build", "text":"Open session",
        "session":"s1", "client":"codex",
        "since":1, "reply":{"with":"pane"}, "seen":"1"
    }))
    .unwrap();
    let report = Report {
        session_id: "s1".into(),
        instance: "0123456789abcdef0123456789abcdef".into(),
        form: Some(Form {
            id: 1,
            original: "Which target?".into(),
            input: Input::Reveal,
        }),
        took: None,
        draft: None,
    };
    let ready = PollReady::default();
    ready.open();
    let (_, poll) = questions.offer("s1", 7, report, ready).unwrap();
    questions.show("s1", Some(7), &mut row);
    assert!(row.queued_question());
    let reveal = || {
        questions.send(
            "s1",
            Some(7),
            &row.id,
            &row.seen,
            Given::One("reveal".into()),
        )
    };
    let _pending = reveal().unwrap();
    assert!(matches!(
        poll.unwrap().try_recv().unwrap().value,
        Value::Reveal
    ));
    assert_eq!(reveal().unwrap_err(), changed());
    row.kind = NeedKind::CheckSession;
    row.text = "Open session".into();
    questions.show("s1", Some(7), &mut row);
    assert_eq!(row.text, "Which target?");
    assert_eq!(row.kind, NeedKind::Question);
    assert_eq!(row.reply, wire::Reply::One { answers: vec![] });
}

// [queue.changed] [queue.person-answers] A native checkbox form
// can have a private write-in in addition to the selected labels.
#[test]
fn a_native_write_in_returns_its_checks_only_to_the_reader() {
    let questions = Questions::default();
    let mut need: Need = serde_json::from_value(json!({
        "id":"n", "kind":"check_session", "from":"Build", "text":"Open session",
        "since":1, "reply":{"with":"pane"}, "seen":"1"
    }))
    .unwrap();
    let report = json!({
        "session_id":"s","instance":"0123456789abcdef0123456789abcdef",
        "form":{"id":9,"original":"Which sizes?","input":{"native":{"labels":["Small","Large"],"many":true,"write":"draft"}}}
    });
    let offer = || {
        let ready = PollReady::default();
        let rx = questions
            .offer(
                "s",
                1,
                serde_json::from_value(report.clone()).unwrap(),
                ready.clone(),
            )
            .unwrap()
            .1
            .unwrap();
        (rx, ready)
    };
    let (mut first, ready) = offer();
    ready.open();
    questions.show("s", Some(1), &mut need);
    let wire::Reply::Several { answers } = &need.reply else {
        panic!("missing checkboxes")
    };
    assert_eq!(
        answers.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
        ["0", "1", wire::EDIT_DRAFT]
    );
    let mut copy = questions.read("s", Some(1), "n", &need.seen).unwrap();
    let request = first.try_recv().unwrap();
    let (mut second, ready) = offer();
    let draft = serde_json::from_value(
        json!({"issued_ms":request.issued_ms, "text":"Extra small","picks":[1]}),
    )
    .unwrap();
    questions.opened("s", &ready, Some(draft));
    assert_eq!(
        copy.try_recv().unwrap(),
        HomeReply::PaneDraft {
            text: wire::AnswerDraft("Extra small".into()),
            picks: vec![1]
        }
    );
    questions.show("s", Some(1), &mut need);
    assert!(
        !serde_json::to_string(&need)
            .unwrap()
            .contains("Extra small")
    );
    let send = |answer| questions.send("s", Some(1), "n", &need.seen, answer);
    for invalid in [
        Given::One("pick-1".into()),
        Given::Several(vec!["2".into()]),
        Given::Several(vec!["0".into(), "0".into()]),
    ] {
        assert!(send(invalid).is_err());
    }
    let edit = serde_json::from_value(json!({"with_text":{"picks":[0],"text":"Medium"}})).unwrap();
    let _confirm = send(edit).unwrap();
    assert_eq!(
        serde_json::to_value(second.try_recv().unwrap().value).unwrap(),
        json!({"several":{"picks":[0],"text":"Medium"}})
    );
}
