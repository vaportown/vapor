// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] Stop waiting on an explicit result. Nothing in
//! the sender's text or the recipient's current turn can supply one.

use super::{Condition, DaemonState, Writer, store_error, validate_exact_inline_line};
use crate::{http::PrivateJson, prompt_history::Origin};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{StatusCode, header},
    response::IntoResponse,
};
use vapor_proto::{
    MAX_PEER_BACKLOG, MAX_PEER_BATCH, MessageDeliveryMode, MessageUntil, ScopedMessage,
    SendSessionMessageResponse, valid_peer_message_id,
};
use vapor_store::landings::{InboxPlan, InboxRow};

pub(super) async fn send(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    Path(session): Path<String>,
    peer: Origin,
    PrivateJson(body): PrivateJson<ScopedMessage>,
) -> Result<Json<SendSessionMessageResponse>, (StatusCode, String)> {
    if body.message.text.trim().is_empty() {
        return Err((StatusCode::BAD_REQUEST, "Give a message to send.".into()));
    }
    crate::blocking::run(move || {
        let (folder, author) =
            crate::field::caller(&state, &writer, peer.map(|p| p.0.0), String::new()).ok_or((
                StatusCode::FORBIDDEN,
                "Send this message with your session key.".into(),
            ))?;
        let condition = match body.until {
            MessageUntil::Merged(url) => {
                let pr = vapor_core::messaging::message_pull_request(&url).ok_or_else(|| {
                    (
                        StatusCode::BAD_REQUEST,
                        "Give a full GitHub pull request URL.".to_owned(),
                    )
                })?;
                Condition::Merged(pr)
            }
            MessageUntil::Work(id) => {
                let revision =
                    crate::work::message_revision(&state, &folder, author.as_deref(), id)
                        .map_err(|e| (StatusCode::FORBIDDEN, e))?;
                Condition::Work { id, revision }
            }
        };
        state
            .send_courteous_message(writer, &session, body.message, Some(condition))
            .map(Json)
    })
    .await
    .map_err(store_error)?
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Key {
    id: String,
}

pub(super) async fn status(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    peer: Origin,
    PrivateJson(key): PrivateJson<Key>,
) -> Result<impl IntoResponse, StatusCode> {
    let status = crate::blocking::run(move || {
        if !valid_peer_message_id(&key.id) {
            return Err(StatusCode::BAD_REQUEST);
        }
        crate::field::caller(&state, &writer, peer.map(|p| p.0.0), String::new())
            .ok_or(StatusCode::FORBIDDEN)?;
        let sender = state.message_sender(writer, None).map_err(|e| e.0)?;
        state
            .vapor_store()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            .peer_status(
                &key.id,
                sender.as_ref().map(|(_, id)| id.as_str()),
                DaemonState::now_secs(),
            )
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            .ok_or(StatusCode::NOT_FOUND)
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)??;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(status)))
}

pub(super) async fn read(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    peer: Origin,
    PrivateJson(key): PrivateJson<Key>,
) -> Result<impl IntoResponse, StatusCode> {
    let batch = crate::blocking::run(move || {
        if !valid_peer_message_id(&key.id) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let (_, Some(record)) =
            crate::field::caller(&state, &writer, peer.map(|p| p.0.0), String::new())
                .ok_or(StatusCode::FORBIDDEN)?
        else {
            return Err(StatusCode::FORBIDDEN);
        };
        let Writer::Session { session } = writer else {
            return Err(StatusCode::FORBIDDEN);
        };
        state
            .vapor_store()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            .peer_read(&key.id, &record, &session, DaemonState::now_secs())
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            .ok_or(StatusCode::NOT_FOUND)
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)??;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(batch)))
}

/// A late receipt for a previous attempt must never settle a new question.
/// Each member therefore has to be on its first offer. Stop at the first
/// other sender type or mode, even if that row currently has to wait.
pub(super) fn batch(plan: &mut InboxPlan, waiting: &[InboxRow], delayed: Option<u64>) {
    let Some(claim) = &mut plan.claim else { return };
    if !claim.carries.is_empty() || !valid_peer_message_id(&claim.id) {
        return;
    }
    let Some(start) = waiting.iter().position(|r| r.id == claim.id) else {
        return;
    };
    let rows = &waiting[start..];
    let overdue = |r: &InboxRow| delayed.is_some_and(|before| r.created <= before);
    let backlog = overdue(&rows[0]);
    let count = rows
        .iter()
        .take(if backlog {
            MAX_PEER_BACKLOG
        } else {
            MAX_PEER_BATCH
        })
        .take_while(|r| {
            r.from_session
                && r.session == rows[0].session
                && r.claimed_at.is_none()
                && r.delivery_mode.is_main_turn()
                && (!backlog || overdue(r))
                && matches!(r.source.as_str(), "msg" | "reply")
                && valid_peer_message_id(&r.id)
                && !plan.drop.iter().any(|(id, _)| id == &r.id)
        })
        .count();
    if count < 2 {
        return;
    }
    claim
        .carries
        .extend(rows[1..count].iter().map(|r| r.id.clone()));
    if backlog {
        // Old coordination can contain deadlines. Preserve every line
        // and let the recipient check what still applies in one turn.
        plan.read_batch = true;
        claim.text = format!(
            "{count} session messages have waited at least 30 minutes. Run `vapor msg read {}` to read them together. Check which requests still apply.",
            claim.id
        );
        return;
    }
    let joined = rows[..count]
        .iter()
        .map(|r| r.text.as_str())
        .collect::<Vec<_>>()
        .join(" | ");
    claim.text = match validate_exact_inline_line(&joined, MessageDeliveryMode::MainTurn) {
        Ok(line) if line == joined => line,
        _ => {
            plan.read_batch = true;
            format!(
                "You have {count} session messages. Run `vapor msg read {}` to read them together.",
                claim.id
            )
        }
    };
}
