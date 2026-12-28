// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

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

struct Live {
    pid: u32,
    instance: String,
    revision: u128,
    form: Form,
    hint: Option<String>,
    last: Instant,
    waiting: Option<oneshot::Sender<q::Answer>>,
    sent: Option<oneshot::Sender<bool>>,
}
impl Live {
    fn seen(&self) -> String {
        format!("question-{:032x}-{}", self.revision, self.form.id)
    }
}

impl Questions {
    pub(super) fn forget(&self, session: &str) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session);
    }
    pub(super) fn show(&self, session: &str, pid: Option<u32>, need: &mut Need) {
        let guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(live) = guard
            .get(session)
            .filter(|l| Some(l.pid) == pid && l.last.elapsed() < HOLD + Duration::from_secs(2))
        else {
            return;
        };
        need.seen = live.seen();
        if live.sent.is_some() {
            need.text = "Waiting for the client to confirm your answer.".into();
            need.reply = wire::Reply::One { answers: vec![] };
            return;
        }
        need.text = live.form.original.clone();
        need.reply = match &live.form.input {
            Input::Choices(labels) | Input::WithOther(labels) => wire::Reply::One {
                answers: labels
                    .iter()
                    .enumerate()
                    .map(|(i, label)| say(&format!("pick-{}", i + 1), label))
                    .chain(
                        matches!(live.form.input, Input::WithOther(_))
                            .then(|| say(OTHER, "Write an answer…")),
                    )
                    .collect(),
            },
            Input::Reveal => wire::Reply::One {
                answers: vec![say("reveal", "Show question")],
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
    }

    fn offer(
        &self,
        session: &str,
        pid: u32,
        r: Report,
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
                        && (l.form != *form || l.sent.is_some() || r.took.is_some()))
                {
                    return Err(StatusCode::CONFLICT);
                }
                if l.form == *form {
                    l.waiting = Some(tx);
                    l.last = Instant::now();
                    return Ok((false, Some(rx)));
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
                form,
                hint: None,
                revision,
                last: Instant::now(),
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
        seen: &str,
        answer: Given,
    ) -> Result<oneshot::Receiver<bool>, No> {
        let mut table = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let live = table
            .get_mut(session)
            .filter(|l| {
                Some(l.pid) == pid
                    && l.seen() == seen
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
pub(super) async fn submit(state: &DaemonState, session: &str, seen: &str, value: Given) -> Reply {
    let task = state.get_task(session).ok_or_else(changed)?;
    let rx = state
        .notifications()
        .menus
        .questions
        .send(session, task.pid, seen, value)?;
    touch(state);
    match timeout(Duration::from_millis(q::LIFETIME_MS + 1000), rx).await {
        Ok(Ok(true)) => Ok(HomeReply::Done),
        Ok(Ok(false)) => Err(changed()),
        _ => Err(No::new(
            Refusal::Failed,
            "The client didn't confirm your answer. Vapor won't repeat it.",
        )),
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
    let (changed, wait, id) = crate::blocking::run(move || {
        let (id, pid) = menus::wrapper(&reader, &r.session_id, peer.map(|p| p.0.0))
            .ok_or(StatusCode::FORBIDDEN)?;
        let (changed, wait) = reader.notifications().menus.questions.offer(&id, pid, r)?;
        Ok::<_, StatusCode>((changed, wait, id))
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)??;
    if changed {
        touch(&state);
        let preview = state
            .notifications()
            .menus
            .questions
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .filter(|l| l.form.input == Input::Preview)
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
    let answer = if let Some(rx) = wait {
        timeout(HOLD, rx).await.ok().and_then(Result::ok)
    } else {
        None
    };
    Ok(Json(q::Reply { answer }))
}
