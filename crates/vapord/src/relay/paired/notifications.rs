// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{CloudConfig, DaemonState, RelayConfig, current_issuer, pairing, same_link};
use crate::notifications_v2::now;
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use vapor_proto::session_views::{opaque_id, paired::device_identifier};
use vapor_store::notifications::paired::wire::{
    Audience, Disposition, GrantQuery, Locator, Prepare, Receipt, Revoke, Submission,
};

pub(crate) const FEATURE: &str = "paired-notification-mailbox-v1";

async fn linked(state: &DaemonState) -> Option<CloudConfig> {
    let owned = state.clone();
    crate::blocking::run(move || pairing(&owned))
        .await
        .ok()
        .flatten()
}

async fn recipient(
    state: &DaemonState,
    host: &str,
    phone: &str,
    notification: &str,
) -> Option<(CloudConfig, Audience)> {
    if host != state.host_id().0 || !device_identifier(host) || !device_identifier(phone) {
        return None;
    }
    // Approval locators never carry an action hint from the phone. Check the
    // source at both local review steps, then recheck its digest under the lock.
    let state = state.clone();
    let id = notification.to_owned();
    let (cfg, permission) = crate::blocking::run(move || {
        let cfg = pairing(&state)?;
        let row = state.vapor_store().ok()?.notification(&id).ok()??;
        Some((
            cfg,
            row.content.need == Some(vapor_notify::Need::Permission),
        ))
    })
    .await
    .ok()??;
    let mode = if permission { "&decisions=once" } else { "" };
    let path = format!(
        "/api/relay/v2/paired-notifications/recipient?host_id={host}&device_id={phone}{mode}"
    );
    let raw = current_issuer(&cfg, &path, None).await?;
    let who: Audience = serde_json::from_slice(&raw).ok()?;
    if who.host_id != host
        || who.device_id != phone
        || Some(who.host_device_id.as_str()) != cfg.device_id.as_deref()
    {
        return None;
    }
    Some((cfg, who))
}

/// Entered only behind the same local-person middleware as other host grant creation.
pub(crate) async fn prepare(state: DaemonState, d: Prepare) -> Result<Response, StatusCode> {
    if !d.valid() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let seen = d.seen_updated;
    let (cfg, who) = recipient(&state, &d.host_id, &d.device_id, &d.notification_id)
        .await
        .ok_or(StatusCode::FORBIDDEN)?;
    crate::blocking::run(move || {
        let db = state.vapor_store().ok()?;
        if pairing(&state).as_ref() != Some(&cfg) {
            return None;
        }
        let review = state
            .with_forum_quote_check(|c| {
                db.prepare_notification_pair(&who, &d.notification_id, seen, &d.actions, now(), c)
            })
            .ok()??;
        // Pending rows are inert. Recheck a separately opened snapshot and policy before disclosing a prepared form.
        let current = state
            .with_forum_quote_check(|c| {
                db.pending_notification_form(&who, &review.locator, now(), c)
            })
            .ok()??;
        (current == review.form && pairing(&state).as_ref() == Some(&cfg)).then_some(review)
    })
    .await
    .ok()
    .flatten()
    .map(|r| Json(r).into_response())
    .ok_or(StatusCode::NOT_FOUND)
}

pub(crate) async fn approve(state: DaemonState, loc: Locator) -> Result<Response, StatusCode> {
    if !loc.valid() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let (cfg, who) = recipient(&state, &loc.host_id, &loc.device_id, &loc.notification_id)
        .await
        .ok_or(StatusCode::FORBIDDEN)?;
    crate::blocking::run(move || {
        if !who.matches(&loc) || pairing(&state).as_ref() != Some(&cfg) {
            return false;
        }
        let Ok(db) = state.vapor_store() else {
            return false;
        };
        state
            .with_forum_quote_check(|c| {
                db.approve_notification_pair(&who, &loc, now(), c, &|| {
                    (pairing(&state).as_ref() == Some(&cfg)).then(now)
                })
            })
            .unwrap_or(false)
            && pairing(&state).as_ref() == Some(&cfg)
    })
    .await
    .ok()
    .filter(|x| *x)
    .map(|_| Json(json!({"applied":true})).into_response())
    .ok_or(StatusCode::CONFLICT)
}

pub(crate) async fn grants(state: DaemonState, d: GrantQuery) -> Result<Response, StatusCode> {
    if d.host_id != state.host_id().0 || !d.valid() {
        return Err(StatusCode::BAD_REQUEST);
    }
    crate::blocking::run(move || {
        state
            .vapor_store()
            .ok()?
            .notification_grants(&d)
            .ok()
            .flatten()
    })
    .await
    .ok()
    .flatten()
    .map(|page| Json(page).into_response())
    .ok_or(StatusCode::SERVICE_UNAVAILABLE)
}

pub(crate) async fn revoke(state: DaemonState, d: Revoke) -> Result<Response, StatusCode> {
    if d.host_id != state.host_id().0 || !d.valid() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let applied = crate::blocking::run(move || {
        let db = state.vapor_store().ok()?;
        db.revoke_notification_pair(&d.host_id, &d.grant_id).ok()
    })
    .await
    .ok()
    .flatten()
    .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(json!({"applied": applied})).into_response())
}

#[derive(Deserialize)]
enum Marker {
    #[serde(rename = "paired_notification")]
    Message,
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Show,
    Answer,
    Receipt,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Incoming {
    #[serde(rename = "type")]
    _marker: Marker,
    exchange_id: String,
    authority: Audience,
    locator: Locator,
    operation: Operation,
    submission: Option<Submission>,
    request_id: Option<String>,
}
pub(super) fn exchange_id(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
            }
        })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    authority: Audience,
    exchange_id: String,
    grant_id: String,
    request_id: String,
}

/// A suspended frame is not a grant to mutate. The issuer admits one current authenticated request
/// on this exact host connection; the durable host grant and generation are checked at commit.
async fn claim(
    state: &DaemonState,
    cfg: &RelayConfig,
    m: &Incoming,
    s: &Submission,
) -> Option<CloudConfig> {
    let cloud = linked(state).await?;
    if cloud.relay_url != cfg.relay_url
        || cloud.token != cfg.token
        || cloud.host_id.as_deref() != Some(&cfg.host_id)
        || cloud.device_id.as_deref() != Some(&m.authority.host_device_id)
    {
        return None;
    }
    let body=serde_json::to_vec(&json!({"exchange_id":m.exchange_id,"grant_id":m.locator.grant_id,"request_id":s.request_id})).ok()?;
    let bytes = current_issuer(
        &cloud,
        "/api/relay/v2/paired-notifications/claim",
        Some(body),
    )
    .await?;
    let accepted: Claim = serde_json::from_slice(&bytes).ok()?;
    (m.authority == accepted.authority
        && m.exchange_id == accepted.exchange_id
        && m.locator.grant_id == accepted.grant_id
        && s.request_id == accepted.request_id)
        .then_some(cloud)
}

pub(crate) async fn handle(state: &DaemonState, cfg: &RelayConfig, m: Incoming) -> Option<String> {
    if !exchange_id(&m.exchange_id)
        || !m.authority.matches(&m.locator)
        || m.locator.host_id != cfg.host_id
    {
        return None;
    }
    let claimed = match (&m.operation, &m.submission, &m.request_id) {
        (Operation::Show, None, None) => None,
        (Operation::Receipt, None, Some(id)) if opaque_id(id, "") => None,
        (Operation::Answer, Some(s), None) if s.matches(&m.locator) => {
            Some(claim(state, cfg, &m, s).await?)
        }
        _ => return None,
    };
    let (state, cfg) = (state.clone(), cfg.clone());
    crate::blocking::run(move || {
        let current = || {
            same_link(&state, &cfg, Some(&m.authority.host_device_id))
                && claimed
                    .as_ref()
                    .is_none_or(|expected| pairing(&state).as_ref() == Some(expected))
        };
        let result = if current() {
            project(&state, &m, &current).filter(|_| current())
        } else {
            None
        };
        serde_json::to_string(&json!({
            "type": "paired_notification_result",
            "exchange_id": m.exchange_id,
            "result": result,
        }))
        .ok()
    })
    .await
    .ok()
    .flatten()
}

/// Reacquire both the text policy and a database snapshot at return. Only the durable
/// notification transition inside the original submission can wake the Mission.
fn project(state: &DaemonState, m: &Incoming, current: &dyn Fn() -> bool) -> Option<Value> {
    let db = state.vapor_store().ok()?;
    if matches!(m.operation, Operation::Show) {
        let read = || {
            state
                .with_forum_quote_check(|check| {
                    db.show_paired_notification(&m.authority, &m.locator, now(), check)
                })
                .ok()
                .flatten()
        };
        let first = read()?;
        let final_form = read()?;
        return (first == final_form).then_some(final_form);
    }
    let (id, uncertain) = if let Some(submission) = &m.submission {
        let entered = state
            .with_forum_quote_check(|check| {
                db.answer_notification_pair(
                    &m.authority,
                    &m.locator,
                    submission,
                    now(),
                    check,
                    &|| current().then(now),
                )
            })
            .ok()?;
        let initial = entered.disposition;
        if let Some(row) = entered.into_newly_applied() {
            crate::notifications_v2::wake_readers(state, &db);
            crate::notifications_v2::note_mailbox_disposition(state, &row);
        }
        if initial == Disposition::Unavailable {
            return None;
        }
        (
            &submission.request_id,
            initial == Disposition::OutcomeUnknown,
        )
    } else {
        (m.request_id.as_ref()?, false)
    };
    let durable = state
        .with_forum_quote_check(|check| {
            db.notification_pair_receipt(&m.authority, &m.locator, id, now(), check)
        })
        .ok()?;
    let disposition = if uncertain && durable == Disposition::NotApplied {
        Disposition::OutcomeUnknown
    } else {
        durable
    };
    serde_json::to_value(Receipt {
        request_id: id.clone(),
        disposition,
    })
    .ok()
}
