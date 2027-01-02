// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A one-shot view for the person's local companion. No daemon credentials,
//! terminal handles, account IDs, paths, or tool output cross this boundary.

use super::{needs, recent, sessions};
use crate::{events_v2::Guard, http::Peer, state::DaemonState};
use axum::{
    Extension, Json,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use vapor_proto::home::{HomeReply, MomentKind, SessionInput, SessionState};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Query {
    session: Option<String>,
}

// [sessions.open]
pub(super) async fn read(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    headers: HeaderMap,
    Json(query): Json<Query>,
) -> Response {
    let Some(Extension(ConnectInfo(peer))) = peer else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let refuse = || crate::http::local_person_refusal(&state, &guard, &headers, Some(peer));
    if let Some(refused) = refuse() {
        return refused;
    }
    let id = query.session;
    if id
        .as_ref()
        .is_some_and(|id| id.is_empty() || id.len() > 256 || id.chars().any(char::is_control))
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let local = state.clone();
    let selection = id.clone();
    let Ok(Some((mut snapshot, original))) =
        crate::blocking::run(move || project(&local, selection.as_deref())).await
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(session) = id {
        let action = SessionInput::Read {
            session: session.clone(),
        };
        if let HomeReply::Input { offer } =
            crate::session_approval::input::for_screen(state.clone(), action).await
        {
            snapshot["offer"] = json!(offer);
        }
        if original != identity(&state, &session) {
            return StatusCode::CONFLICT.into_response();
        }
    }
    if let Some(refused) = refuse() {
        return refused;
    }
    ([(header::CACHE_CONTROL, "no-store")], Json(snapshot)).into_response()
}

/// This stays on the host. The same wrapper can change login or conversation
/// between reading the record and asking the input service for an offer.
#[derive(PartialEq)]
struct Identity {
    created: u64,
    wrapper: Option<vapor_proto::SessionId>,
    provider: vapor_proto::ProviderKind,
    login: Option<vapor_proto::AccountId>,
    native: Option<Value>,
    folder: String,
}

fn identity(state: &DaemonState, id: &str) -> Option<Identity> {
    let mut task = state.get_task(id)?;
    if !sessions::is_here(state, &task)
        || sessions::state_of(&task) == SessionState::Closed
        || crate::tasks::cut_off(&task)
    {
        return None;
    }
    Some(Identity {
        created: task.created_at_secs,
        wrapper: task.session_id,
        provider: task.provider,
        login: task.account_id,
        native: task.facets.remove(vapor_proto::NATIVE_SESSION_FACET),
        folder: task.cwd,
    })
}

fn project(state: &DaemonState, id: Option<&str>) -> Option<(Value, Option<Identity>)> {
    let original = id.and_then(|id| identity(state, id));
    let needs = needs::read(state);
    let (_, sessions, mut chapters, _, _) = sessions::read(state, &needs);
    let rows: Vec<_> = sessions
        .into_iter()
        .filter(|s| s.state != SessionState::Closed && !s.cut_off && id.is_none_or(|id| id == s.id))
        .map(|s| {
            let status = match s.state {
                SessionState::NeedsYou => "needs_you",
                SessionState::Working => "working",
                SessionState::WaitingForUsage { .. } => "waiting",
                SessionState::Done => "idle",
                SessionState::Closed => unreachable!(),
            };
            json!({
                "id": s.id, "title": s.title, "client": s.client.name(), "model": s.family,
                "effort": s.effort, "branch": s.branch, "status": status,
                "started": s.started, "updated": s.updated, "summary": s.summary,
                "review": needs.iter().any(|n| n.session.as_deref() == Some(s.id.as_str()) && n.kind.waits_for_person() && !n.waiting_for_info())
            })
        })
        .collect();
    if id.is_some() && (rows.len() != 1 || original.is_none()) {
        return None;
    }
    chapters.retain(|chapter| id == Some(chapter.session.as_str()));
    let mut moments = id
        .and_then(|id| recent::conversation(state, id))
        .unwrap_or_default();
    moments.retain(|m| {
        matches!(
            m.kind,
            MomentKind::Asked | MomentKind::Said | MomentKind::Update
        )
    });
    let result = json!({
        "host": state.host_id().0, "sessions": rows, "chapters": chapters, "moments": moments
    });
    Some((result, original))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::{AccountId, HostId, NATIVE_SESSION_FACET, TaskState};

    // [sessions.open] The phone reads the list and the selected conversation separately.
    #[tokio::test]
    async fn phone_snapshots_omit_view_attachments() {
        let bed = recent::tests::Bed::new().await;
        for id in [None, Some("a")] {
            let local = bed.state.clone();
            let reply = crate::blocking::run(move || project(&local, id).unwrap().0)
                .await
                .unwrap();
            assert!(reply.get("views").is_none());
            if let Some(id) = id {
                assert_eq!(reply["sessions"].as_array().unwrap().len(), 1);
                assert_eq!(reply["sessions"][0]["id"], id);
            } else {
                assert_eq!(reply["moments"], json!([]));
            }
        }
    }

    // [sessions.open] An in-place handoff can change the native conversation
    // before the next offer comes back without replacing the wrapper.
    #[tokio::test]
    async fn changing_the_login_or_record_invalidates_an_open_read() {
        let bed = recent::tests::Bed::new().await;
        let state = &bed.state;
        let first = identity(state, "a").unwrap();
        let task = state.get_task("a").unwrap();
        for change in 0..4 {
            let mut other = task.clone();
            match change {
                0 => other.account_id = Some(AccountId("different".into())),
                1 => other.facets.get_mut(NATIVE_SESSION_FACET).unwrap()["id"] = json!("different"),
                2 => other.state = TaskState::Exited,
                _ => other.host_id = Some(HostId("remote".into())),
            }
            state.hold_tasks().upsert(other);
            assert!(identity(state, "a").as_ref() != Some(&first));
            if change >= 2 {
                assert!(identity(state, "a").is_none());
            }
        }
    }
}
