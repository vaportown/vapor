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
use vapor_notify::question::{self as q, Form, Input, Report, Value};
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
    sent: Option<oneshot::Sender<bool>>,
}
impl Live {
    fn seen(&self) -> String {
        if let Input::Menu { answers, .. } = &self.form.input {
            return vapor_proto::below::menu_version(self.revision, self.form.id, *answers);
        }
        let answers = matches!(self.form.input, Input::Answers(_) | Input::WithOther(_));
        vapor_proto::below::terminal_version(self.revision, self.form.id, answers)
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
            || live.sent.as_ref().is_some_and(|sent| !sent.is_closed()))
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
        if live.sent.is_some() {
            need.text = "Waiting for confirmation from the client.".into();
            need.reply = wire::Reply::One { answers: vec![] };
            return;
        }
        need.text = live.form.original.clone();
        let controls = live.form.controls();
        need.reply = match controls {
            Input::Answers(labels)
            | Input::Menu { labels, .. }
            | Input::Choices(labels)
            | Input::WithOther(labels) => wire::Reply::One {
                answers: labels
                    .iter()
                    .enumerate()
                    .map(|(i, label)| say(&format!("pick-{}", i + 1), label))
                    .chain(
                        matches!(controls, Input::WithOther(_))
                            .then(|| say(OTHER, "Write an answer…")),
                    )
                    .collect(),
            },
            Input::Reveal => wire::Reply::One {
                answers: vec![say("reveal", "Show question")],
            },
            Input::Text => wire::Reply::Text,
            Input::InPane => wire::Reply::Pane,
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
        if *controls != Input::Preview {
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
                && let Some(done) = l.sent.take()
            {
                let _ = done.send(receipt.pressed);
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
            },
        );
        Ok((true, Some(rx)))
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
        let live = table
            .get_mut(session)
            .filter(|l| {
                Some(l.pid) == pid
                    && matches!(&l.binding, Binding::Shown(id) if id == request)
                    && l.seen() == seen
                    && l.ready.is_open()
                    && l.sent.is_none()
                    && l.last.elapsed() < HOLD
            })
            .ok_or_else(changed)?;
        let value = match answer {
            Given::One(s) if s == "reveal" => Value::Reveal,
            Given::One(s) => Value::Choice(
                s.strip_prefix("pick-")
                    .and_then(|n| n.parse().ok())
                    .ok_or_else(changed)?,
            ),
            Given::Text(s) => Value::Text(s),
            _ => return Err(changed()),
        };
        if !live.form.accepts(&value) {
            return Err(changed());
        }
        let issued_ms = vapor_os::terminal::continuous_millis().ok_or_else(changed)?;
        let (sent, rx) = oneshot::channel();
        live.waiting
            .take()
            .ok_or_else(changed)?
            .send(q::Answer {
                id: live.form.id,
                value,
                issued_ms,
            })
            .map_err(|_| changed())?;
        live.sent = Some(sent);
        Ok(rx)
    }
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
            "The client didn't confirm this step. Vapor won't repeat it.",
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
    let r: Report = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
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
    ready.open();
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
        "form":{"id":1, "original":"Which file?", "input":{"answers":["A","B"]}}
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
    assert!(!vapor_proto::below::is_terminal_control(&row, "pick-1"));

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

// [queue.changed] An editor and an answer may have identical words
// on successive pages. Bind each button's role to the form revision.
#[test]
fn a_partial_menu_keeps_button_roles_with_the_version() {
    use vapor_proto::below::{is_terminal_control, terminal_menu};
    let questions = Questions::default();
    let mut row: Need = serde_json::from_value(json!({
        "id":"one", "kind":"check_session", "from":"Build", "text":"Open session",
        "since":1, "reply":{"with":"pane"}, "seen":"1"
    }))
    .unwrap();
    let report = |id, answers| Report {
        session_id: "s1".into(),
        instance: "0123456789abcdef0123456789abcdef".into(),
        form: Some(Form {
            id,
            original: "Which target?".into(),
            input: Input::Menu {
                labels: vec!["Desktop".into(), "None of the above".into()],
                answers,
            },
        }),
        took: None,
    };
    let ready = PollReady::default();
    ready.open();
    let (_, _first) = questions
        .offer("s1", 7, report(1, 1), ready.clone())
        .unwrap();
    questions.show("s1", Some(7), &mut row);
    let old = row.seen.clone();
    assert!(terminal_menu(&row));
    assert!(!is_terminal_control(&row, "pick-1"));
    assert!(is_terminal_control(&row, "pick-2"));
    assert!(matches!(
        questions.offer("s1", 7, report(1, 2), ready.clone()),
        Err(StatusCode::CONFLICT)
    ));
    let (_, _next) = questions.offer("s1", 7, report(2, 2), ready).unwrap();
    questions.show("s1", Some(7), &mut row);
    assert_ne!(row.seen, old);
    assert!(terminal_menu(&row));
    assert!(!is_terminal_control(&row, "pick-2"));
    let pick = |seen| questions.send("s1", Some(7), &row.id, seen, Given::One("pick-2".into()));
    assert_eq!(pick(&old).unwrap_err(), changed());
    assert!(pick(&row.seen).is_ok());
}

// [queue.first] [queue.changed] The prompt is known even when only the
// client can accept an answer. Do not guess at it or leave old buttons.
#[test]
fn a_read_only_question_shows_the_current_prompt_without_accepting_input() {
    let questions = Questions::default();
    let mut row: Need = serde_json::from_value(json!({
        "id":"one", "kind":"check_session", "from":"Build", "text":"First page",
        "since":1, "reply":{"with":"pane"}, "seen":"1"
    }))
    .unwrap();
    // Older wrappers could send only the first physical row of each
    // choice. A space at a wrap can also disappear in the narrower view.
    for (id, prompt, input) in [
        (1, "Which build?", json!("in_pane")),
        (2, "Which platform?", json!("in_pane")),
        (
            3,
            "Which copy?",
            json!({"choices":["Keep the", "Keep the"]}),
        ),
        (
            4,
            "Which file?",
            json!({"with_other":["Keep it", "Keep  it"]}),
        ),
        (5, "Which menu?", json!({"answers":["Next", "Next"]})),
    ] {
        let report: Report = serde_json::from_value(json!({
            "session_id":"s1", "instance":"0123456789abcdef0123456789abcdef",
            "form":{"id":id, "original":prompt, "input":input}
        }))
        .unwrap();
        let ready = PollReady::default();
        let (_, _poll) = questions.offer("s1", 7, report, ready.clone()).unwrap();
        let last = row.seen.clone();
        ready.open();
        questions.show("s1", Some(7), &mut row);
        assert_eq!(row.kind, NeedKind::Question);
        assert_eq!(row.reply, wire::Reply::Pane);
        assert_eq!(row.text, prompt);
        assert_ne!(row.seen, last);
        assert!(row.detail.is_none());
        for input in [
            Given::One("pick-1".into()),
            Given::Text("draft".into()),
            Given::One("reveal".into()),
        ] {
            assert_eq!(
                questions
                    .send("s1", Some(7), &row.id, &row.seen, input)
                    .unwrap_err(),
                changed()
            );
        }
    }
}
