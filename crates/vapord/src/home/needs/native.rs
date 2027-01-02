// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A session can open an ordinary question on its own connection. Closing
//! the request retires it. No other caller can look up a person's reply.

use super::*;
use crate::{events_v2::HostRule, tokens::Writer};
use axum::{
    Extension, Json,
    extract::State,
    http::{StatusCode, Uri},
};
use std::{collections::BTreeMap, time::Duration};
use tokio::sync::oneshot;
use vapor_notify::question::{
    DECLINE_TOOL, Field, OpenCode, PERMIT_TOOL, Selection, WAIT_SECS, WITH_TEXT,
};
use vapor_proto::{AccountId, HostId, SessionId};
use vapor_store::locks::Mutex;

#[derive(Default)]
pub(super) struct Calls(Mutex<BTreeMap<String, Pending>>);

struct Pending {
    pid: u32,
    wrapper: SessionId,
    login: Option<AccountId>,
    need: Need,
    field: Field,
    send: Option<oneshot::Sender<Vec<String>>>,
    confirm: bool,
    receipt: Option<oneshot::Sender<bool>>,
    later: bool,
}

impl Pending {
    fn live(&self, task: &TaskRecord, host: &HostId) -> bool {
        self.need.session.as_deref() == Some(&task.id)
            && task.host_id.as_ref() == Some(host)
            && task.pid == Some(self.pid)
            && task.session_id.as_ref() == Some(&self.wrapper)
            && task.account_id == self.login
            && actions::ended(task).is_none()
            && (self.send.as_ref().is_some_and(|s| !s.is_closed())
                || self.receipt.as_ref().is_some_and(|s| !s.is_closed()))
    }

    /// [queue.answer-once] Whether this stands below the client of `session`.
    fn below(&self, session: &str) -> bool {
        self.need.session.as_deref() == Some(session)
    }

    fn accepted(&self, given: Given) -> Option<Vec<String>> {
        let names = &self.field.labels;
        match given {
            Given::Text(s)
                if self.need.kind == NeedKind::Question
                    && !self.field.many
                    && !s.trim().is_empty()
                    && s.len() <= 4000
                    && !s.chars().any(|c| c.is_control() && c != '\n') =>
            {
                Some(vec![s])
            }
            Given::WithText { picks, text }
                if self.need.kind == NeedKind::Question
                    && matches!(&self.need.reply, wire::Reply::Several { answers }
                        if answers.last().is_some_and(|a| a.id == OTHER))
                    && vapor_notify::question::valid_picks(&picks, names.len()) =>
            {
                let mut values = picks
                    .into_iter()
                    .map(|i| names[i].clone())
                    .collect::<Vec<_>>();
                values.push(text);
                self.field.accepts(&values).then_some(values)
            }
            Given::One(id) if !self.field.many => names
                .get(id.parse::<usize>().ok()?)
                .map(|s| vec![s.clone()]),
            Given::Several(ids)
                if self.field.many && !ids.is_empty() && ids.len() <= names.len() =>
            {
                let mut selected = Vec::new();
                for id in ids {
                    let label = names.get(id.parse::<usize>().ok()?)?;
                    if selected.contains(label) {
                        return None;
                    }
                    selected.push(label.clone());
                }
                Some(selected)
            }
            _ => None,
        }
    }
}
impl Menus {
    /// [sessions.open] Archive holds the task table exclusively. Check the
    /// current owner under that lock without reading the table a second time.
    pub(crate) fn has_native_request(&self, task: &TaskRecord, host: &HostId) -> bool {
        self.native
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|call| call.live(task, host))
    }

    /// [queue.changed] The wrapper may still report idle while its client
    /// holds a question open. Include requests awaiting a receipt.
    pub(crate) fn native_sessions(&self, state: &DaemonState) -> Option<Vec<String>> {
        self.native.with_current(state, |calls| {
            calls
                .values()
                .filter_map(|call| call.need.session.clone())
                .collect()
        })
    }
}

impl Calls {
    /// Whether this can be answered below the client of `session`. One that is gone can, because
    /// the answer says so.
    pub(super) fn below(&self, id: &str, session: &str) -> bool {
        let calls = self.0.lock().unwrap_or_else(|e| e.into_inner());
        calls.get(id).is_none_or(|call| call.below(session))
    }

    pub(super) fn forget(&self, session: &str) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, p| p.need.session.as_deref() != Some(session));
    }

    // [queue.changed] Read the task table before locking the calls. Dropping a stale
    // sender releases the hook even when its connection outlives its wrapper.
    fn with_current<T>(
        &self,
        state: &DaemonState,
        visit: impl FnOnce(&mut BTreeMap<String, Pending>) -> T,
    ) -> Option<T> {
        state.with_tasks(|tasks| {
            let mut active = self.0.lock().unwrap_or_else(|e| e.into_inner());
            active.retain(|_, call| {
                let task = call.need.session.as_deref().and_then(|id| tasks.by_id(id));
                task.is_some_and(|task| call.live(task, state.host_id()))
            });
            visit(&mut active)
        })
    }

    /// Adds these to the queue, or to what stands below the client of one session.
    pub(super) fn append(&self, state: &DaemonState, below: Option<&str>, needs: &mut Vec<Need>) {
        self.with_current(state, |active| {
            let mut index = 0;
            for item in active.values() {
                if below.is_some_and(|session| !item.below(session)) {
                    continue;
                }
                if item.later {
                    needs.push(item.need.clone());
                } else {
                    needs.insert(index, item.need.clone());
                    index += 1;
                }
            }
        });
    }

    pub(super) async fn answer(
        &self,
        state: &DaemonState,
        id: &str,
        seen: &str,
        value: Given,
    ) -> Reply {
        let receipt = self.send(state, id, seen, value)?;
        touch(state);
        if let Some(rx) = receipt {
            let _guard = Waiting(state.clone(), id.to_owned(), true);
            if !matches!(
                tokio::time::timeout(Duration::from_secs(6), rx).await,
                Ok(Ok(true))
            ) {
                return Err(No::new(
                    Refusal::Failed,
                    "OpenCode didn't confirm this answer. Vapor won't repeat it.",
                ));
            }
        }
        Ok(HomeReply::Done)
    }

    fn send(
        &self,
        state: &DaemonState,
        id: &str,
        seen: &str,
        value: Given,
    ) -> Result<Option<oneshot::Receiver<bool>>, No> {
        self.with_current(state, |active| {
            let call = active
                .get_mut(id)
                .filter(|p| p.need.seen == seen && p.send.is_some())
                .ok_or_else(changed)?;
            let answer = call.accepted(value).ok_or_else(changed)?;
            call.send
                .take()
                .ok_or_else(changed)?
                .send(answer)
                .map_err(|_| changed())?;
            if call.confirm {
                let (tx, rx) = oneshot::channel();
                call.receipt = Some(tx);
                call.need.kind = NeedKind::CheckSession;
                call.need.reply = wire::Reply::One { answers: vec![] };
                call.need.text = "Waiting for OpenCode to confirm.".into();
                Ok(Some(rx))
            } else {
                active.remove(id);
                Ok(None)
            }
        })
        .ok_or_else(changed)?
    }
    pub(super) fn later(&self, state: &DaemonState, id: &str) -> Reply {
        self.with_current(state, |active| {
            active.get_mut(id)?.later = true;
            Some(())
        })
        .flatten()
        .ok_or_else(changed)?;
        touch(state);
        Ok(HomeReply::Done)
    }
}

struct Waiting(DaemonState, String, bool);
impl Drop for Waiting {
    fn drop(&mut self) {
        let calls = &self.0.notifications().menus.native;
        calls
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|key, p| *key != self.1 || (!self.2 && p.receipt.is_some()));
        touch(&self.0);
    }
}

pub(crate) async fn ask(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    Extension(rule): Extension<HostRule>,
    uri: Uri,
    Json(field): Json<Field>,
) -> Result<Json<Vec<String>>, StatusCode> {
    if !matches!(rule, HostRule::Loopback(_) | HostRule::Socket) {
        return Err(StatusCode::FORBIDDEN);
    }
    let Writer::Session { session } = writer else {
        return Err(StatusCode::FORBIDDEN);
    };
    present(
        state,
        session,
        Some(field),
        None,
        false,
        uri.query() == Some(WITH_TEXT),
    )
    .await
    .map(|Json(s)| Json(s.values))
}

/// Only the wrapper of the pinned OpenCode process can present the one-time
/// permission. The person must choose it explicitly, independently of a form.
pub(crate) async fn opencode(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    Extension(rule): Extension<HostRule>,
    peer: Option<Extension<axum::extract::ConnectInfo<crate::http::Peer>>>,
    uri: Uri,
    Json(request): Json<OpenCode>,
) -> Result<Json<Selection>, StatusCode> {
    if !matches!(rule, HostRule::Loopback(_) | HostRule::Socket) {
        return Err(StatusCode::FORBIDDEN);
    }
    let Writer::Wrapper { session } = writer else {
        return Err(StatusCode::FORBIDDEN);
    };
    let reader = state.clone();
    let (session, pid) = crate::blocking::run(move || {
        menus::wrapper(&reader, &session, peer.map(|p| p.0.0)).map(|(_, pid)| (session, pid))
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    .ok_or(StatusCode::FORBIDDEN)?;
    match request {
        OpenCode::PermitQuestion => present(state, session, None, Some(pid), true, false).await,
        OpenCode::Field { field, staged } => {
            present(
                state,
                session,
                Some(field),
                Some(pid),
                !staged,
                uri.query() == Some(WITH_TEXT),
            )
            .await
        }
        OpenCode::Receipt { id, accepted } => {
            let owner = state
                .task_id_for_session(&session)
                .ok_or(StatusCode::GONE)?;
            let send = state
                .notifications()
                .menus
                .native
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(&id)
                .filter(|p| p.pid == pid && p.need.session.as_ref() == Some(&owner))
                .and_then(|p| p.receipt.take())
                .ok_or(StatusCode::GONE)?;
            send.send(accepted).map_err(|_| StatusCode::GONE)?;
            Ok(Json(Selection { id, values: vec![] }))
        }
    }
}

async fn present(
    state: DaemonState,
    session: String,
    field: Option<Field>,
    wrapper: Option<u32>,
    confirm: bool,
    with_text: bool,
) -> Result<Json<Selection>, StatusCode> {
    let permission = field.is_none();
    let field = field.unwrap_or_else(|| Field {
        prompt: "Let OpenCode show its question this time?".into(),
        labels: vec![PERMIT_TOOL.into(), DECLINE_TOOL.into()],
        many: false,
    });
    if !field.valid()
        || vapor_core::secrets::redact_secrets(&field.prompt) != field.prompt
        || field
            .labels
            .iter()
            .any(|s| vapor_core::secrets::redact_secrets(s) != *s)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let task = state
        .task_id_for_session(&session)
        .and_then(|id| state.get_task(&id))
        .filter(|t| t.host_id.as_ref() == Some(state.host_id()) && actions::ended(t).is_none())
        .ok_or(StatusCode::FORBIDDEN)?;
    let pid = task.pid.ok_or(StatusCode::FORBIDDEN)?;
    if wrapper.is_some_and(|owner| {
        pid != owner || sessions::client(&task) != vapor_proto::home::Client::OpenCode
    }) {
        return Err(StatusCode::FORBIDDEN);
    }
    let nonce = menus::registration().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let id = format!("native-{nonce:032x}");
    let reply = if field.labels.is_empty() {
        wire::Reply::Text
    } else {
        let mut answers: Vec<_> = field
            .labels
            .iter()
            .enumerate()
            .map(|(i, s)| say(&i.to_string(), s))
            .collect();
        if !permission && (!field.many || with_text) {
            answers.push(say(OTHER, "Write an answer…"));
        }
        if field.many {
            wire::Reply::Several { answers }
        } else {
            wire::Reply::One { answers }
        }
    };
    let since = DaemonState::now_secs();
    let need = Need {
        decision: None,
        id: id.clone(),
        // An OpenCode field awaiting a later review has no receipt of its own.
        seen: if wrapper.is_some() && !permission {
            vapor_proto::below::opencode_version(nonce, !confirm)
        } else {
            vapor_proto::below::native_version(nonce, false)
        },
        kind: if permission {
            NeedKind::Permission
        } else {
            NeedKind::Question
        },
        from: sessions::title(&state, &task),
        client: Some(sessions::client(&task)),
        session: Some(task.id.clone()),
        mission: mission_of(&task).map(|(id, _)| id.into()),
        text: field.prompt.clone(),
        detail: None,
        held: None,
        care: false,
        unchecked: permission,
        failed: false,
        reply,
        since,
        until: Some(since + WAIT_SECS),
    };
    let (send, rx) = oneshot::channel();
    let pending = Pending {
        pid,
        wrapper: SessionId(session),
        login: task.account_id,
        need,
        field,
        send: Some(send),
        confirm,
        receipt: None,
        later: false,
    };
    {
        // [missions.stop] [sessions.open] The report lock orders a new
        // question with a mission result. Hold the task read lock through
        // insertion so a pane close either sees this call or bars it.
        let _report = state.report_lock();
        let tasks = state
            .admit_delivery(&task.id, None)
            .ok_or(StatusCode::CONFLICT)?;
        if !tasks
            .by_id(&task.id)
            .is_some_and(|current| pending.live(current, state.host_id()))
        {
            return Err(StatusCode::CONFLICT);
        }
        let mut active = state
            .notifications()
            .menus
            .native
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if active.len() >= 64
            || active
                .values()
                .filter(|p| p.need.session == pending.need.session)
                .count()
                >= 8
        {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        active.insert(id.clone(), pending);
    }
    let _wait = Waiting(state.clone(), id.clone(), false);
    touch(&state);
    state.approval_controls().wake_question(&task.id);
    let mut close = state.event_log().closing();
    tokio::select! {
        result=tokio::time::timeout(Duration::from_secs(WAIT_SECS),rx)=>result.ok().and_then(Result::ok).map(|values|Json(Selection{id,values})).ok_or(StatusCode::GONE),
        _=close.wait_for(|v|*v)=>Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}
