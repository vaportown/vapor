// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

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
use vapor_proto::{
    home::{HomeReply, MomentKind, NeedKind, Role, SessionInput, SessionState},
    missions::{Status as MissionStatus, mission_of},
    views::{Layout, Subject, View},
};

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
                "review": needs.iter().any(|n| n.session.as_deref() == Some(s.id.as_str()) && matches!(n.kind, NeedKind::Question | NeedKind::SignIn | NeedKind::Permission))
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
    let mut result = json!({
        "host": state.host_id().0, "sessions": rows, "chapters": chapters, "moments": moments
    });
    if let (Some(id), Some(identity)) = (id, original.as_ref())
        && let Some(views) = attached(state, id, identity.created)
    {
        result["views"] = views;
    }
    Some((result, original))
}

/// Only accepted results attached to the open conversation can leave with
/// its snapshot. The phone can change its display without a new grant to edit.
pub(super) fn attached(state: &DaemonState, id: &str, started: u64) -> Option<Value> {
    let db = state.vapor_store().ok()?;
    let mut panels = Vec::new();
    if let Ok(view) = db.view(&Subject::Session(id.to_owned()))
        && let Some(result) = panel("session", &view)
    {
        panels.push(result);
    }
    if let Some(task) = state.get_task(id)
        && let Some((mission, Role::Chat)) = mission_of(&task)
        && let Ok(Some(record)) = db.mission_record(mission)
        && record.status != MissionStatus::Archived
        && record.chat.as_deref() == Some(id)
        && let Ok(view) = db.view(&Subject::Mission(mission.into()))
        && let Some(result) = panel("mission", &view)
    {
        panels.push(result);
    }
    (!panels.is_empty()).then(|| {
        json!({
            "version": 1, "session": id, "started": started, "panels": panels,
        })
    })
}

fn panel(scope: &str, view: &View) -> Option<Value> {
    let publication = view.active.as_ref()?;
    let doc = &publication.document;
    let unit = match &doc.layout {
        Layout::Compare { unit, .. } => Some(unit),
        Layout::Choices => None,
    };
    // Project once in saved order. The iPhone can turn the filter off locally.
    let mut prefs = view.prefs.clone();
    prefs.filtered = false;
    let projected = doc.project(&prefs);
    Some(json!({
        "scope": scope, "revision": view.revision, "title": doc.title,
        "result": doc.result, "pinned": view.pinned, "at": publication.at,
        "finding": projected.finding(doc, &prefs), "unit": unit,
        "above": prefs.above, "filtered": view.prefs.filtered,
        "bars": unit.is_some() && !prefs.hide_bars, "kept": prefs.kept,
        "rows": projected.rows,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::{AccountId, HostId, NATIVE_SESSION_FACET, TaskState};

    // [sessions.open] The Swift reader decodes this same envelope in PhoneViewTests.
    #[tokio::test]
    async fn a_phone_reads_only_the_open_sessions_accepted_results() {
        use vapor_proto::views::{Edit, Submission};
        let bed = recent::tests::Bed::new().await;
        let state = &bed.state;
        let db = state.vapor_store().unwrap();
        let subject = Subject::Session("a".into());
        let input = include_str!("../../../vapor-proto/fixtures/view-compare-v1.json");
        let mut submission = Submission {
            base: 0,
            publish: false,
            document: serde_json::from_str(input).unwrap(),
        };
        db.change_view(&subject, |view| {
            view.submit("writer", submission.clone(), 42)
        })
        .unwrap();
        assert!(attached(state, "a", 7).is_none());
        db.change_view(&subject, |view| view.edit(1, Edit::Accept))
            .unwrap();
        db.change_view(&subject, |view| view.edit(2, Edit::Pin(true)))
            .unwrap();
        let expected: Value = serde_json::from_str(include_str!(
            "../../../vapor-proto/fixtures/phone-view-v1.json"
        ))
        .unwrap();
        assert_eq!(attached(state, "a", 7), Some(expected));
        assert!(attached(state, "b", 7).is_none());
        // As in read(), lookup can wait for the session's ledger entry.
        let snapshot = |id: Option<&'static str>| {
            let local = state.clone();
            crate::blocking::run(move || project(&local, id).unwrap().0)
        };
        assert!(snapshot(None).await.unwrap().get("views").is_none());
        submission.base = 3;
        submission.document.title = "Unreviewed".into();
        db.change_view(&subject, |v| v.submit("writer", submission, 50))
            .unwrap();
        let detail = snapshot(Some("a")).await.unwrap();
        assert_eq!(detail["views"]["panels"][0]["title"], "Page weight");
        assert_eq!(detail["views"]["started"], detail["sessions"][0]["started"]);
        assert!(!detail["views"].to_string().contains("Unreviewed"));
        db.change_view(&subject, |view| view.edit(4, Edit::Remove))
            .unwrap();
        assert!(snapshot(Some("a")).await.unwrap().get("views").is_none());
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
