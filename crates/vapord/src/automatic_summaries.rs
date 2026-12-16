// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A local, person-controlled consumer of the host's public session events.
use super::{DaemonState, Guard, Origin, admitted, chapters, indexed, metadata, refusal};
use axum::{
    Extension, Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use vapor_proto::chapters::ChapterQuery;
use vapor_search::{SearchIndex, history};
use vapor_store::{
    VaporStore,
    mission_effects::{
        automatic::{Approval, Work},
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
    Json(change): Json<Change>,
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
    };
    matches!(chapters::binding(state,&q).await,Ok(Some((row,sid))) if row==approval.binding && sid==approval.session)
        && admitted(state, &approval.session).await == Ok(true)
}

enum Progress {
    Next,
    Done,
    Pending,
    Capacity,
}

// Read only metadata until both the *first* and the selected turn prove
// eligibility. A late index update cannot enroll a pre-existing conversation.
async fn advance(state: &DaemonState, db: &VaporStore, w: &Work) -> Option<Progress> {
    let q = ChapterQuery {
        host_id: w.host.clone(),
        task_id: w.record.clone(),
        session_id: None,
        expand: None,
        completion_only: false,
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
            metadata(json!({"session_id":sid,"exchange_id":r.exchange_id,"metadata_only":true}))
                .await?;
        if meta["action"] == "suppress" {
            return Some(Progress::Done);
        }
        if meta["action"] != "ready"
            || meta["session_id"] != sid
            || meta["exchange_id"] != r.exchange_id
            || meta["turn"] != r.turn
            || meta["status"] != "Completed"
            || meta.get("segments").is_some()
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
    let grant = digest::request(
        &json!({"session_id":sid,"exchange_id":row.exchange_id,"source_revision":selected?["source_revision"],
        "context":"session_chapter_summaries","retain":"local_summaries","vendors":["claude"],"max_microfuel":w.policy.per_turn_microfuel}),
    )?;
    let approval = Approval {
        job: w.clone(),
        binding,
        session: sid,
    };
    match crate::mission_shadow::generate(state, db, approval, grant).await {
        Ok(()) if n + 1 < rows.len() => Some(Progress::Next),
        Ok(()) => Some(Progress::Pending),
        Err("budget" | "capacity") => Some(Progress::Capacity),
        Err("source" | "predecessor") => None,
        Err(_) => Some(Progress::Done),
    }
}

pub(crate) async fn worker(state: DaemonState) {
    let Ok(db) = state.vapor_store() else { return };
    let mut head = state.event_log().follow();
    loop {
        let store = db.clone();
        let host = state.host_id().0.clone();
        let next =
            crate::blocking::run(move || store.next_summary(&host, DaemonState::now_secs())).await;
        if let Ok(Ok(Some(work))) = next {
            let progress = advance(&state, &db, &work)
                .await
                .unwrap_or(Progress::Pending);
            let now = DaemonState::now_secs();
            let retry = match progress {
                Progress::Next => Some(now),
                Progress::Capacity => Some(now + 60),
                Progress::Pending if work.attempts < 5 => Some(now + (2 << work.attempts)),
                _ => None,
            };
            let store = db.clone();
            let _ = crate::blocking::run(move || store.finish_summary(&work, retry)).await;
            continue;
        }
        tokio::select! {
            update=head.changed()=>if update.is_err(){break},
            _=tokio::time::sleep(Duration::from_secs(2))=>{}
        }
    }
}
