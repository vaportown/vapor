// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The session inbox: one-line messages the daemon holds until a session's wrapper
//! types them at an empty prompt.
//!
//! The daemon has no way to type into a session. A sender calls
//! [`DaemonState::queue_session_message`] with a key of its own; the wrapper asks
//! `GET /v1/sessions/{id}/inbox` while its session is idle, types what it gets
//! through its own guards, and reports the result to
//! `POST /v1/sessions/{id}/inbox/{message}`. Both routes are local only: the cloud
//! relay does not serve them.
//!
//! A wrapper from before the inbox never asks, and a message queued for it would
//! wait unread. The daemon therefore remembers which wrapper sessions asked, or
//! said they would ([`DaemonState::note_inbox_reader`]), and
//! [`DaemonState::reads_inbox`] tells a sender whether a session is one of them.
//!
//! Delivery is at least once. A claim the wrapper never settles returns to the
//! queue after two minutes, and a key is stored once, so a sender that repeats
//! itself after a restart sends one message.
//!
//! A message waits until the session is idle, which can be hours, so a landing's
//! lines are checked when they are claimed, not when they are queued
//! ([`crate::landing::plan_inbox`]): a line that is no longer true, or that a
//! newer line of its landing supersedes, is settled untyped, and several merges
//! are typed as one line.

use std::collections::HashMap;
use std::io;
use std::sync::Arc;

mod peers;

use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use serde::Deserialize;
use vapor_core::messaging::{
    DeliveryDecision, SENDERS, can_deliver, format_courteous_message, max_inbox_text_chars,
    mode_in_session,
};
use vapor_proto::{
    InboxMessage, InboxSettle, MessageDeliveryMode, MessageResolution, ReplySessionMessageRequest,
    SendSessionMessageRequest, SendSessionMessageResponse, SessionDeliveryState, TaskState,
    valid_correlation_id,
};
use vapor_store::landings::{InboxPut, LandingNotice};
use vapor_store::notifications::NotificationRow;
use vapor_store::peers::Condition;
use vapor_store::shepherd::InboxMessageMeta;

use crate::DaemonState;
use crate::events_v2::Guard;
use crate::tokens::Writer;

/// Keep the numeric suffix across protocol versions. A sequence starting
/// over at one could reuse a reply's receipt after a daemon restart.
fn message_number() -> Result<u64, (StatusCode, String)> {
    let id = crate::local_auth::generate().map_err(store_error)?;
    u64::from_str_radix(&id[..16], 16).map_err(store_error)
}

/// The longest key, in bytes.
const MAX_KEY: usize = 200;
/// The longest outcome a wrapper reports, in bytes.
const MAX_OUTCOME: usize = 64;

pub use vapor_store::landings::Queued;

fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_KEY && !key.chars().any(char::is_control)
}

/// Who sent a line, the first segment of its key. The list of senders keeps the
/// rule for what a session does with a line after a limit complete, so a test
/// that queues a line for a sender missing there fails.
fn sender(key: &str) -> &str {
    let sender = key.split('/').next().unwrap_or(key);
    debug_assert!(SENDERS.contains(&sender), "`{sender}` is not in `SENDERS`");
    sender
}

pub(crate) fn unclaimed_line(id: &str) -> String {
    format!(
        "The recipient has not claimed your message after 30 minutes. Check `vapor msg status {id}`. \
         Verify who is handling the work before waiting again. Do not resend."
    )
}

/// Refuse the whole line if it cannot be typed with its prefix.
pub(crate) fn validate_exact_inline_line(
    raw: &str,
    mode: MessageDeliveryMode,
) -> Result<String, io::Error> {
    let checked = vapor_core::typed_input::typed_line(raw, false)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.reason()))?;
    let limit = max_inbox_text_chars(mode);
    let sanitized =
        vapor_proto::selection_effects::inbox_line_exact(&checked, limit).map_err(|actual| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "message is {actual} characters after formatting, exceeding the {limit}-character inline limit for {}; shorten or split it",
                    mode.as_str()
                ),
            )
        })?;
    if sanitized.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a session message needs a key and a line of text",
        ));
    }
    vapor_core::typed_input::check(&sanitized)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.reason()))?;
    Ok(sanitized)
}

/// A cancelled long poll can leave a database read running. Retire its inbox
/// delivery only when HTTP takes the answer or request for evidence, the last point we can observe
/// with a 0.7.85 caller. Keep the receipt write off the connection thread.
pub fn ask_answer_response(
    value: serde_json::Value,
    received: impl FnOnce() + Send + 'static,
) -> Response {
    use http_body_util::BodyExt;

    let answered = value["state"] == "resolved" && value["resolution"]["reason"] == "answered";
    let follow_up = value["info_requested"] == true && value["resolution"].is_null();
    let response = Json(value).into_response();
    if !(answered || follow_up) || !response.status().is_success() {
        return response;
    }
    let mut receipt = Some(received);
    response.map(|body| {
        axum::body::Body::new(body.map_frame(move |frame| {
            if frame.is_data()
                && let Some(write) = receipt.take()
            {
                drop(crate::blocking::run(write));
            }
            frame
        }))
    })
}

fn ask_id(id: &str) -> bool {
    id.starts_with("ntf_") && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Never type a shortened or edited answer. The full record stays available
/// even when the answer cannot fit on a single terminal line.
fn ask_answer_line(row: &NotificationRow) -> Option<String> {
    let resolution = row.life.resolution.as_ref()?;
    if row.content.need != vapor_notify::Need::Question
        || resolution.reason != vapor_notify::Reason::Answered
        || !ask_id(&row.id)
    {
        return None;
    }
    let answer = match resolution.action.as_deref()? {
        "reply" => serde_json::json!(resolution.text.as_deref()?),
        "choose" | "choose_many" => resolution.value.clone()?,
        _ => return None,
    };
    // [queue.answer-once] Two revisions can have identical words but
    // different pictures. Only the record ID identifies this answer.
    if row.decision().is_some() {
        return Some(format!(
            "The person answered your decision. Read the answer and revision with `vapor notification show {}`. The answer grants no permission.",
            row.id
        ));
    }
    let question = match &row.content.body {
        Some(body) => serde_json::json!(format!("{}\n{body}", row.content.title)),
        None => serde_json::json!(row.content.title),
    };
    let line = format!("You asked {question}. The person answered {answer}.");
    if validate_exact_inline_line(&line, MessageDeliveryMode::MainTurn)
        .is_ok_and(|checked| checked == line)
    {
        return Some(line);
    }
    Some(format!(
        "The person answered your question. Read the full question and answer with `vapor notification show {}`.",
        row.id
    ))
}

impl DaemonState {
    /// [queue.person-answers] A reminder can cross a revision while a wrapper
    /// holds its claim. Read the exact decision before acting. Keep both
    /// people's words out of the session prompt.
    pub(crate) fn queue_decision_request(&self, session: &str, id: &str) -> io::Result<Queued> {
        if !ask_id(id) {
            return Ok(Queued::NoSession);
        }
        let line = format!(
            "The person requested evidence for a decision. Read `vapor notification show {id}`. \
             If info_requested is true, revise the evidence with `vapor ask --decision` and the original --key. \
             The request grants no permission."
        );
        self.queue_session_message(session, &format!("ask/info/{id}"), &line)
    }

    /// Deliver an interrupted question's answer only to the original session
    /// record. Retrying after a restart uses the same inbox key.
    pub fn queue_ask_answer(&self, row: &NotificationRow) -> io::Result<Queued> {
        let Some(session) = &row.content.refs.session else {
            return Ok(Queued::NoSession);
        };
        if !row.key.starts_with(&format!("session/{session}/ask/")) {
            return Ok(Queued::NoSession);
        }
        let Some(line) = ask_answer_line(row).filter(|_| !row.content.title.is_empty()) else {
            // An earlier build could leave a dismissal pending. A closed
            // session can also outlive the retention period for the text.
            self.vapor_store()?
                .finish_ask_answer(&row.id)
                .map_err(io::Error::other)?;
            return Ok(Queued::NoSession);
        };
        self.queue_session_message(session, &format!("ask/{}", row.id), &line)
    }

    /// Queues `text` for the wrapper of session record `record_id` to type at its
    /// next empty prompt.
    ///
    /// `key` names the event the message reports, such as
    /// `landing/<id>/failed/<sha>`: a second call with the same key stores
    /// nothing. Its first segment is recorded as the message's source. The text is
    /// stored as one line with no control characters.
    pub fn queue_session_message(
        &self,
        record_id: &str,
        key: &str,
        text: &str,
    ) -> io::Result<Queued> {
        self.queue_notice(record_id, key, text, None)
    }

    pub(crate) fn queue_notice(
        &self,
        record_id: &str,
        key: &str,
        text: &str,
        landing: Option<LandingNotice<'_>>,
    ) -> io::Result<Queued> {
        let text = validate_exact_inline_line(text, MessageDeliveryMode::MainTurn)?;
        if !valid_key(key) || text.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a session message needs a key and a line of text",
            ));
        }
        let Some(task) = self.get_task(record_id) else {
            return Ok(Queued::NoSession);
        };
        let wrapper = match task.session_id {
            Some(wrapper) if !matches!(task.state, TaskState::Exited | TaskState::Failed) => {
                wrapper.0
            }
            _ => return Ok(Queued::NoSession),
        };
        let put = InboxPut {
            id: key,
            session: record_id,
            wrapper_session: &wrapper,
            text: &text,
            source: sender(key),
        };
        let db = self.vapor_store()?;
        let Some(_delivery) = self.admit_delivery(record_id, Some(&wrapper)) else {
            return Ok(Queued::NoSession);
        };
        if put.source == "ask" {
            db.enqueue_ask_answer(&put, Self::now_secs())
        } else {
            db.inbox_put_checked(&put, None, landing, Self::now_secs())
        }
        .map_err(io::Error::other)
    }

    /// Remembers that wrapper session `wrapper_session` types its messages: it
    /// asked for one, or its registration said so. Kept in the store, so a daemon
    /// started again knows it while the session is busy and not asking. Only a
    /// session the daemon has a running record of is remembered.
    pub(crate) fn note_inbox_reader(&self, wrapper_session: &str) {
        let readers = &self.landing_notes().readers;
        if readers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(wrapper_session)
        {
            return;
        }
        if self.live_wrapper_task(wrapper_session).is_none() {
            return;
        }
        let stored = self
            .vapor_store()
            .map_err(|e| e.to_string())
            .and_then(|db| db.inbox_reader_put(wrapper_session, Self::now_secs()));
        match stored {
            Ok(()) => {
                readers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(wrapper_session.to_owned());
            }
            Err(err) => eprintln!("vapord: could not record a session that reads its inbox: {err}"),
        }
    }

    /// Whether wrapper session `wrapper_session` is known to type its messages.
    /// `false` for one that never asked: a message for it may reach nobody.
    pub(crate) fn reads_inbox(&self, wrapper_session: &str) -> bool {
        let readers = &self.landing_notes().readers;
        if readers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(wrapper_session)
        {
            return true;
        }
        let stored = self
            .vapor_store()
            .is_ok_and(|db| db.inbox_reader(wrapper_session).unwrap_or(false));
        if stored {
            readers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(wrapper_session.to_owned());
        }
        stored
    }

    fn live_wrapper_task(&self, wrapper: &str) -> Option<vapor_proto::TaskRecord> {
        self.newest_wrapper_task(wrapper, |task| {
            !matches!(task.state, TaskState::Exited | TaskState::Failed)
        })
    }

    /// Resolves a live (non-exited, non-failed) session by either its record id or wrapper session id.
    pub(crate) fn resolve_live_session(&self, id_or_wrapper: &str) -> Option<(String, String)> {
        if let Some(task) = self.get_task(id_or_wrapper)
            && !matches!(task.state, TaskState::Exited | TaskState::Failed)
            && let Some(wrapper) = task.session_id
        {
            return Some((task.id, wrapper.0));
        }
        let task = self.live_wrapper_task(id_or_wrapper)?;
        Some((task.id, task.session_id?.0))
    }

    /// Queues a message with messaging v2 delivery etiquette and correlation metadata.
    pub fn queue_session_message_with_meta(
        &self,
        session_id_or_wrapper: &str,
        key: &str,
        text: &str,
        meta: InboxMessageMeta,
    ) -> io::Result<Queued> {
        self.queue_peer(session_id_or_wrapper, key, text, meta, None)
            .map(|(state, _)| state)
    }

    fn queue_peer(
        &self,
        session_id_or_wrapper: &str,
        key: &str,
        text: &str,
        meta: InboxMessageMeta,
        condition: Option<&Condition>,
    ) -> io::Result<(Queued, Option<MessageResolution>)> {
        let text = validate_exact_inline_line(text, meta.delivery_mode)?;
        if !valid_key(key) || text.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a session message needs a key and a line of text",
            ));
        }
        let Some((record_id, wrapper)) = self.resolve_live_session(session_id_or_wrapper) else {
            return Ok((Queued::NoSession, None));
        };
        let now = Self::now_secs();
        let put = InboxPut {
            id: key,
            session: &record_id,
            wrapper_session: &wrapper,
            text: &text,
            source: sender(key),
        };
        let db = self.vapor_store()?;
        let Some(delivery) = self.admit_delivery(&record_id, Some(&wrapper)) else {
            return Ok((Queued::NoSession, None));
        };
        let result = db
            .inbox_put_peer(&put, &meta, condition, now)
            .map_err(|error| {
                use vapor_store::peers::{ADDRESS_USED, QUESTION_GONE, WORK_CHANGED};
                match error.as_str() {
                    ADDRESS_USED | WORK_CHANGED => {
                        io::Error::new(io::ErrorKind::AlreadyExists, error)
                    }
                    QUESTION_GONE => io::Error::new(io::ErrorKind::NotFound, error),
                    _ => io::Error::other(error),
                }
            })?;
        drop(delivery);
        if result.0 == Queued::Queued && InboxMessage::is_live(key, meta.delivery_mode) {
            self.approval_controls().wake_inbox(&record_id, &wrapper);
        }
        Ok(result)
    }

    /// Older clients send the wrapper id or its task id. Neither can
    /// override the session named by the key.
    fn message_sender(
        &self,
        writer: Writer,
        claimed: Option<&str>,
    ) -> Result<Option<(String, String)>, (StatusCode, String)> {
        let denied = || {
            (
                StatusCode::FORBIDDEN,
                "You can send messages only in your own name.".to_owned(),
            )
        };
        match writer {
            Writer::Session { session } => {
                let task = self.live_wrapper_task(&session).ok_or_else(denied)?;
                if claimed.is_some_and(|id| id != session && id != task.id) {
                    return Err(denied());
                }
                Ok(Some((task.id, session)))
            }
            Writer::Person if claimed.is_none() => Ok(None),
            _ => Err(denied()),
        }
    }

    /// Queues a courteous message for `session_id_or_wrapper` (`POST /v1/sessions/{id}/messages`).
    fn send_courteous_message(
        &self,
        writer: Writer,
        session_id_or_wrapper: &str,
        req: SendSessionMessageRequest,
        condition: Option<Condition>,
    ) -> Result<SendSessionMessageResponse, (StatusCode, String)> {
        let sender = self
            .message_sender(writer, req.from_session.as_deref())?
            .map(|(_, wrapper)| wrapper);
        let expects_reply = sender.is_some() && req.expects_reply;
        let now = Self::now_secs();
        let number = message_number()?;
        let corr = match req.correlation_id.as_deref().map(str::trim) {
            Some(raw) if !raw.is_empty() => {
                if !valid_correlation_id(raw) {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "correlation_id must be 1 to 64 ASCII [A-Za-z0-9._-] characters".to_owned(),
                    ));
                }
                raw.to_owned()
            }
            _ => format!("m-{number:x}"),
        };
        let key = format!("msg/{corr}/{number}");
        let formatted = format_courteous_message(
            &req.text,
            Some(sender.as_deref().unwrap_or("the person")),
            Some(&corr),
            expects_reply,
        );
        let meta = InboxMessageMeta {
            message_id: key.clone(),
            from_session: sender,
            correlation_id: Some(corr.clone()),
            delivery_mode: req.delivery_mode,
            expects_reply,
            reply_to_id: None,
            created: now,
        };
        let (queued, resolution) = self
            .queue_peer(
                session_id_or_wrapper,
                &key,
                &formatted,
                meta,
                condition.as_ref(),
            )
            .map_err(io_error_status)?;
        if matches!(queued, Queued::NoSession) {
            return Err((
                StatusCode::NOT_FOUND,
                "target session is not running or has no wrapper".to_owned(),
            ));
        }
        Ok(SendSessionMessageResponse {
            id: key,
            correlation_id: corr,
            queued: matches!(queued, Queued::Queued),
            delivery_mode: req.delivery_mode,
            resolution,
        })
    }

    /// Routes a reply back to the original asker identified by `correlation_id`.
    fn reply_courteous_message(
        &self,
        writer: Writer,
        correlation_id: &str,
        req: ReplySessionMessageRequest,
    ) -> Result<SendSessionMessageResponse, (StatusCode, String)> {
        if !valid_correlation_id(correlation_id) {
            return Err((
                StatusCode::BAD_REQUEST,
                "correlation_id must be 1 to 64 ASCII [A-Za-z0-9._-] characters".to_owned(),
            ));
        }
        let db = self.vapor_store().map_err(store_error)?;
        let Some(orig) = db
            .inbox_meta_by_correlation(correlation_id)
            .map_err(store_error)?
        else {
            return Err((
                StatusCode::NOT_FOUND,
                format!("no message found for correlation id {correlation_id}"),
            ));
        };
        let denied = || {
            (
                StatusCode::FORBIDDEN,
                "Only the session that received this message can reply.".to_owned(),
            )
        };
        let (record, sender) = self
            .message_sender(writer, req.from_session.as_deref())?
            .ok_or_else(denied)?;
        if !db
            .inbox_recipient(&orig.message_id, &record, &sender)
            .map_err(store_error)?
        {
            return Err(denied());
        }
        let Some(target) = orig.from_session else {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("message {correlation_id} has no sender session to reply to"),
            ));
        };
        let now = Self::now_secs();
        let key = format!("reply/{correlation_id}/{}", message_number()?);
        let formatted = format_courteous_message(
            &format!("[reply {correlation_id}] {}", req.text.trim()),
            Some(&sender),
            Some(correlation_id),
            false,
        );
        let meta = InboxMessageMeta {
            message_id: key.clone(),
            from_session: Some(sender),
            correlation_id: Some(correlation_id.to_owned()),
            delivery_mode: req.delivery_mode,
            expects_reply: false,
            reply_to_id: Some(orig.message_id),
            created: now,
        };
        let (queued, resolution) = self
            .queue_peer(
                &target,
                &key,
                &formatted,
                meta,
                Some(&Condition::Reply { recipient: record }),
            )
            .map_err(io_error_status)?;
        if matches!(queued, Queued::NoSession) {
            return Err((
                StatusCode::GONE,
                format!("asking session {target} is no longer live"),
            ));
        }
        Ok(SendSessionMessageResponse {
            id: key,
            correlation_id: correlation_id.to_owned(),
            queued: matches!(queued, Queued::Queued),
            delivery_mode: req.delivery_mode,
            resolution,
        })
    }

    /// A replacement can hold a second lease before the handoff, and the original
    /// client can outlive its lease. Use the login the wrapper actually registered.
    fn inbox_reserved(&self, wrapper: &str) -> bool {
        if !crate::missions::any_active(self) {
            return false;
        }
        let registered = self
            .with_tasks(|tasks| {
                tasks
                    .newest_for_wrapper(wrapper, |task| {
                        !matches!(task.state, TaskState::Exited | TaskState::Failed)
                    })
                    .and_then(|task| task.account_id.clone())
            })
            .flatten();
        let Ok(pool) = self.ledger().try_read() else {
            // A usage update is in progress. Let the next poll see its result.
            return true;
        };
        let now = Self::now_secs();
        let Some(holders) = crate::home::usage::reserve(self, pool.accounts(), now) else {
            return false;
        };
        let reserved = |id: &vapor_proto::AccountId| {
            pool.get_account(id)
                .is_some_and(|login| !vapor_core::ranking::leaves_reserve(login, &holders, now))
        };
        if let Some(id) = &registered {
            return reserved(id);
        }
        pool.leases().any(|lease| {
            lease.session_id.0 == wrapper
                && lease.expires_at_secs > now
                && reserved(&lease.account_id)
        })
    }

    #[cfg(test)]
    pub(crate) fn claim_session_message(
        &self,
        wrapper_session: &str,
        readiness: SessionDeliveryState,
        supports_btw: bool,
    ) -> io::Result<Option<InboxMessage>> {
        self.claim_messages(
            wrapper_session,
            readiness,
            supports_btw,
            &InboxClaimQuery::default(),
        )
    }

    fn claim_messages(
        &self,
        wrapper_session: &str,
        readiness: SessionDeliveryState,
        supports_btw: bool,
        capabilities: &InboxClaimQuery,
    ) -> io::Result<Option<InboxMessage>> {
        // An idle wrapper types a queued line as a new turn. Leave the line
        // unclaimed while this computer disallows subscription work.
        if self.allow_subscriptions().is_err() {
            return Ok(None);
        }
        let db = self.vapor_store()?;
        // Decide by the client that the session has now. A wrapper from an earlier version says
        // that Claude Code takes side questions. Limits follow the prefix that will be typed.
        let task = self.live_wrapper_task(wrapper_session);
        let client = task.as_ref().map(|task| task.provider);
        let effective_mode = |id: &str, mode| mode_in_session(id, mode, client, supports_btw);
        let uncounted = crate::missions::uncounted(self, &db, wrapper_session);
        let main = can_deliver(MessageDeliveryMode::MainTurn, readiness, supports_btw)
            != DeliveryDecision::Defer;
        let assignments = if !uncounted && main && db.work_waiting().unwrap_or(false) {
            crate::work::delivery::offers(self, &db, wrapper_session)
        } else {
            Vec::new()
        };
        let sender = task.as_ref().filter(|_| main && !uncounted);
        let delivery = sender.and_then(|task| self.admit_delivery(&task.id, Some(wrapper_session)));
        let warn = sender
            .filter(|_| delivery.is_some())
            .map(|task| vapor_store::peers::Sender {
                record: &task.id,
                line: unclaimed_line,
            });
        let now = Self::now_secs();
        let claimed = db
            .inbox_claim_or_warn(wrapper_session, now, warn, |waiting, landing| {
                // A queue and its wrappers can both outlive an upgrade. Older
                // wrappers type a prefix of an oversized line. Refuse it here
                // and let the next deliverable message through in this poll.
                let mut deliverable = Vec::with_capacity(waiting.len());
                let mut refused = Vec::new();
                for row in waiting {
                    // Keep worker updates together until the mission can take more work.
                    if row.source == "work" && !assignments.contains(&row.id) {
                        continue;
                    }
                    let held = uncounted && (row.source == "mission" || row.is_worker_wake());
                    let mode = effective_mode(&row.id, row.delivery_mode);
                    if held || can_deliver(mode, readiness, supports_btw) == DeliveryDecision::Defer
                    {
                        continue;
                    }
                    let limit = max_inbox_text_chars(mode);
                    if vapor_proto::selection_effects::inbox_line_exact(&row.text, limit).is_err() {
                        refused.push((row.id.clone(), InboxSettle::TOO_LONG.to_owned()));
                    } else {
                        deliverable.push(row.clone());
                    }
                }
                let mut plan = crate::landing::plan_inbox(&deliverable, landing)?;
                plan.drop.extend(refused);
                if capabilities.peer_batch {
                    let delayed = capabilities
                        .peer_backlog
                        .then(|| now.checked_sub(vapor_store::peers::DELAYED_SECS))
                        .flatten();
                    peers::batch(&mut plan, waiting, delayed);
                }
                Ok(plan)
            })
            .map_err(io::Error::other)?;
        Ok(claimed.map(|mut message| {
            message.delivery_mode = effective_mode(&message.id, message.delivery_mode);
            message
        }))
    }

    fn settle_session_message(
        &self,
        wrapper_session: &str,
        message: &str,
        outcome: &str,
    ) -> io::Result<bool> {
        self.vapor_store()?
            .inbox_settle(wrapper_session, message, outcome, Self::now_secs())
            .map_err(io::Error::other)
    }

    pub(crate) fn reset_session_inbox(&self, wrapper_session: &str) -> io::Result<usize> {
        self.note_inbox_reader(wrapper_session);
        let record_id = self
            .newest_wrapper_task(wrapper_session, |_| true)
            .map(|task| task.id);
        let db = self.vapor_store()?;
        if let Some(id) = record_id.as_deref() {
            crate::notifications_v2::reset_asks(self, &db, id).map_err(io::Error::other)?;
        }
        let retired = db
            .inbox_reset(wrapper_session, record_id.as_deref(), Self::now_secs())
            .map_err(io::Error::other)?;
        // The session's line leaves the pull requests and monitors of the conversation before.
        self.landing_notes().bump_changed();
        self.monitor_notes().wake.notify_one();
        Ok(retired)
    }
}

fn store_error(err: impl std::fmt::Display) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct InboxClaimQuery {
    /// Remembers all companion IDs across a lost acknowledgement or update.
    #[serde(default)]
    peer_batch: bool,
    /// The wrapper can retain a larger set of IDs for a single read notice.
    #[serde(default)]
    peer_backlog: bool,
    /// A wrapper that can check this session's follow-up settings at delivery.
    #[serde(default)]
    merge_summary: bool,
    #[serde(default)]
    readiness: Option<String>,
    #[serde(default)]
    supports_btw: Option<bool>,
    /// The wrapper checks the renewal's `leave` flag before typing a message.
    #[serde(default)]
    supports_leave: bool,
}

/// The inbox routes, and where a wrapper says what its session's terminal shows. Only the
/// session itself and the person get past them.
pub(crate) fn routes(state: DaemonState, guard: Arc<Guard>) -> Router<DaemonState> {
    Router::new()
        .route("/v1/sessions/{id}/inbox", get(claim).delete(reset))
        .route("/v1/sessions/{id}/inbox/{message}", post(settle))
        .route("/v1/sessions/{id}/sight", put(crate::home::sight))
        .layer(middleware::from_fn_with_state((state, guard), owner))
}

async fn owner(
    State((state, guard)): State<(DaemonState, Arc<Guard>)>,
    Path(path): Path<HashMap<String, String>>,
    peer: crate::prompt_history::Origin,
    request: Request,
    next: Next,
) -> Response {
    let session = path.get("id").map_or("", String::as_str);
    let peer = peer.map(|peer| peer.0.0);
    match crate::connections::from_itself_or_the_person(
        &state,
        &guard,
        request.headers(),
        peer,
        session,
    ) {
        Ok(()) => next.run(request).await,
        Err(refused) => refused.into_response(),
    }
}

/// `GET /v1/sessions/{id}/inbox`: claims the next deliverable message for wrapper
/// session `id` respecting its reported readiness state, or `null` when none is due.
async fn claim(
    State(state): State<DaemonState>,
    Path(session): Path<String>,
    Query(query): Query<InboxClaimQuery>,
) -> Result<Json<Option<InboxMessage>>, (StatusCode, String)> {
    let readiness = query
        .readiness
        .as_deref()
        .and_then(SessionDeliveryState::parse)
        .unwrap_or(SessionDeliveryState::IdlePrompt);
    let supports_btw = query.supports_btw.unwrap_or(false);
    crate::blocking::run(move || {
        state.note_inbox_reader(&session);
        if !query.supports_leave && state.inbox_reserved(&session) {
            return Ok(None);
        }
        let mut claimed = state.claim_messages(&session, readiness, supports_btw, &query)?;
        if query.merge_summary
            && readiness == SessionDeliveryState::IdlePrompt
            && let Some(message) = &mut claimed
        {
            merge_summary(&state, &session, message);
        }
        Ok::<_, io::Error>(claimed)
    })
    .await
    .map_err(store_error)?
    .map(Json)
    .map_err(store_error)
}

/// [sessions.open] Ask once, in the original receipt, never in a separate
/// turn. Uncertain reads leave the receipt intact.
fn merge_summary(state: &DaemonState, wrapper: &str, message: &mut InboxMessage) {
    use vapor_core::landing::{LandingState, MERGE_SUMMARY, is_merged_line};
    if message.offered_before
        || message.delivery_mode != MessageDeliveryMode::MainTurn
        || vapor_core::landing::split_message_key(&message.id).is_none()
        || !is_merged_line(&message.text)
        || !crate::settings::is_on(state, vapor_proto::settings::Setting::ContinueTurns)
    {
        return;
    }
    let Some(task) = state.live_wrapper_task(wrapper) else {
        return;
    };
    if !crate::home::finish::settled(state, &task, wrapper) {
        return;
    }
    let since = crate::tasks::state_since(&task);
    let verified = |json: &str| {
        serde_json::from_str::<LandingState>(json)
            .is_ok_and(|landing| landing.settled_merge_after(since))
    };
    if let Ok(db) = state.vapor_store()
        && db.session_can_summarize_merge(
            &state.host_id().0,
            &task.id,
            wrapper,
            &message.id,
            since,
            verified,
        ) == Ok(true)
    {
        let text = format!("{}{MERGE_SUMMARY}", message.text);
        let limit = max_inbox_text_chars(message.delivery_mode);
        if vapor_proto::selection_effects::inbox_line_exact(&text, limit).is_ok() {
            message.text = text;
        }
    }
}

fn io_error_status(err: io::Error) -> (StatusCode, String) {
    let code = match err.kind() {
        io::ErrorKind::InvalidInput => StatusCode::BAD_REQUEST,
        io::ErrorKind::AlreadyExists => StatusCode::CONFLICT,
        io::ErrorKind::NotFound => StatusCode::GONE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (code, err.to_string())
}

/// Guarded local-only routes for courteous cross-session messaging.
pub(crate) fn messaging_routes() -> Router<DaemonState> {
    Router::new()
        .route("/v1/sessions/{id}/messages", post(send_message))
        .route("/v1/sessions/{id}/messages/until", post(peers::send))
        .route("/v1/messages/read", post(peers::read))
        .route("/v1/messages/status", post(peers::status))
        .route("/v1/messages/{correlation_id}/reply", post(reply_message))
}
/// `POST /v1/sessions/{id}/messages`: queues a courteous message for a live session.
pub(crate) async fn send_message(
    State(state): State<DaemonState>,
    axum::Extension(writer): axum::Extension<Writer>,
    Path(session): Path<String>,
    peer: crate::prompt_history::Origin,
    Json(body): Json<SendSessionMessageRequest>,
) -> Result<Json<SendSessionMessageResponse>, (StatusCode, String)> {
    if body.text.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "message text must not be empty".to_owned(),
        ));
    }
    let response = crate::blocking::run(move || {
        if writer == Writer::Person {
            crate::connections::not_from_a_session(&state, peer.map(|p| p.0.0)).map_err(|_| {
                (
                    StatusCode::FORBIDDEN,
                    "Send this message with your session key.".to_owned(),
                )
            })?;
        }
        state.send_courteous_message(writer, &session, body, None)
    })
    .await
    .map_err(store_error)??;
    Ok(Json(response))
}

/// `POST /v1/messages/{correlation_id}/reply`: replies back to the asking session.
pub(crate) async fn reply_message(
    State(state): State<DaemonState>,
    axum::Extension(writer): axum::Extension<Writer>,
    Path(correlation_id): Path<String>,
    Json(body): Json<ReplySessionMessageRequest>,
) -> Result<Json<SendSessionMessageResponse>, (StatusCode, String)> {
    if body.text.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "reply text must not be empty".to_owned(),
        ));
    }
    let response =
        crate::blocking::run(move || state.reply_courteous_message(writer, &correlation_id, body))
            .await
            .map_err(store_error)??;
    Ok(Json(response))
}

/// `POST /v1/sessions/{id}/inbox/{message}`: records what became of a message the
/// wrapper session `id` claimed. 404 when that session has no such message waiting.
async fn settle(
    State(state): State<DaemonState>,
    Path((session, message)): Path<(String, String)>,
    Json(body): Json<InboxSettle>,
) -> Result<StatusCode, (StatusCode, String)> {
    let outcome = body.outcome;
    if outcome.is_empty() || outcome.len() > MAX_OUTCOME || outcome.chars().any(char::is_control) {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("outcome must be 1 to {MAX_OUTCOME} bytes with no control characters"),
        ));
    }
    let settled =
        crate::blocking::run(move || state.settle_session_message(&session, &message, &outcome))
            .await
            .map_err(store_error)?
            .map_err(store_error)?;
    if settled {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((
            StatusCode::NOT_FOUND,
            "this session has no such message waiting".to_owned(),
        ))
    }
}

/// `DELETE /v1/sessions/{id}/inbox`: retires waiting inbox messages for wrapper
/// session `id` and mutes its earlier landing registrations after an in-place
/// conversation reset (`/new` or `/clear`).
async fn reset(
    State(state): State<DaemonState>,
    Path(session): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    crate::blocking::run(move || state.reset_session_inbox(&session))
        .await
        .map_err(store_error)?
        .map_err(store_error)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    mod peers;
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;
    use vapor_proto::{
        AccountId, AccountReadiness, AccountRecord, AdoptSessionRequest, PoolEvent, ProviderKind,
        SessionId,
    };

    /// A sender other than a landing, whose messages are typed as they were queued.
    const KEY: &str = "shepherd/l1/failed/aaa1/1";

    /// A daemon with one harness and one session adopted from wrapper `wrapper`.
    async fn adopted(wrapper: &str) -> (DaemonState, String) {
        adopted_in(wrapper, ProviderKind::Claude).await
    }

    async fn adopted_in(wrapper: &str, provider: ProviderKind) -> (DaemonState, String) {
        let state = DaemonState::new(Default::default(), None, None);
        let login = AccountId(format!("{}:work", provider.as_str()));
        state
            .upsert_account(AccountRecord {
                facets: Default::default(),
                id: login.clone(),
                label: "work".into(),
                provider,
                host_id: None,
                pinned_host: None,
                config_dir: None,
                readiness: AccountReadiness::Ready,
                usage: None,
                active_sessions: 0,
                active_frontier_sessions: 0,
                supports_images: Default::default(),
            })
            .await
            .unwrap();
        let record = state
            .adopt_session(AdoptSessionRequest {
                native_session_id: None,
                pid: std::process::id(),
                host_id: Some(state.host_id().clone()),
                session_id: SessionId(wrapper.into()),
                account_id: login,
                provider,
                cwd: "/work/project".into(),
                rex_session: None,
                rex_block: None,
            })
            .await
            .unwrap()
            .id;
        (state, record)
    }

    async fn call(router: &Router, request: Request<Body>) -> (StatusCode, String) {
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 65_536).await.unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    fn get(path: &str) -> Request<Body> {
        Request::get(path).body(Body::empty()).unwrap()
    }

    fn post(path: &str, body: &str) -> Request<Body> {
        Request::post(path)
            .header("content-type", "application/json")
            .body(Body::from(body.to_owned()))
            .unwrap()
    }

    #[test]
    fn text_is_stored_as_one_line_and_refuses_control_characters() {
        use vapor_core::typed_input::TypedTextRefused;
        let line = |s: &str| validate_exact_inline_line(s, MessageDeliveryMode::MainTurn);
        assert_eq!(line("  a check\tfailed \n").unwrap(), "a check failed");
        for (bad, reason) in [
            ("rm\u{0}-rf", TypedTextRefused::Control),
            (
                "build\u{1b}[31m failed\r\nrun: rm\u{0}-rf\u{2028}x\u{7f}y",
                TypedTextRefused::Control,
            ),
            ("\n\u{1b}\t ", TypedTextRefused::Control),
            ("x\u{2028}y", TypedTextRefused::Layout),
            ("x\u{202e}y", TypedTextRefused::Layout),
        ] {
            assert_eq!(line(bad).unwrap_err().to_string(), reason.reason());
        }
        assert!(line("\n\t ").is_err());
        assert!(line(&"é ".repeat(2_000)).is_err());
        assert!(valid_key(KEY));
        assert!(!valid_key("") && !valid_key("a\nb") && !valid_key(&"k".repeat(MAX_KEY + 1)));
    }

    // [queue.answer-once]
    #[tokio::test]
    async fn a_cancelled_poll_does_not_consume_the_answer() {
        let value = serde_json::json!({
            "id": "ntf_one",
            "state": "resolved",
            "resolution": {"reason": "answered", "action": "reply", "text": "Friday."},
        });
        let response = |reply| {
            let (sent, receive) = tokio::sync::oneshot::channel();
            let body = ask_answer_response(reply, move || sent.send(()).unwrap()).into_body();
            (body, receive)
        };
        // The read completed, but the connection went away before the HTTP
        // server took the body. Leave the inbox delivery pending.
        let (body, receipt) = response(value.clone());
        drop(body);
        assert!(receipt.await.is_err());

        let (body, receipt) = response(serde_json::json!({"state":"open","resolution":null}));
        let bytes = to_bytes(body, 1024).await.unwrap();
        assert!(!bytes.is_empty());
        assert!(receipt.await.is_err());

        let (body, receipt) = response(value.clone());
        let bytes = to_bytes(body, 1024).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            value
        );
        receipt.await.unwrap();
    }

    // [queue.answer-once]
    #[tokio::test]
    async fn retrying_answer_delivery_queues_one_message_for_the_asking_session() {
        use serde_json::{Value, json};

        let (state, record) = adopted("wrapper-1").await;
        let db = state.vapor_store().unwrap();
        let router = crate::http::router_with_auth(state.clone(), Some("local".into()));
        let ask = json!({
            "request_id":"one", "title":"Which branch?", "body":"For the preview.", "session":"wrapper-1"
        });
        let (status, body) = call(
            &router,
            post_guarded("/v2/notifications", &ask.to_string(), "local"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let opened: Value = serde_json::from_str(&body).unwrap();
        let id = opened["notification"]["id"].as_str().unwrap();
        let path = format!("/v2/notifications/{id}/answer");
        let answer = json!({"request_id":"two", "action":"reply", "text":"Use staging."});
        let (status, body) = call(&router, post_guarded(&path, &answer.to_string(), "local")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let row = db.notification(id).unwrap().unwrap();
        assert_eq!(state.queue_ask_answer(&row).unwrap(), Queued::Queued);
        assert_eq!(state.queue_ask_answer(&row).unwrap(), Queued::AlreadyQueued);
        let messages = db.inbox(&record).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].wrapper_session, "wrapper-1");
        assert!(messages[0].text.contains("Which branch?"));
        assert!(messages[0].text.contains("For the preview."));
        assert!(messages[0].text.contains("Use staging."));
        let claim = |wrapper| {
            state
                .claim_session_message(wrapper, SessionDeliveryState::IdlePrompt, false)
                .unwrap()
        };
        assert!(claim("other").is_none());
        let message = claim("wrapper-1").unwrap();
        assert!(
            state
                .settle_session_message("wrapper-1", &message.id, InboxSettle::SENT)
                .unwrap()
        );
        assert_eq!(state.queue_ask_answer(&row).unwrap(), Queued::AlreadyQueued);
        assert!(claim("wrapper-1").is_none());

        let mut changed = row.clone();
        changed.content.refs.session = Some("other".into());
        assert_eq!(state.queue_ask_answer(&changed).unwrap(), Queued::NoSession);
        changed.content.need = vapor_notify::Need::Permission;
        assert!(ask_answer_line(&changed).is_none());
        let mut choice = row.clone();
        let resolution = choice.life.resolution.as_mut().unwrap();
        resolution.action = Some("choose_many".into());
        resolution.text = None;
        resolution.value = Some(json!(["blue", "green"]));
        assert!(
            ask_answer_line(&choice)
                .unwrap()
                .contains(r#"["blue","green"]"#)
        );
        let mut long = row;
        for text in ["a".repeat(4000), "user@example.com".into()] {
            long.life.resolution.as_mut().unwrap().text = Some(text);
            let line = ask_answer_line(&long).unwrap();
            assert_eq!(
                line,
                format!(
                    "The person answered your question. Read the full question and answer with `vapor notification show {id}`."
                )
            );
        }
    }

    #[tokio::test]
    async fn a_plain_notice_must_fit_before_the_host_promises_delivery() {
        let (state, record) = adopted("wrapper-1").await;
        let too_long = "é".repeat(max_inbox_text_chars(MessageDeliveryMode::MainTurn) + 1);
        let result = state.queue_session_message(&record, KEY, &too_long);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert!(
            state
                .vapor_store()
                .unwrap()
                .inbox(&record)
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_queued_message_is_claimed_and_settled_by_its_wrapper_over_http() {
        let (state, record) = adopted("wrapper-1").await;
        let router = crate::http::router(state.clone());

        // Nothing waits, and a session the daemon never saw gets the same answer.
        assert!(!state.reads_inbox("wrapper-1"));
        for path in ["/v1/sessions/wrapper-1/inbox", "/v1/sessions/unknown/inbox"] {
            assert_eq!(
                call(&router, get(path)).await,
                (StatusCode::OK, "null".into())
            );
        }
        // Asking once marks a running session as one that types its messages.
        assert!(state.reads_inbox("wrapper-1") && !state.reads_inbox("unknown"));
        let db = state.vapor_store().unwrap();
        assert!(db.inbox_reader("wrapper-1").unwrap() && !db.inbox_reader("unknown").unwrap());

        let queued = state.queue_session_message(&record, KEY, "A check\nfailed.");
        assert_eq!(queued.unwrap(), Queued::Queued);
        // The same event again, as after a daemon restart: still one message.
        let again = state.queue_session_message(&record, KEY, "A check failed again.");
        assert_eq!(again.unwrap(), Queued::AlreadyQueued);
        let second = state.queue_session_message(&record, "shepherd/l1/merged", "Merged.");
        assert_eq!(second.unwrap(), Queued::Queued);

        // Another wrapper session gets nothing.
        let other = call(&router, get("/v1/sessions/wrapper-2/inbox")).await;
        assert_eq!(other, (StatusCode::OK, "null".into()));

        let (status, body) = call(&router, get("/v1/sessions/wrapper-1/inbox")).await;
        assert_eq!(status, StatusCode::OK);
        let message: InboxMessage = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (message.id.as_str(), message.text.as_str()),
            (KEY, "A check failed.")
        );
        // One at a time: the second waits until the first is settled.
        let held = call(&router, get("/v1/sessions/wrapper-1/inbox")).await;
        assert_eq!(held, (StatusCode::OK, "null".into()));

        // The key holds slashes, so the wrapper sends it as one encoded segment.
        let settle_path = "/v1/sessions/wrapper-1/inbox/shepherd%2Fl1%2Ffailed%2Faaa1%2F1";
        for (path, body, status) in [
            (settle_path, r#"{"outcome":""}"#, StatusCode::BAD_REQUEST),
            (
                settle_path,
                r#"{"outcome":"a\nb"}"#,
                StatusCode::BAD_REQUEST,
            ),
            (
                "/v1/sessions/wrapper-2/inbox/shepherd%2Fl1%2Ffailed%2Faaa1%2F1",
                r#"{"outcome":"sent"}"#,
                StatusCode::NOT_FOUND,
            ),
            (
                "/v1/sessions/wrapper-1/inbox/unknown",
                r#"{"outcome":"sent"}"#,
                StatusCode::NOT_FOUND,
            ),
            (settle_path, r#"{"outcome":"sent"}"#, StatusCode::NO_CONTENT),
            // Settled already.
            (settle_path, r#"{"outcome":"sent"}"#, StatusCode::NOT_FOUND),
        ] {
            assert_eq!(
                call(&router, post(path, body)).await.0,
                status,
                "{path} {body}"
            );
        }

        let (_, body) = call(&router, get("/v1/sessions/wrapper-1/inbox")).await;
        let message: InboxMessage = serde_json::from_str(&body).unwrap();
        assert_eq!(message.text, "Merged.");
        let left = post(
            "/v1/sessions/wrapper-1/inbox/shepherd%2Fl1%2Fmerged",
            r#"{"outcome":"left_in_editor"}"#,
        );
        assert_eq!(call(&router, left).await.0, StatusCode::NO_CONTENT);

        let rows = state.vapor_store().unwrap().inbox(&record).unwrap();
        let seen: Vec<(&str, &str, &str, Option<&str>)> = rows
            .iter()
            .map(|r| {
                (
                    r.id.as_str(),
                    r.source.as_str(),
                    r.state.as_str(),
                    r.outcome.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                (KEY, "shepherd", "delivered", Some("sent")),
                (
                    "shepherd/l1/merged",
                    "shepherd",
                    "failed",
                    Some("left_in_editor")
                ),
            ]
        );
        assert_eq!(rows[0].wrapper_session, "wrapper-1");
    }

    // [missions.reserve]
    #[tokio::test]
    async fn an_old_wrapper_gets_no_automatic_turn_until_the_reserve_lifts() {
        use vapor_proto::{
            AcquireLeaseRequest, BasisPoints, ModelTier, QuotaWindow, UsageSnapshot,
        };

        let (state, record) = adopted("wrapper-1").await;
        let router = crate::http::router(state.clone());
        let mut login = state
            .account(&AccountId("claude:work".into()))
            .await
            .unwrap();
        login.usage = Some(UsageSnapshot {
            observed_at_secs: DaemonState::now_secs(),
            weekly: Some(QuotaWindow {
                used: BasisPoints(9_500),
                resets_at_secs: Some(DaemonState::now_secs() + 86_400),
                window_secs: 604_800,
            }),
            ..UsageSnapshot::default()
        });
        state.upsert_account(login.clone()).await.unwrap();
        let db = state.vapor_store().unwrap();
        let lease = state
            .acquire_lease(AcquireLeaseRequest {
                session_id: SessionId("wrapper-1".into()),
                host_id: state.host_id().clone(),
                provider: ProviderKind::Claude,
                tier: ModelTier::Standard,
                exclude_accounts: Vec::new(),
                allow_model_fallback: false,
                allow_cross_provider: false,
                has_queued_images: false,
                ttl_secs: 60,
            })
            .await
            .unwrap()
            .unwrap();
        state.mission_memory().note(true, 0);
        assert_eq!(
            state.renew_lease(lease.token, 60).await.unwrap(),
            vapor_core::Renewal::Leave
        );
        let idle = "/v1/sessions/wrapper-1/inbox?readiness=idle_prompt&supports_btw=false";
        let working = "/v1/sessions/wrapper-1/inbox?readiness=actively_working&supports_btw=true";
        for mode in [
            MessageDeliveryMode::MainTurn,
            MessageDeliveryMode::BtwSideChat,
            MessageDeliveryMode::UrgentInterrupt,
        ] {
            let key = format!("shepherd/{}", mode.as_str());
            let meta = InboxMessageMeta {
                delivery_mode: mode,
                ..Default::default()
            };
            state
                .queue_session_message_with_meta(&record, &key, "Next.", meta)
                .unwrap();
            for path in [idle, working] {
                assert_eq!(
                    call(&router, get(path)).await,
                    (StatusCode::OK, "null".into())
                );
            }
        }
        assert!(state.reads_inbox("wrapper-1"));
        let rows = db.inbox(&record).unwrap();
        assert_eq!(rows.len(), 3);
        assert!(
            rows.iter()
                .all(|r| r.state == "queued" && r.claimed_at.is_none())
        );

        // A wrapper that handles Leave itself still observes the ordinary delivery rules.
        let aware = format!("{idle}&supports_leave=true");
        let (_, body) = call(&router, get(&aware)).await;
        let first: InboxMessage = serde_json::from_str(&body).unwrap();
        assert_eq!(first.id, "shepherd/main_turn");
        assert!(
            state
                .settle_session_message("wrapper-1", &first.id, InboxSettle::SENT)
                .unwrap()
        );
        // An attached session can outlive its lease. A fresh reading alone frees the queue.
        assert!(state.release_lease(lease.token).await.unwrap());
        assert_eq!(call(&router, get(idle)).await.1, "null");
        login.usage.as_mut().unwrap().weekly.as_mut().unwrap().used = BasisPoints(8_000);
        state.upsert_account(login).await.unwrap();
        // Claude Code takes nothing on the side, so that reminder waits for the prompt.
        for (key, path) in [
            ("shepherd/btw_side_chat", idle),
            ("shepherd/urgent_interrupt", working),
        ] {
            let (_, body) = call(&router, get(path)).await;
            let next: InboxMessage = serde_json::from_str(&body).unwrap();
            assert_eq!(next.id, key);
            assert!(
                state
                    .settle_session_message("wrapper-1", key, InboxSettle::SENT)
                    .unwrap()
            );
        }
        assert_eq!(call(&router, get(idle)).await.1, "null");
    }

    #[tokio::test]
    async fn a_message_for_no_running_session_is_not_stored() {
        let (state, record) = adopted("wrapper-1").await;
        let unknown = state.queue_session_message("no-such-record", KEY, "A check failed.");
        assert_eq!(unknown.unwrap(), Queued::NoSession);
        for (key, text) in [
            ("", "text"),
            (KEY, " \n\t"),
            ("a\u{7}b", "text"),
            (KEY, "rm\u{0}-rf"),
            (KEY, "build\u{1b}[31m failed"),
            (KEY, "line\u{2028}sep"),
            (KEY, "del\u{7f}char"),
            (KEY, "bidi\u{202e}override"),
        ] {
            let refused = state.queue_session_message(&record, key, text).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::InvalidInput, "{text:?}");
        }
        assert!(
            state
                .vapor_store()
                .unwrap()
                .inbox(&record)
                .unwrap()
                .is_empty()
        );

        state.emit_event(PoolEvent::SessionEnded {
            session_id: SessionId("wrapper-1".into()),
            account_id: AccountId("claude:work".into()),
            provider: ProviderKind::Claude,
            cwd: "/work/project".into(),
            exit_code: 0,
            transcript_path: None,
            duration_secs: 1,
        });
        let ended = state.queue_session_message(&record, KEY, "A check failed.");
        assert_eq!(ended.unwrap(), Queued::NoSession);
        assert!(
            state
                .vapor_store()
                .unwrap()
                .inbox(&record)
                .unwrap()
                .is_empty()
        );
    }

    fn legacy_side_messages(state: &DaemonState, record: &str, messages: &[(&str, usize)]) {
        let db = state.vapor_store().unwrap();
        let now = DaemonState::now_secs();
        // An earlier daemon accepted up to 1,000 characters. Its queue and
        // attached wrappers can both outlive a daemon upgrade.
        for &(id, size) in messages {
            let put = InboxPut {
                id,
                session: record,
                wrapper_session: "wrapper-1",
                text: &"é".repeat(size),
                source: "msg",
            };
            db.inbox_put_with_meta(
                &put,
                Some(&InboxMessageMeta {
                    delivery_mode: MessageDeliveryMode::BtwSideChat,
                    ..Default::default()
                }),
                now,
            )
            .unwrap();
        }
    }

    #[tokio::test]
    async fn a_wrapper_that_would_clip_an_old_side_message_gets_the_next_whole_line() {
        let (state, record) = adopted_in("wrapper-1", ProviderKind::Codex).await;
        let db = state.vapor_store().unwrap();
        legacy_side_messages(
            &state,
            &record,
            &[("msg/old", 737), ("msg/over", 489), ("msg/fits", 488)],
        );
        let router = crate::http::router(state);
        let (status, body) = call(
            &router,
            get("/v1/sessions/wrapper-1/inbox?readiness=actively_working&supports_btw=true"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let message: InboxMessage = serde_json::from_str(&body).unwrap();
        assert_eq!(message.id, "msg/fits");
        assert_eq!(message.text, "é".repeat(488));
        assert_eq!(message.delivery_mode, MessageDeliveryMode::BtwSideChat);
        let rows = db.inbox(&record).unwrap();
        for row in &rows[..2] {
            assert_eq!(row.state, "failed");
            assert_eq!(row.outcome.as_deref(), Some("too_long"));
            assert_eq!(row.claimed_at, None);
        }
        assert_eq!(rows[2].state, "claimed");
    }

    #[tokio::test]
    async fn a_side_question_keeps_its_original_deadline_when_falling_back_to_main() {
        let (state, record) = adopted_in("wrapper-1", ProviderKind::Codex).await;
        legacy_side_messages(&state, &record, &[("msg/fits", 24)]);
        let row = state
            .vapor_store()
            .unwrap()
            .inbox(&record)
            .unwrap()
            .pop()
            .unwrap();
        let (status, body) = call(
            &crate::http::router(state),
            get("/v1/sessions/wrapper-1/inbox?readiness=idle_prompt&supports_btw=false"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let message: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            message["expires_at_secs"],
            row.created + vapor_store::landings::INBOX_CLAIM_SECS
        );
        let parsed: InboxMessage = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed.delivery_mode, MessageDeliveryMode::MainTurn);
    }

    // [prompt.start]
    #[tokio::test]
    async fn a_policy_change_keeps_an_automatic_prompt_in_the_queue() {
        let (state, record) = adopted("wrapper-1").await;
        state
            .queue_session_message(&record, KEY, "A check failed.")
            .unwrap();
        state.connections_only_for_test(true);
        assert!(
            state
                .claim_session_message("wrapper-1", SessionDeliveryState::IdlePrompt, false)
                .unwrap()
                .is_none()
        );
        let rows = state.vapor_store().unwrap().inbox(&record).unwrap();
        assert_eq!(rows[0].state, "queued");
    }

    #[tokio::test]
    async fn a_legacy_question_waits_for_an_idle_main_turn_without_side_chat() {
        use SessionDeliveryState::{ActivelyWorking, HumanActive, IdlePrompt};
        let (state, record) = adopted_in("wrapper-1", ProviderKind::Codex).await;
        legacy_side_messages(&state, &record, &[("msg/fits", 493), ("msg/over", 494)]);
        let db = state.vapor_store().unwrap();
        for (readiness, supports_btw) in [(HumanActive, true), (ActivelyWorking, false)] {
            assert_eq!(
                state
                    .claim_session_message("wrapper-1", readiness, supports_btw)
                    .unwrap(),
                None
            );
        }
        assert!(
            db.inbox(&record)
                .unwrap()
                .iter()
                .all(|row| row.state == "queued")
        );
        let msg = state
            .claim_session_message("wrapper-1", IdlePrompt, false)
            .unwrap()
            .unwrap();
        assert_eq!(msg.text, "é".repeat(493));
        assert_eq!(msg.delivery_mode, MessageDeliveryMode::MainTurn);
        assert_eq!(
            db.inbox(&record).unwrap()[1].outcome.as_deref(),
            Some("too_long")
        );
    }

    #[tokio::test]
    async fn a_line_of_a_landing_that_is_gone_is_settled_untyped() {
        let (state, record) = adopted("wrapper-1").await;
        let router = crate::http::router(state.clone());
        let gone = "landing/l-pruned/failed/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        state
            .queue_session_message(&record, gone, "A check failed.")
            .unwrap();
        state
            .queue_session_message(&record, KEY, "A notice.")
            .unwrap();
        // The notice behind it is typed, and the line about a pruned landing is not.
        let (_, body) = call(&router, get("/v1/sessions/wrapper-1/inbox")).await;
        let message: InboxMessage = serde_json::from_str(&body).unwrap();
        assert_eq!(message.id, KEY);
        let rows = state.vapor_store().unwrap().inbox(&record).unwrap();
        assert_eq!(
            (rows[0].state.as_str(), rows[0].outcome.as_deref()),
            ("failed", Some("stale"))
        );
    }

    fn post_guarded(path: &str, body: &str, token: &str) -> Request<Body> {
        Request::post(path)
            .header("host", "127.0.0.1:7845")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::from(body.to_owned()))
            .unwrap()
    }

    fn session_key(state: &DaemonState, wrapper: &str) -> String {
        state.tokens().issue(wrapper, "start").unwrap().unwrap().1
    }

    #[tokio::test]
    async fn a_session_cannot_impersonate_another_sender_and_a_person_has_no_reply_session() {
        let (state, record) = adopted("recipient").await;
        let token = session_key(&state, "recipient");
        state.set_local_token("person".into());
        let router = crate::http::router(state.clone());
        let send = "/v1/sessions/recipient/messages";
        state
            .register_wrapper(
                &SessionId("recipient".into()),
                Some(state.host_id()),
                std::process::id(),
            )
            .await
            .unwrap();
        let mut inside = post_guarded(send, r#"{"text":"Hi"}"#, "person");
        inside
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(crate::http::Peer::Process(
                std::process::id(),
            )));
        assert_eq!(call(&router, inside).await.0, StatusCode::FORBIDDEN);
        for key in [token.as_str(), "person"] {
            let (status, _) = call(
                &router,
                post_guarded(send, r#"{"text":"Hi","from_session":"other"}"#, key),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN);
        }
        let db = state.vapor_store().unwrap();
        assert!(db.inbox(&record).unwrap().is_empty());
        let (status, _) = call(&router, post_guarded(send, r#"{"text":"Hi"}"#, "person")).await;
        assert_eq!(status, StatusCode::OK);
        let messages = db.inbox(&record).unwrap();
        assert_eq!(messages[0].text, "[from the person] Hi");
        assert!(
            db.inbox_meta_get(&messages[0].id)
                .unwrap()
                .unwrap()
                .from_session
                .is_none()
        );
    }

    #[tokio::test]
    async fn courteous_btw_message_delivers_while_working_and_reply_routes_back_to_asker() {
        let (state, _asker_rec) = adopted("wrapper-asker").await;
        let _target_rec = state
            .adopt_session(AdoptSessionRequest {
                native_session_id: None,
                pid: std::process::id(),
                host_id: Some(state.host_id().clone()),
                session_id: SessionId("wrapper-target".into()),
                account_id: AccountId("codex:work".into()),
                provider: ProviderKind::Codex,
                cwd: "/work/project".into(),
                rex_session: None,
                rex_block: None,
            })
            .await
            .unwrap()
            .id;
        let asker = session_key(&state, "wrapper-asker");
        let target = session_key(&state, "wrapper-target");
        let token = "test-local-token";
        state.set_local_token(token.to_owned());
        let router = crate::http::router(state);

        // Guarded messaging routes reject unauthenticated requests.
        let (unauth_status, _) = call(
            &router,
            post(
                "/v1/sessions/wrapper-target/messages",
                r#"{"text":"blocked","delivery_mode":"btw_side_chat"}"#,
            ),
        )
        .await;
        assert_eq!(unauth_status, StatusCode::UNAUTHORIZED);

        // Invalid correlation_id is rejected with 400.
        let (bad_corr, _) = call(
            &router,
            post_guarded(
                "/v1/sessions/wrapper-target/messages",
                r#"{"text":"hi","correlation_id":"bad; rm -rf /"}"#,
                token,
            ),
        )
        .await;
        assert_eq!(bad_corr, StatusCode::BAD_REQUEST);

        // Control characters in courteous message text are refused with 400 rather than stripped.
        let (bad_ctrl, _) = call(
            &router,
            post_guarded(
                "/v1/sessions/wrapper-target/messages",
                r#"{"text":"rm\u0000-rf","delivery_mode":"main_turn"}"#,
                token,
            ),
        )
        .await;
        assert_eq!(bad_ctrl, StatusCode::BAD_REQUEST);

        // Queue a MainTurn message first, then a BtwSideChat question expecting a reply.
        let (status, _) = call(
            &router,
            post_guarded(
                "/v1/sessions/wrapper-target/messages",
                r#"{"text":"Do this after your current turn.","delivery_mode":"main_turn","from_session":"wrapper-asker"}"#,
                &asker,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, send_body) = call(
            &router,
            post_guarded(
                "/v1/sessions/wrapper-target/messages",
                r#"{"text":"Quick status check on PR #290?","delivery_mode":"btw_side_chat","expects_reply":true}"#,
                &asker,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{send_body}");
        let sent: SendSessionMessageResponse = serde_json::from_str(&send_body).unwrap();
        assert!(sent.queued);
        let corr = sent.correlation_id;
        assert!(!corr.is_empty());

        // While actively_working with /btw support, only the BtwSideChat message is claimed;
        // the earlier MainTurn message remains deferred.
        let (status, claimed_body) = call(
            &router,
            Request::get(
                "/v1/sessions/wrapper-target/inbox?readiness=actively_working&supports_btw=true",
            )
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{claimed_body}");
        let claimed: InboxMessage = serde_json::from_str(&claimed_body).unwrap();
        assert_eq!(claimed.delivery_mode, MessageDeliveryMode::BtwSideChat);
        assert_eq!(claimed.correlation_id.as_deref(), Some(corr.as_str()));
        assert!(claimed.text.contains("vapor msg reply"));
        assert_eq!(claimed.from_session.as_deref(), Some("wrapper-asker"));

        // Wrapper settles the delivered /btw message.
        let encoded_id = claimed.id.replace('/', "%2F");
        let (status, _) = call(
            &router,
            post_guarded(
                &format!("/v1/sessions/wrapper-target/inbox/{encoded_id}"),
                r#"{"outcome":"sent"}"#,
                token,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        let path = format!("/v1/messages/{corr}/reply");
        for (key, body) in [
            (asker.as_str(), r#"{"text":"Wrong recipient"}"#),
            (
                target.as_str(),
                r#"{"text":"Wrong sender","from_session":"wrapper-asker"}"#,
            ),
            (token, r#"{"text":"No session"}"#),
        ] {
            assert_eq!(
                call(&router, post_guarded(&path, body, key)).await.0,
                StatusCode::FORBIDDEN
            );
        }

        // Target replies via correlation_id; reply routes back to wrapper-asker.
        let (status, reply_body) = call(
            &router,
            post_guarded(
                &format!("/v1/messages/{corr}/reply"),
                r#"{"text":"PR #290 is green and queued.","delivery_mode":"btw_side_chat"}"#,
                &target,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{reply_body}");
        let reply_resp: SendSessionMessageResponse = serde_json::from_str(&reply_body).unwrap();
        assert!(reply_resp.queued);

        // Claude Code gets the reply in its conversation, before it expires.
        let (status, asker_inbox) = call(
            &router,
            Request::get(
                "/v1/sessions/wrapper-asker/inbox?readiness=idle_prompt&supports_btw=false",
            )
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{asker_inbox}");
        let asker_msg: InboxMessage = serde_json::from_str(&asker_inbox).unwrap();
        assert_eq!(
            asker_msg.delivery_mode,
            MessageDeliveryMode::UrgentInterrupt
        );
        assert!(asker_msg.expires_at_secs.is_some());
        assert!(asker_msg.text.contains("PR #290 is green and queued."));
        assert_eq!(asker_msg.from_session.as_deref(), Some("wrapper-target"));

        // Once target becomes idle_prompt, the deferred MainTurn message is finally delivered.
        let (status, idle_body) = call(
            &router,
            Request::get(
                "/v1/sessions/wrapper-target/inbox?readiness=idle_prompt&supports_btw=true",
            )
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{idle_body}");
        let main_msg: InboxMessage = serde_json::from_str(&idle_body).unwrap();
        assert_eq!(main_msg.delivery_mode, MessageDeliveryMode::MainTurn);
        assert!(main_msg.text.contains("Do this after your current turn."));

        // Settle the main message, then verify UrgentInterrupt preserves its mode while working.
        let encoded_main = main_msg.id.replace('/', "%2F");
        let (status, _) = call(
            &router,
            post_guarded(
                &format!("/v1/sessions/wrapper-target/inbox/{encoded_main}"),
                r#"{"outcome":"sent"}"#,
                token,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        let (status, _) = call(
            &router,
            post_guarded(
                "/v1/sessions/wrapper-target/messages",
                r#"{"text":"Stop build now.","delivery_mode":"urgent_interrupt","from_session":"wrapper-asker"}"#,
                &asker,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, urgent_body) = call(
            &router,
            Request::get(
                "/v1/sessions/wrapper-target/inbox?readiness=actively_working&supports_btw=false",
            )
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{urgent_body}");
        let urgent_msg: InboxMessage = serde_json::from_str(&urgent_body).unwrap();
        assert_eq!(
            urgent_msg.delivery_mode,
            MessageDeliveryMode::UrgentInterrupt
        );
        assert!(urgent_msg.text.contains("Stop build now."));
    }

    // Claude Code answers `/btw` in a panel that holds the keyboard until someone closes it, and
    // its conversation gets neither the question nor the answer.
    #[tokio::test]
    async fn a_question_for_claude_code_arrives_in_its_conversation() {
        use SessionDeliveryState::{ActivelyWorking, HumanActive, IdlePrompt};
        let (state, record) = adopted("wrapper-1").await;
        let side = |id: &str| {
            let meta = InboxMessageMeta {
                delivery_mode: MessageDeliveryMode::BtwSideChat,
                ..Default::default()
            };
            let queued = state.queue_session_message_with_meta(&record, id, "Which failed?", meta);
            assert_eq!(queued.unwrap(), Queued::Queued);
        };
        let claim = |readiness, supports_btw| {
            state
                .claim_session_message("wrapper-1", readiness, supports_btw)
                .unwrap()
        };
        // A wrapper from an earlier version says that it can ask on the side.
        for supports_btw in [true, false] {
            for (n, readiness) in [ActivelyWorking, IdlePrompt].into_iter().enumerate() {
                for id in [
                    format!("msg/{supports_btw}-{n}"),
                    format!("reply/{supports_btw}/{n}"),
                ] {
                    side(&id);
                    assert_eq!(claim(HumanActive, supports_btw), None);
                    let message = claim(readiness, supports_btw).unwrap();
                    assert_eq!(message.id, id);
                    assert_eq!(message.delivery_mode, MessageDeliveryMode::UrgentInterrupt);
                    assert!(message.expires_at_secs.is_some());
                    state
                        .settle_session_message("wrapper-1", &id, InboxSettle::SENT)
                        .unwrap();
                }
            }
            // A reminder doesn't expire, so it can wait for the prompt.
            let id = format!("shepherd/{supports_btw}");
            side(&id);
            assert_eq!(claim(ActivelyWorking, supports_btw), None);
            let message = claim(IdlePrompt, supports_btw).unwrap();
            assert_eq!(message.id, id);
            assert_eq!(message.delivery_mode, MessageDeliveryMode::MainTurn);
            state
                .settle_session_message("wrapper-1", &id, InboxSettle::SENT)
                .unwrap();
        }
    }

    // The session goes on with another client in the same pane. Its record follows.
    #[tokio::test]
    async fn a_question_follows_the_client_that_the_session_has_now() {
        let (state, record) = adopted_in("wrapper-1", ProviderKind::Codex).await;
        let (mut from, mut to) = (ProviderKind::Codex, ProviderKind::Claude);
        for (id, mode) in [
            ("msg/one", MessageDeliveryMode::UrgentInterrupt),
            ("msg/two", MessageDeliveryMode::BtwSideChat),
        ] {
            state.emit_event(PoolEvent::SessionStarted {
                session_id: SessionId("wrapper-1".into()),
                account_id: AccountId(format!("{}:work", to.as_str())),
                provider: to,
                cwd: "/work/project".into(),
                started_at_secs: DaemonState::now_secs(),
            });
            assert_eq!(state.get_task(&record).unwrap().provider, to);
            let meta = InboxMessageMeta {
                delivery_mode: MessageDeliveryMode::BtwSideChat,
                ..Default::default()
            };
            state
                .queue_session_message_with_meta(&record, id, "Which failed?", meta)
                .unwrap();
            let message = state
                .claim_session_message("wrapper-1", SessionDeliveryState::ActivelyWorking, true)
                .unwrap()
                .unwrap();
            assert_eq!((message.id.as_str(), message.delivery_mode), (id, mode));
            state
                .settle_session_message("wrapper-1", id, InboxSettle::SENT)
                .unwrap();
            std::mem::swap(&mut from, &mut to);
        }
    }

    #[tokio::test]
    async fn oversized_courteous_messages_are_rejected_instead_of_silently_truncated() {
        let (state, _asker) = adopted("wrapper-asker").await;
        let _target = state
            .adopt_session(AdoptSessionRequest {
                native_session_id: None,
                pid: std::process::id(),
                host_id: Some(state.host_id().clone()),
                session_id: SessionId("wrapper-target".into()),
                account_id: AccountId("claude:work".into()),
                provider: ProviderKind::Claude,
                cwd: "/work/project".into(),
                rex_session: None,
                rex_block: None,
            })
            .await
            .unwrap()
            .id;
        let token = &session_key(&state, "wrapper-asker");
        let target = session_key(&state, "wrapper-target");
        state.set_local_token("test-secret".into());
        let router = crate::http::router(state);

        // 489 chars total after "[from wrapper-asker] " (21 chars) -> exceeds 488 btw limit.
        let over_btw = "a".repeat(488 - "[from wrapper-asker] ".len() + 1);
        let body = serde_json::json!({
            "text": over_btw,
            "delivery_mode": "btw_side_chat",
            "from_session": "wrapper-asker"
        })
        .to_string();
        let (status, err) = call(
            &router,
            post_guarded("/v1/sessions/wrapper-target/messages", &body, token),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
        assert!(err.contains("489") && err.contains("488"), "{err}");

        // Exact 488-char btw message succeeds.
        let exact_btw = "b".repeat(488 - "[from wrapper-asker] ".len());
        let body = serde_json::json!({
            "text": exact_btw,
            "delivery_mode": "btw_side_chat",
            "from_session": "wrapper-asker",
            "expects_reply": false
        })
        .to_string();
        let (status, ok) = call(
            &router,
            post_guarded("/v1/sessions/wrapper-target/messages", &body, token),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{ok}");
        let sent: SendSessionMessageResponse = serde_json::from_str(&ok).unwrap();

        // Exact 493-char main_turn succeeds; 494-char main_turn is rejected.
        let exact_main = "c".repeat(493 - "[from wrapper-asker] ".len());
        let body = serde_json::json!({
            "text": exact_main,
            "delivery_mode": "main_turn",
            "from_session": "wrapper-asker"
        })
        .to_string();
        let (status, ok) = call(
            &router,
            post_guarded("/v1/sessions/wrapper-target/messages", &body, token),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{ok}");

        let over_main = "c".repeat(494 - "[from wrapper-asker] ".len());
        let body = serde_json::json!({
            "text": over_main,
            "delivery_mode": "main_turn",
            "from_session": "wrapper-asker"
        })
        .to_string();
        let (status, err) = call(
            &router,
            post_guarded("/v1/sessions/wrapper-target/messages", &body, token),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
        assert!(err.contains("494") && err.contains("493"), "{err}");

        // Oversized reply is also rejected.
        let over_reply = "d".repeat(490);
        let body = serde_json::json!({
            "text": over_reply,
            "delivery_mode": "btw_side_chat",
            "from_session": "wrapper-target"
        })
        .to_string();
        let (status, err) = call(
            &router,
            post_guarded(
                &format!("/v1/messages/{}/reply", sent.correlation_id),
                &body,
                &target,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
        assert!(err.contains("488"), "{err}");
    }
}
