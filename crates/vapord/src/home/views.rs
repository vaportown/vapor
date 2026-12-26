// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Publishing data and changing a personal view are separate routes. Only
//! the screen's person-only action accepts edits or returns personal state.

use super::{No, Reply};
use crate::{
    DaemonState,
    http::{Peer, PrivateJson},
    prompt_history::Origin,
    tokens::Writer,
};
use axum::{
    Extension, Json,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use vapor_core::secrets::redact_secrets;
use vapor_proto::{
    TaskState,
    home::{HomeReply, Refusal, Role},
    missions::{Status as MissionStatus, mission_of},
    views::{Card, Edit, Request, Status, Subject},
};

pub(super) fn cards(state: &DaemonState) -> Vec<Card> {
    state
        .vapor_store()
        .ok()
        .and_then(|db| db.view_cards().ok())
        .unwrap_or_default()
}

fn publisher(
    state: &DaemonState,
    peer: Option<Peer>,
    writer: &Writer,
    request: &Request,
) -> Option<(Subject, String)> {
    match writer {
        Writer::Person => {
            crate::connections::not_from_a_session(state, peer).ok()?;
            let subject = request.subject.as_ref()?;
            if request.mission || !vapor_proto::views::valid_text(subject.id(), 256) {
                return None;
            }
            let exists = match subject {
                Subject::Session(id) => state
                    .get_task(id)?
                    .host_id
                    .as_ref()
                    .is_none_or(|h| h == state.host_id()),
                Subject::Mission(id) => {
                    state.vapor_store().ok()?.mission_record(id).ok()?.is_some()
                }
            };
            exists.then(|| (subject.clone(), "You".into()))
        }
        Writer::Session { session } if request.subject.is_none() => {
            crate::connections::outside_other_sessions(
                state,
                peer,
                Some(session),
                "Publish views from one session.",
            )
            .ok()?;
            let (id, mission) = state.with_tasks(|tasks| {
                let mut matching = tasks.records().filter(|t| {
                    t.session_id.as_ref().is_some_and(|s| &s.0 == session)
                        && t.host_id.as_ref() == Some(state.host_id())
                        && matches!(
                            t.state,
                            TaskState::Working | TaskState::Waiting | TaskState::Idle
                        )
                });
                let t = matching.next()?;
                if matching.next().is_some() {
                    return None;
                }
                Some((t.id.clone(), mission_of(t).map(|(m, r)| (m.to_string(), r))))
            })??;
            if !request.mission {
                return Some((Subject::Session(id.clone()), id));
            }
            let (mission, Role::Chat) = mission? else {
                return None;
            };
            let record = state.vapor_store().ok()?.mission_record(&mission).ok()??;
            if record.chat.as_ref() != Some(&id) || record.status == MissionStatus::Archived {
                return None;
            }
            Some((Subject::Mission(mission), id))
        }
        _ => None,
    }
}

pub(crate) async fn handle(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    peer: Origin,
    PrivateJson(request): PrivateJson<Request>,
) -> Response {
    let peer = peer.map(|p| p.0.0);
    let answer = crate::blocking::run(move || publish(&state, peer, &writer, request)).await;
    match answer {
        Ok(Ok(reply)) => ([(header::CACHE_CONTROL, "no-store")], Json(reply)).into_response(),
        Ok(Err((code, error))) => (code, Json(serde_json::json!({"error":error}))).into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

fn publish(
    state: &DaemonState,
    peer: Option<Peer>,
    writer: &Writer,
    request: Request,
) -> Result<Status, (StatusCode, String)> {
    let Some((subject, author)) = publisher(state, peer, writer, &request) else {
        let message = "Use your session or its mission chat. In a personal terminal, name the session or mission.";
        return Err((StatusCode::FORBIDDEN, message.into()));
    };
    let db = state.vapor_store().map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Vapor could not open the view.".to_owned(),
        )
    })?;
    let item = if let Some(submission) = request.submit {
        let doc = &submission.document;
        doc.check().map_err(|e| (StatusCode::BAD_REQUEST, e))?;
        let text =
            serde_json::to_string(doc).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
        if redact_secrets(&text) != text {
            return Err((
                StatusCode::BAD_REQUEST,
                "Remove possible secrets from this view.".into(),
            ));
        }
        let result = db
            .change_view(&subject, |v| {
                v.submit(&author, submission, DaemonState::now_secs())
            })
            .map_err(|e| (StatusCode::CONFLICT, e))?;
        super::touch(state);
        result
    } else {
        db.view(&subject)
            .map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, e))?
    };
    Ok(Status {
        subject,
        revision: item.revision,
        active: item.active.is_some(),
        proposed: item.offered.is_some(),
    })
}

pub(super) async fn act(state: &DaemonState, subject: Subject, edit: Option<(u64, Edit)>) -> Reply {
    let state = state.clone();
    crate::blocking::run(move || {
        let db = state
            .vapor_store()
            .map_err(|_| No::new(Refusal::Failed, "Cannot open this view."))?;
        let item = match edit {
            None => db.view(&subject).map_err(|e| No::new(Refusal::Failed, e))?,
            Some((base, change)) => {
                if base == 0 {
                    return Err(No::new(Refusal::Gone, "The view is gone."));
                }
                let updated = db
                    .change_view(&subject, |v| v.edit(base, change))
                    .map_err(|e| No::new(Refusal::Changed, e))?;
                super::touch(&state);
                updated
            }
        };
        Ok(HomeReply::View {
            item: Box::new(item),
        })
    })
    .await
    .map_err(|_| No::new(Refusal::Failed, "Vapor could not read the view."))?
}
