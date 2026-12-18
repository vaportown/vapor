// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A local, person-controlled consumer of the host's public session events.
use super::{DaemonState, Guard, Origin, admitted, chapters, indexed, metadata, refusal};
use crate::http::PrivateJson;
use axum::{
    Extension, Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use vapor_proto::chapters::{ChapterQuery, FAILED_TURN, INTERRUPTED_TURN, OVERSIZED_TURN};
use vapor_search::{SearchIndex, history};
use vapor_store::{
    VaporStore,
    mission_effects::{
        automatic::{Approval, Progress, Work},
        digest,
    },
};

pub(super) fn routes() -> Router<DaemonState> {
    Router::new().route("/v1/history/auto-summaries", get(status).post(update))
}

#[derive(serde::Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Change {
    On {
        source: String,
        daily_fuel: u64,
        turn_fuel: u64,
    },
    Off,
}
async fn status(
    State(state): State<DaemonState>,
    Extension(g): Extension<Arc<Guard>>,
    peer: Origin,
    h: HeaderMap,
) -> Response {
    settings(state, g, peer, h, None).await
}
async fn update(
    State(state): State<DaemonState>,
    Extension(g): Extension<Arc<Guard>>,
    peer: Origin,
    h: HeaderMap,
    PrivateJson(change): PrivateJson<Change>,
) -> Response {
    settings(state, g, peer, h, Some(change)).await
}
async fn settings(
    state: DaemonState,
    g: Arc<Guard>,
    peer: Origin,
    h: HeaderMap,
    change: Option<Change>,
) -> Response {
    if let Some(r) = refusal(&state, &g, &h, peer) {
        return r;
    }
    let Ok(db) = state.vapor_store() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let host = state.host_id().0.clone();
    let result = crate::blocking::run(move || {
        let now = DaemonState::now_secs();
        match change {
            None => db.auto_summary_status(&host, now),
            Some(Change::Off) => db.set_auto_summary(&host, "off", 0, 0, now),
            Some(Change::On {
                source,
                daily_fuel,
                turn_fuel,
            }) if source != "off" => {
                db.set_auto_summary(&host, &source, daily_fuel, turn_fuel, now)
            }
            _ => Err("Invalid automatic summary settings".to_string()),
        }
    })
    .await;
    match result {
        Ok(Ok(p)) => ([(axum::http::header::CACHE_CONTROL, "no-store")], Json(p)).into_response(),
        Ok(Err(reason)) if reason == "Invalid automatic summary settings" => {
            StatusCode::BAD_REQUEST.into_response()
        }
        _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

pub(crate) async fn current(state: &DaemonState, approval: &Approval) -> bool {
    let q = ChapterQuery {
        host_id: approval.job.host.clone(),
        task_id: approval.job.record.clone(),
        session_id: approval.binding.wrapper.clone(),
        expand: None,
        completion_only: false,
        timeline: None,
        earlier: None,
    };
    matches!(chapters::binding(state,&q).await,Ok(Some((row,sid))) if row==approval.binding && sid==approval.session)
        && admitted(state, &approval.session).await == Ok(true)
}

/// Trail verifies local status positions without returning any content.
/// Only a completed turn within the selection limits can reach the helper.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Completed,
    Local(&'static str),
}

pub(crate) fn outcome(meta: &serde_json::Value) -> Option<Outcome> {
    if meta.get("segments").is_some() {
        return None;
    }
    match (meta["action"].as_str()?, meta["status"].as_str()?) {
        ("ready", "Completed") => Some(Outcome::Completed),
        ("oversized", "Completed") => Some(Outcome::Local(OVERSIZED_TURN)),
        ("terminal", "Interrupted") => Some(Outcome::Local(INTERRUPTED_TURN)),
        ("terminal", "Failed") => Some(Outcome::Local(FAILED_TURN)),
        _ => None,
    }
}

// Read only metadata until both the *first* and the selected turn prove
// eligibility. A late index update cannot enroll a pre-existing conversation.
async fn advance(
    state: &DaemonState,
    db: &VaporStore,
    w: &Work,
    local_only: bool,
) -> Option<Progress> {
    let q = ChapterQuery {
        host_id: w.host.clone(),
        task_id: w.record.clone(),
        session_id: None,
        expand: None,
        completion_only: false,
        timeline: None,
        earlier: None,
    };
    let (binding, sid) = chapters::binding(state, &q).await.ok()??;
    if binding.wrapper.is_none()
        || (w.policy.source != "all" && w.policy.source != binding.provider)
        || !admitted(state, &sid).await.ok()?
    {
        return Some(Progress::Done);
    }
    let report = indexed(&sid, true).await?;
    let rows = report.chapters.first()?.turns.as_ref()?;
    let path = history::path(&state.database_path()?);
    let host = w.host.clone();
    let session = sid.clone();
    let n = crate::blocking::run(move || {
        SearchIndex::open_history(&path, true)?
            .digest_lane(&host, &session)
            .map(|lane| lane.map(|v| v.len()))
    })
    .await
    .ok()?
    .ok()??;
    let Some(row) = rows.get(n) else {
        return Some(Progress::Pending);
    };
    if n + 1 != row.turn as usize || rows.first()?.turn != 1 {
        return None;
    }
    let mut selected = None;
    for r in rows.first().filter(|_| n != 0).into_iter().chain([row]) {
        let meta =
            metadata(json!({"session_id":sid,"exchange_id":r.exchange_id,"metadata_only":true,"terminal_status":true}))
                .await?;
        if meta["action"] == "suppress" {
            return Some(Progress::Done);
        }
        outcome(&meta)?;
        if meta["session_id"] != sid
            || meta["exchange_id"] != r.exchange_id
            || meta["turn"] != r.turn
        {
            return None;
        }
        let started = meta["started_at_secs"].as_u64()?;
        if started <= w.policy.since {
            return Some(Progress::Done);
        }
        if started > DaemonState::now_secs() {
            return None;
        }
        selected = Some(meta);
    }
    let selected = selected?;
    // Do not select private text, lease a helper, or reserve fuel in the
    // second lane. An eligible call starts over with fresh consent and inputs.
    if local_only && outcome(&selected)? == Outcome::Completed {
        return Some(Progress::Deferred);
    }
    let grant = digest::request(
        &json!({"session_id":sid,"exchange_id":row.exchange_id,"source_revision":selected["source_revision"],
        "context":"session_chapter_summaries","retain":"local_summaries","vendors":["claude"],"max_microfuel":w.policy.per_turn_microfuel}),
    )?;
    let approval = Approval {
        job: w.clone(),
        binding,
        session: sid,
    };
    match crate::mission_shadow::generate(state, db, approval, grant, selected).await {
        Ok(()) if n + 1 < rows.len() => Some(Progress::Next),
        Ok(()) => Some(Progress::CaughtUp),
        Err("budget" | "capacity") => Some(Progress::Capacity),
        Err("source" | "predecessor") => None,
        Err(_) => Some(Progress::Done),
    }
}

async fn finish(db: &VaporStore, work: Work, progress: Progress) {
    let now = DaemonState::now_secs();
    let store = db.clone();
    let _ = crate::blocking::run(move || store.finish_summary(&work, progress, now)).await;
}

pub(crate) async fn worker(state: DaemonState) {
    let Ok(db) = state.vapor_store() else { return };
    let mut head = state.event_log().follow();
    // Hold at most one helper and one local read. Keep only queue references
    // for other calls so a slow helper cannot trigger repeated source reads.
    const MAX_DEFERRED: usize = 16;
    let mut calls = tokio::task::JoinSet::new();
    let mut active = String::new();
    let mut deferred = Vec::new();
    loop {
        if deferred.len() == MAX_DEFERRED {
            let _ = calls.join_next().await;
        } else {
            let _ = calls.try_join_next();
        }
        if calls.is_empty() {
            active.clear();
            for job in deferred.drain(..) {
                finish(&db, job, Progress::Deferred).await;
            }
        }
        let store = db.clone();
        let host = state.host_id().0.clone();
        let skip = active.clone();
        let next = crate::blocking::run(move || {
            store.next_summary_except(&host, DaemonState::now_secs(), &skip)
        })
        .await;
        if let Ok(Ok(Some(work))) = next {
            if calls.is_empty() {
                active.clone_from(&work.record);
                let (state, db) = (state.clone(), db.clone());
                calls.spawn(async move {
                    let progress = advance(&state, &db, &work, false)
                        .await
                        .unwrap_or(Progress::Pending);
                    finish(&db, work, progress).await;
                });
            } else {
                match advance(&state, &db, &work, true)
                    .await
                    .unwrap_or(Progress::Pending)
                {
                    Progress::Deferred => deferred.push(work),
                    progress => finish(&db, work, progress).await,
                }
            }
            continue;
        }
        tokio::select! {
            _=calls.join_next(), if !calls.is_empty()=>{}
            update=head.changed()=>if update.is_err(){break},
            _=tokio::time::sleep(Duration::from_secs(2))=>{}
        }
    }
}

#[test]
fn unfinished_private_or_inconsistent_metadata_cannot_enroll_a_turn() {
    let mut row = json!({"action":"terminal", "status":"Interrupted"});
    assert!(matches!(outcome(&row), Some(Outcome::Local(s)) if s.contains("interrupted")));
    row["status"] = json!("Failed");
    assert!(matches!(outcome(&row), Some(Outcome::Local(s)) if s.contains("failed")));
    row["status"] = json!("Completed");
    assert_eq!(outcome(&row), None);
    row["action"] = json!("oversized");
    assert_eq!(outcome(&row), Some(Outcome::Local(OVERSIZED_TURN)));
    row["segments"] = json!([]);
    assert_eq!(outcome(&row), None);
    row.as_object_mut().unwrap().remove("segments");
    row["action"] = json!("ready");
    assert_eq!(outcome(&row), Some(Outcome::Completed));
    row["segments"] = json!([]);
    assert_eq!(outcome(&row), None);
    for state in ["Failed", "Interrupted", "Working", "Unknown"] {
        assert_eq!(outcome(&json!({"action":"ready","status":state})), None);
        assert_eq!(outcome(&json!({"action":"oversized","status":state})), None);
    }
    assert_eq!(
        outcome(&json!({"action":"suppress","status":"Failed"})),
        None
    );
}
