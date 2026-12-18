// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! These observation grants can never spend. Generation requires separate consent.
#[path = "automatic_summaries.rs"]
pub(crate) mod automatic;
use super::{Origin, chapters, refusal};
use crate::{events_v2::Guard, http::PrivateJson, state::DaemonState, trail::revisions::pipe};
use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use vapor_proto::chapters::ChapterQuery;
use vapor_search::{SearchIndex, history};
use vapor_store::{
    VaporStore,
    mission_effects::summary_policy::{Checkpoint, Grant, Intent, Pending},
};

pub(super) fn routes() -> Router<DaemonState> {
    Router::new()
        .merge(automatic::routes())
        .route("/v1/history/summary-grants", post(create))
        .route(
            "/v1/history/summary-grants/{id}",
            get(status).delete(revoke),
        )
}

async fn source_for(state: &DaemonState, g: &Grant) -> Result<Option<String>, ()> {
    if state.host_id().0 != g.host_id {
        return Ok(None);
    }
    let q = ChapterQuery {
        host_id: g.host_id.clone(),
        task_id: g.record_id.clone(),
        session_id: Some(g.wrapper_id.clone()),
        expand: None,
        completion_only: false,
        timeline: None,
        earlier: None,
    };
    // A temporarily unreadable history binding cannot prove a withdrawal.
    let (row, sid) = chapters::binding(state, &q).await?.ok_or(())?;
    Ok((row.wrapper.as_deref() == Some(&g.wrapper_id)).then_some(sid))
}
async fn admitted(state: &DaemonState, sid: &str) -> Result<bool, ()> {
    let path = state.database_path().map(|p| history::path(&p)).ok_or(())?;
    let host = state.host_id().0.clone();
    let sid = sid.to_owned();
    crate::blocking::run(move || {
        SearchIndex::open_history(&path, true)?.history_session_has_exclusions(&host, &sid)
    })
    .await
    .map_err(|_| ())?
    .map(|excluded| !excluded)
    .map_err(|_| ())
}
async fn scope(state: &DaemonState, g: &Grant, sid: &str) -> Result<bool, ()> {
    Ok(source_for(state, g).await?.as_deref() == Some(sid) && admitted(state, sid).await?)
}
#[derive(Deserialize)]
struct Row {
    turn: u32,
    exchange_id: String,
}
#[derive(Deserialize)]
struct Chapter {
    first_turn: u32,
    last_turn: u32,
    turns: Option<Vec<Row>>,
}
#[derive(Deserialize)]
struct Activity {
    source: String,
    chapters: Vec<Chapter>,
}
async fn indexed(sid: &str, expand: bool) -> Option<Activity> {
    let mut cmd = tokio::process::Command::new(crate::trail::executable()?);
    cmd.args(["chapters", "--from-session", sid]);
    if expand {
        cmd.args(["--expand", "1"]);
    }
    let report: Activity = serde_json::from_slice(&pipe(cmd, None, 4 * 1024 * 1024).await?).ok()?;
    (report.source == "indexed_activity"
        && report.chapters.len() <= 1
        && report
            .chapters
            .first()
            .is_none_or(|c| c.first_turn == 1 && c.last_turn <= 8192))
    .then_some(report)
}
async fn create(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Origin,
    headers: HeaderMap,
    PrivateJson(grant): PrivateJson<Grant>,
) -> Response {
    if let Some(r) = refusal(&state, &guard, &headers, peer) {
        return r;
    }
    let now = DaemonState::now_secs();
    if !grant.valid(now) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok(Some(sid)) = source_for(&state, &grant).await else {
        return StatusCode::CONFLICT.into_response();
    };
    if admitted(&state, &sid).await != Ok(true) {
        return StatusCode::CONFLICT.into_response();
    }
    let Some(report) = indexed(&sid, false).await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let after_turn = report.chapters.first().map_or(0, |c| c.last_turn);
    if scope(&state, &grant, &sid).await != Ok(true) {
        return StatusCode::CONFLICT.into_response();
    }
    let Ok(db) = state.vapor_store() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let result = crate::blocking::run(move || {
        db.grant_summary_policy(&grant, &sid, after_turn, DaemonState::now_secs())
    })
    .await;
    match result {
        Ok(Ok(true)) => Json(json!({"state":"awaiting_qualification"})).into_response(),
        Ok(Ok(false)) => StatusCode::CONFLICT.into_response(),
        _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}
async fn status(
    State(s): State<DaemonState>,
    Extension(g): Extension<Arc<Guard>>,
    p: Origin,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    read(s, g, p, h, id, false).await
}
async fn revoke(
    State(s): State<DaemonState>,
    Extension(g): Extension<Arc<Guard>>,
    p: Origin,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    read(s, g, p, h, id, true).await
}
async fn read(
    s: DaemonState,
    g: Arc<Guard>,
    p: Origin,
    h: HeaderMap,
    id: String,
    revoke: bool,
) -> Response {
    if let Some(r) = refusal(&s, &g, &h, p) {
        return r;
    }
    let Ok(db) = s.vapor_store() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    if !revoke {
        let lookup = db.clone();
        let key = id.clone();
        match crate::blocking::run(move || lookup.summary_policy_source(&key)).await {
            Ok(Ok(Some(sid))) => match admitted(&s, &sid).await {
                Ok(false) => {
                    let repair = db.clone();
                    if !matches!(
                        crate::blocking::run(move || repair.exclude_summary_scope(&sid)).await,
                        Ok(Ok(()))
                    ) {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                }
                Ok(true) => {}
                Err(()) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
            },
            Ok(Ok(None)) => return StatusCode::NOT_FOUND.into_response(),
            _ => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        }
    }
    match crate::blocking::run(move || {
        db.summary_policy_status(&id, revoke, DaemonState::now_secs())
    })
    .await
    {
        Ok(Ok(Some(s))) => {
            ([(axum::http::header::CACHE_CONTROL, "no-store")], Json(s)).into_response()
        }
        Ok(Ok(None)) => StatusCode::NOT_FOUND.into_response(),
        _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}
enum Page {
    More(Checkpoint),
    Complete(Vec<Intent>),
}
pub(crate) const METADATA_BYTES: u64 = 64 * 1024;
async fn metadata(body: Value) -> Option<Value> {
    let mut cmd = tokio::process::Command::new(crate::trail::executable()?);
    cmd.arg("summary-input");
    let body = serde_json::to_vec(&body).ok()?;
    serde_json::from_slice(&pipe(cmd, Some(&body), METADATA_BYTES).await?).ok()
}
fn layout(rows: &[Row]) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    for row in rows {
        digest.update(row.turn.to_be_bytes());
        digest.update(row.exchange_id.as_bytes());
        digest.update([0]);
    }
    format!("{:x}", digest.finalize())
}
async fn observe(state: &DaemonState, p: &Pending) -> Option<Page> {
    if !scope(state, &p.grant, &p.sid).await.ok()? {
        return Some(Page::Complete(vec![]));
    }
    let report = indexed(&p.sid, false).await?;
    if report
        .chapters
        .first()
        .is_none_or(|c| c.last_turn <= p.after_turn)
    {
        return None;
    }
    let expanded = indexed(&p.sid, true).await?;
    let rows = expanded.chapters.into_iter().next()?.turns?;
    // Snapshot the order of the finite range. Concurrent appends wait for the next
    // wake. A changed prefix starts a fresh scan from the original consent cutoff.
    let mut scan = p
        .checkpoint
        .clone()
        .filter(|saved| {
            rows.get(..saved.end as usize)
                .is_some_and(|range| layout(range) == saved.layout)
        })
        .unwrap_or_else(|| Checkpoint {
            cursor: p.after_turn,
            end: rows.len() as u32,
            layout: layout(&rows),
            accepted: vec![],
        });
    // Read at most eight candidate source records in a worker slot. Old or failed
    // turns advance the scan without consuming the person's actual turn allowance.
    let stop = (scan.cursor + 8).min(scan.end);
    for row in rows.get(scan.cursor as usize..stop as usize)? {
        scan.cursor = row.turn;
        let meta = metadata(
            json!({"session_id":p.sid,"exchange_id":row.exchange_id,"metadata_only":true}),
        )
        .await?;
        if meta["action"] == "suppress" {
            return Some(Page::Complete(vec![]));
        }
        if meta["action"] == "unavailable" && meta["reason"] == "turn_not_completed" {
            continue;
        }
        if meta["action"] != "ready" {
            return None;
        }
        if meta["session_id"] != p.sid
            || meta["exchange_id"] != row.exchange_id
            || meta["status"] != "Completed"
            || meta["turn"] != row.turn
            || meta.get("segments").is_some()
        {
            return None;
        }
        let started_at = meta["started_at_secs"].as_u64()?;
        // Native timestamps have one-second precision. The grant second is ambiguous.
        if started_at <= p.granted_at {
            continue;
        }
        if started_at > DaemonState::now_secs() {
            return None;
        }
        let revision = meta["source_revision"].as_str()?;
        if revision.len() != 64 || !revision.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        scan.accepted.push(Intent {
            turn: row.turn,
            exchange_id: row.exchange_id.clone(),
            source_revision: revision.to_owned(),
            started_at,
        });
        if scan.accepted.len() as u64 == p.grant.max_turns() {
            break;
        }
    }
    if !scope(state, &p.grant, &p.sid).await.ok()? {
        return Some(Page::Complete(vec![]));
    }
    if scan.cursor < scan.end && (scan.accepted.len() as u64) < p.grant.max_turns() {
        return Some(Page::More(scan));
    }
    // Restaged intents may have been read on an earlier page. Verify their exact
    // revision again before publishing this metadata-only projection.
    for intent in &scan.accepted {
        let reply=metadata(json!({"session_id":p.sid,"exchange_id":intent.exchange_id,"expected_revision":intent.source_revision})).await?;
        if reply["action"] != "verified" || reply["revision"] != intent.source_revision {
            return None;
        }
    }
    Some(Page::Complete(scan.accepted))
}
pub(crate) async fn run(state: DaemonState, db: VaporStore, p: Pending) -> Result<bool, String> {
    let page = observe(&state, &p).await;
    crate::blocking::run(move || match page {
        Some(Page::More(c)) => db.continue_summary_scan(&p, &c, DaemonState::now_secs()),
        Some(Page::Complete(rows)) => {
            db.finish_summary_scan(&p, Some(&rows), DaemonState::now_secs())
        }
        None => db.finish_summary_scan(&p, None, DaemonState::now_secs()),
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(true)
}
