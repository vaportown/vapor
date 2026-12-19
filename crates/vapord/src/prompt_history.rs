// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::{
    events_v2::Guard,
    http::{Peer, PrivateJson},
    state::DaemonState,
};
use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use vapor_search::{
    SearchIndex,
    history::{self, Page},
};

#[path = "chapter_reads.rs"]
pub(crate) mod chapter_reads;
#[path = "chapter_history.rs"]
mod chapters;
pub(crate) use chapters::titles::PaneTitles;
pub(crate) use chapters::{MissionCompletion, mission_completion};
#[path = "summary_policy.rs"]
pub(crate) mod summary_policy;

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .merge(summary_policy::routes())
        .route("/v1/history/prompts", get(read))
        .route("/v1/history/chapters", get(chapters::read))
        .route("/v1/history/turn", get(chapters::media::turn))
        .route("/v1/history/attachment", get(chapters::media::attachment))
        .route("/v1/history/session-summaries", post(chapters::summaries))
        .route("/v1/history/apply", post(apply))
        .route("/v1/history/plan", post(plan))
        .route("/v1/history/embed", post(embed_next))
        .route("/v1/history/forget", post(forget))
        .layer(DefaultBodyLimit::max(5 * 1024 * 1024))
}

pub(crate) type Origin = Option<Extension<ConnectInfo<Peer>>>;

/// Do not trust a caller-supplied PID, including when a remote registration
/// is permitted. Only the wrapper that owns this local socket can contribute.
pub(crate) async fn registration(
    state: &DaemonState,
    task: &vapor_proto::TaskRecord,
    peer: Origin,
) {
    let Some(pid) = task.pid.filter(|pid| *pid > 0) else {
        return;
    };
    let Some(Extension(ConnectInfo(peer))) = peer else {
        return;
    };
    if task.host_id.as_ref() != Some(state.host_id())
        || task
            .session_id
            .as_ref()
            .is_none_or(|w| w.0.starts_with("mission-"))
    {
        return;
    }
    let Some(native) = task
        .facets
        .get(vapor_proto::NATIVE_SESSION_FACET)
        .and_then(|v| v["id"].as_str())
    else {
        return;
    };
    let Some(sid) = vapor_app_core::presenter::trail_session_id(task.provider.as_str(), native)
    else {
        return;
    };
    let state = state.clone();
    let task = task.clone();
    let _ = crate::blocking::run(move || {
        let owner = match peer {
            Peer::Process(a) => a == pid,
            Peer::Tcp { server, client } => {
                vapor_os::peer::owns_loopback_connection(pid, client, server)
            }
            Peer::Unknown => false,
        };
        if owner
            && let Some(birth) = vapor_os::peer::process_birth(pid)
            && let Ok(db) = state.vapor_store()
        {
            let _ = db.remember_chapter_source(&state.host_id().0, &task, &birth, &sid);
        }
    })
    .await;
}

fn refusal(
    state: &DaemonState,
    guard: &Guard,
    headers: &HeaderMap,
    peer: Origin,
) -> Option<Response> {
    crate::http::local_person_refusal(state, guard, headers, peer.map(|p| p.0.0))
}

async fn read(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Origin,
    headers: HeaderMap,
    Query(mut query): Query<history::Query>,
) -> Response {
    if let Some(response) = refusal(&state, &guard, &headers, peer) {
        return response;
    }
    if query.validate().is_err() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let empty = || {
        if query.cursor.is_some() {
            StatusCode::BAD_REQUEST.into_response()
        } else {
            ([(header::CACHE_CONTROL, "no-store")], Json(Page::default())).into_response()
        }
    };
    let Some(path) = state.database_path().map(|p| history::path(&p)) else {
        return empty();
    };
    match path.try_exists() {
        Ok(false) => return empty(),
        Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        Ok(true) => {}
    }
    let host = state.host_id().0.clone();
    query.q = match state.checked_name_text(history::scrub(&query.q)).await {
        Ok(q) => q,
        Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
    };
    // spec[impl search.vector.optional]
    let mut embedding = None;
    if query.hybrid && !query.q.trim().is_empty() {
        let probe_path = path.clone();
        let probe_host = host.clone();
        let probe = history::Query {
            q: String::new(),
            project: query.project.clone(),
            after: query.after,
            before: query.before,
            ..Default::default()
        };
        let ready = crate::blocking::run(move || {
            Ok::<bool, vapor_search::SearchError>(
                vapor_os::embedding_power::may_query()
                    && SearchIndex::open_history(&probe_path, false)?
                        .history_vectors_ready(&probe_host, &probe)?,
            )
        })
        .await;
        if matches!(ready, Ok(Ok(true))) {
            embedding = crate::workspace_http::embed_texts(
                &state,
                std::slice::from_ref(&query.q),
                "query",
                true,
            )
            .await
            .and_then(|v| v.into_iter().next());
        }
    }
    let page = crate::blocking::run(move || {
        SearchIndex::open_history(&path, false)?.history_page_with_vector(
            &host,
            &query,
            embedding.as_ref().map(|(v, b)| vapor_search::QueryVector {
                model: history::vectors::GENERATION,
                int8: v,
                bits: b,
            }),
        )
    })
    .await;
    match page {
        Ok(Ok(mut page)) => {
            // A protected value may have been registered after these rows were written.
            if state.connections_on() {
                for item in &mut page.items {
                    let Ok(checked) = state
                        .checked_name_text(std::mem::take(&mut item.excerpt))
                        .await
                    else {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    };
                    item.excerpt = checked;
                    if let Some(project) = &mut item.project {
                        let Ok(checked) = state.checked_name_text(std::mem::take(project)).await
                        else {
                            return StatusCode::SERVICE_UNAVAILABLE.into_response();
                        };
                        *project = checked;
                    }
                }
                for project in &mut page.projects {
                    let Ok(checked) = state.checked_name_text(std::mem::take(project)).await else {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    };
                    *project = checked;
                }
            }
            ([(header::CACHE_CONTROL, "no-store")], Json(page)).into_response()
        }
        Ok(Err(vapor_search::SearchError::Invalid(_))) => StatusCode::BAD_REQUEST.into_response(),
        _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn apply(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Origin,
    headers: HeaderMap,
    PrivateJson(batch): PrivateJson<history::Batch>,
) -> Response {
    if let Some(response) = refusal(&state, &guard, &headers, peer) {
        return response;
    }
    process(&state, batch, true).await
}

async fn plan(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Origin,
    headers: HeaderMap,
    PrivateJson(batch): PrivateJson<history::Batch>,
) -> Response {
    if let Some(response) = refusal(&state, &guard, &headers, peer) {
        return response;
    }
    process(&state, batch, false).await
}

async fn process(state: &DaemonState, mut batch: history::Batch, persist: bool) -> Response {
    if !history::valid_session(&batch.session_id) || batch.changes.len() > history::MAX_DOCS {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let texts = batch
        .changes
        .iter_mut()
        .filter_map(|c| match c {
            history::Change::Upsert { text, .. } => Some(text),
            _ => None,
        })
        .chain(batch.project.iter_mut());
    for text in texts {
        if text.len() > history::MAX_TEXT {
            return StatusCode::BAD_REQUEST.into_response();
        }
        *text = match state.checked_name_text(std::mem::take(text)).await {
            Ok(value) => value,
            Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        };
    }
    let path = state.database_path().map(|p| history::path(&p));
    let host = state.host_id().0.clone();
    let withdrawal = if persist
        && batch
            .changes
            .iter()
            .any(|c| matches!(c, history::Change::Suppress { .. }))
    {
        let Ok(db) = state.vapor_store() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        Some((db, batch.session_id.clone()))
    } else {
        None
    };
    let withdrawing = withdrawal.is_some();
    let result = crate::blocking::run(move || {
        if persist {
            let path = path.ok_or_else(|| {
                vapor_search::SearchError::Index("History storage unavailable".into())
            })?;
            let index = SearchIndex::open_history(&path, true)?;
            if let Some((db, sid)) = withdrawal {
                // Preview validates the entire typed batch, including contradictory
                // actions. The durable bar is written before any destructive change.
                index.history_plan(&host, batch.clone())?;
                db.exclude_summary_scope(&sid)
                    .map_err(vapor_search::SearchError::Store)?;
            }
            index.history_apply(&host, batch)
        } else if let Some(path) = path
            && path.try_exists().map_err(|_| {
                vapor_search::SearchError::Index("History storage unavailable".into())
            })?
        {
            SearchIndex::open_history(&path, false)?.history_plan(&host, batch)
        } else {
            SearchIndex::open_in_memory()?.history_plan(&host, batch)
        }
    })
    .await;
    if withdrawing {
        state.pane_titles_changed();
    }
    match result {
        Ok(Ok(changed)) => Json(json!({"changed":changed})).into_response(),
        Ok(Err(vapor_search::SearchError::Invalid(_))) => StatusCode::BAD_REQUEST.into_response(),
        _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Forget {
    session_id: String,
}

async fn forget(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Origin,
    headers: HeaderMap,
    PrivateJson(req): PrivateJson<Forget>,
) -> Response {
    if let Some(response) = refusal(&state, &guard, &headers, peer) {
        return response;
    }
    if !history::valid_session(&req.session_id) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Some(path) = state.database_path().map(|p| history::path(&p)) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let host = state.host_id().0.clone();
    let Ok(db) = state.vapor_store() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let result = crate::blocking::run(move || {
        db.exclude_summary_scope(&req.session_id).map_err(|_| {
            vapor_search::SearchError::Store("cannot withdraw summary consent".into())
        })?;
        SearchIndex::open_history(&path, true)?.history_forget(&host, &req.session_id)
    })
    .await;
    state.pane_titles_changed();
    match result {
        Ok(Ok(removed)) => Json(json!({"removed":removed})).into_response(),
        _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}
async fn embed_next(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Origin,
    headers: HeaderMap,
) -> Response {
    if let Some(response) = refusal(&state, &guard, &headers, peer) {
        return response;
    }
    static INFERENCE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let Ok(_permit) = INFERENCE.try_acquire() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let Some(path) = state.database_path().map(|p| history::path(&p)) else {
        return Json(json!({"status":"no_index","embedded":0})).into_response();
    };
    let host = state.host_id().0.clone();
    let (candidate_path, candidate_host) = (path.clone(), host.clone());
    let pending = crate::blocking::run(move || {
        if !candidate_path
            .try_exists()
            .map_err(|_| vapor_search::SearchError::Index("Prompt history unavailable".into()))?
        {
            return Ok(None);
        }
        SearchIndex::open_history(&candidate_path, false)?
            .pending_history_passages(&candidate_host)
            .map(Some)
    })
    .await;
    let Ok(Ok(passages)) = pending else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Some(passages) = passages else {
        return Json(json!({"status":"no_index","embedded":0})).into_response();
    };
    if passages.is_empty() {
        return Json(json!({"status":"current","examined":0,"embedded":0})).into_response();
    }
    let ready = crate::blocking::run(vapor_os::embedding_power::may_backfill)
        .await
        .unwrap_or(false);
    if !ready {
        return Json(json!({"status":"deferred_power","embedded":0})).into_response();
    }
    let mut texts = Vec::with_capacity(passages.len());
    for passage in &passages {
        let Ok(checked) = state.checked_name_text(passage.text.clone()).await else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        texts.push(checked);
    }
    // spec[impl search.vector.out-of-daemon]
    let Some(vectors) = crate::workspace_http::embed_texts(&state, &texts, "document", true).await
    else {
        return Json(json!({"status":"model_unavailable","examined":texts.len(),"embedded":0}))
            .into_response();
    };
    match crate::blocking::run(move || {
        SearchIndex::open_history(&path, false)?.write_history_vectors(&host, &passages, &vectors)
    })
    .await
    {
        Ok(Ok(written)) => {
            Json(json!({"status":"ready","examined":texts.len(),"embedded":written}))
                .into_response()
        }
        _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    use vapor_core::RoutingPolicy;

    #[tokio::test]
    async fn connections_can_refuse_one_field_in_a_small_history_request() {
        let dir = tempfile::tempdir().unwrap();
        let state = DaemonState::new(
            RoutingPolicy::default(),
            Some(dir.path().join("pool.json")),
            None,
        );
        let index = history::path(&state.database_path().unwrap());
        for text in ["a".repeat(65_536), "\"".repeat(42_000)] {
            let batch: history::Batch = serde_json::from_value(json!({
                "session_id":"claude:000000000000000000000001",
                "project":"fixture",
                "changes":[{"action":"upsert","kind":"prompt",
                    "exchange_id":"e_000000000000000000000002","started_at_secs":8,"text":text}]
            }))
            .unwrap();
            state.set_connections(false);
            assert_eq!(
                process(&state, batch.clone(), false).await.status(),
                StatusCode::OK
            );
            state.set_connections(true);
            for persist in [false, true] {
                assert_eq!(
                    process(&state, batch.clone(), persist).await.status(),
                    StatusCode::SERVICE_UNAVAILABLE
                );
            }
            assert_eq!(state.connection_store_opened(), 0);
            assert!(!index.exists());
        }
    }

    // spec[verify summary.turn.automatic] spec[verify helper.vendor-setting]
    #[tokio::test]
    async fn summary_check_is_confined_to_the_calling_live_session() {
        use vapor_proto::{AccountId, AdoptSessionRequest, ProviderKind, SessionId};
        const CHECK: &str = "/v1/history/auto-summaries/check";

        let home = tempfile::tempdir().unwrap();
        let state =
            DaemonState::new(Default::default(), None, None).with_home_dir(home.path().to_owned());
        state.set_local_token("person-fixture".into());
        let app = crate::http::router(state.clone());
        let request = |path: &str, caller: &str| {
            let req = Request::builder()
                .uri(path)
                .header("authorization", format!("Bearer {caller}"))
                .body(Body::empty())
                .unwrap();
            app.clone().oneshot(req)
        };
        let (wrapper, session) = state.tokens().issue("my-session", "wake").unwrap().unwrap();
        for token in ["person-fixture", &wrapper, &session] {
            assert_eq!(
                request(CHECK, token).await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
        }
        let mut task = state
            .adopt_session(AdoptSessionRequest {
                pid: 0,
                host_id: Some(state.host_id().clone()),
                session_id: SessionId("my-session".into()),
                account_id: AccountId("codex:fixture".into()),
                provider: ProviderKind::Codex,
                cwd: home.path().display().to_string(),
                rex_session: None,
                rex_block: None,
                native_session_id: None,
            })
            .await
            .unwrap();
        let db = state.vapor_store().unwrap();
        for (n, (source, expected)) in [
            ("off", "off"),
            ("claude", "outside_scope"),
            ("all", "enabled"),
        ]
        .into_iter()
        .enumerate()
        {
            if n > 0 {
                db.set_auto_summary(&state.host_id().0, source, 20, 2, n as u64)
                    .unwrap();
            }
            let response = request(CHECK, &session).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()["cache-control"], "no-store");
            let body = axum::body::to_bytes(response.into_body(), 256)
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
                json!({"gate":expected,"last_check":"unknown"})
            );
        }
        for token in ["person-fixture", &wrapper] {
            assert_eq!(
                request(CHECK, token).await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
        }
        for (name, value, status) in [
            (
                "vapor-acting-session",
                "my-session",
                StatusCode::BAD_REQUEST,
            ),
            (
                "authorization",
                "Bearer person-fixture",
                StatusCode::BAD_REQUEST,
            ),
            ("x-example", "ignored", StatusCode::PAYLOAD_TOO_LARGE),
        ] {
            let req = Request::builder()
                .uri(CHECK)
                .header("authorization", format!("Bearer {session}"))
                .header(name, value)
                .body(if name == "x-example" {
                    Body::from("other")
                } else {
                    Body::empty()
                })
                .unwrap();
            assert_eq!(app.clone().oneshot(req).await.unwrap().status(), status);
        }
        let missing = Request::builder().uri(CHECK).body(Body::empty()).unwrap();
        assert!(
            !app.clone()
                .oneshot(missing)
                .await
                .unwrap()
                .status()
                .is_success()
        );
        assert_eq!(
            db.auto_summary_status(&state.host_id().0, 5)
                .unwrap()
                .used_microfuel,
            0
        );
        assert_eq!(
            request(
                "/v1/history/auto-summaries/check?session_id=other",
                &session
            )
            .await
            .unwrap()
            .status(),
            StatusCode::BAD_REQUEST
        );
        for path in [
            "/v1/history/auto-summaries",
            "/v1/history/auto-summaries/models",
            "/v1/history/prompts",
        ] {
            assert_eq!(
                request(path, &session).await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
        }
        task.state = vapor_proto::TaskState::Exited;
        state.hold_tasks().upsert(task);
        assert_eq!(
            request(CHECK, &session).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn planning_and_writes_use_the_same_person_boundary_and_forget_survives_reimport() {
        let dir = tempfile::tempdir().unwrap();
        let state = DaemonState::new(
            RoutingPolicy::default(),
            Some(dir.path().join("pool.json")),
            None,
        )
        .with_home_dir(dir.path().to_owned());
        state.set_local_token("owner-fixture".into());
        let session = "claude:000000000000000000000001";
        let body = json!({"session_id":session,"project":"fixture","changes":[
          {"action":"upsert","kind":"prompt","exchange_id":"e_000000000000000000000002","started_at_secs":8,"text":"searchable test phrase"}]});
        let app = crate::http::router(state.clone());
        let token = state
            .tokens()
            .issue("wrapped-fixture", "wake")
            .unwrap()
            .unwrap()
            .1;
        let send = |route: &'static str, token: &str, body: serde_json::Value| {
            let req = Request::builder()
                .method("POST")
                .uri(route)
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(body.to_string()))
                .unwrap();
            app.clone().oneshot(req)
        };
        let target = history::path(&state.database_path().unwrap());
        // spec[verify helper.vendor-setting]
        for (caller, expected) in [
            (&*token, StatusCode::FORBIDDEN),
            ("owner-fixture", StatusCode::OK),
        ] {
            for path in ["/v1/history/auto-summaries/models", "/v1/routing/review"] {
                let req = Request::builder()
                    .uri(path)
                    .header("authorization", format!("Bearer {caller}"))
                    .body(Body::empty())
                    .unwrap();
                assert_eq!(
                    app.clone().oneshot(req).await.unwrap().status(),
                    expected,
                    "{path}"
                );
            }
        }
        // spec[verify routing.config.conditional-write+2]
        let defaults = vapor_core::mission_routing::MissionRoutingPreferences::default();
        let mut chosen = defaults.clone();
        chosen.routine.reverse();
        let change = json!({"host":state.host_id(),"expected":defaults,"preferences":chosen});
        let route = "/v1/routing/review";
        assert_eq!(
            send(route, &token, change.clone()).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            send(route, "owner-fixture", change.clone())
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            send(route, "owner-fixture", change).await.unwrap().status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            vapor_providers::mission_routing::load_preferences(&state.effective_home_dir())
                .unwrap(),
            chosen
        );
        let select = "/v1/history/auto-summaries/selection";
        let disable = json!({"action":"off", "host_id":"other", "revision":0});
        assert_eq!(
            send(select, &token, disable.clone())
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            send(select, "owner-fixture", disable)
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        let change = json!({"action":"on","source":"claude","daily_fuel":20,"turn_fuel":2});
        assert_eq!(
            send("/v1/history/auto-summaries", &token, change.clone())
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            send("/v1/history/auto-summaries", "owner-fixture", change)
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            send(
                "/v1/history/auto-summaries",
                "owner-fixture",
                json!({"action":"off"})
            )
            .await
            .unwrap()
            .status(),
            StatusCode::OK
        );
        let reply = send("/v1/history/embed", "owner-fixture", json!({}))
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(reply.into_body(), 1024).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["status"],
            "no_index"
        );
        assert_eq!(
            send("/v1/history/apply", &token, body.clone())
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            send("/v1/history/plan", "owner-fixture", body.clone())
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert!(!target.exists());
        assert_eq!(
            send("/v1/history/apply", "owner-fixture", body.clone())
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        let index = SearchIndex::open_history(&target, false).unwrap();
        assert_eq!(
            index
                .history_page(&state.host_id().0, &history::Query::default())
                .unwrap()
                .items
                .len(),
            1
        );
        let forget = json!({"session_id":session});
        assert_eq!(
            send("/v1/history/forget", &token, forget.clone())
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            send("/v1/history/forget", "owner-fixture", forget)
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            send("/v1/history/apply", "owner-fixture", body)
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert!(
            index
                .history_page(&state.host_id().0, &history::Query::default())
                .unwrap()
                .items
                .is_empty()
        );
    }

    // spec[verify naming.compat.features]
    #[tokio::test]
    async fn hook_capability_and_history_are_advertised_on_the_local_transport_only() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        for (router, expected) in [
            (crate::http::router(state.clone()), true),
            (crate::http::relay_router(state.clone()), false),
            (
                axum::Router::new()
                    .nest(
                        "/v2",
                        crate::events_v2::routes(
                            state.clone(),
                            crate::events_v2::HostRule::Remote,
                            None,
                        ),
                    )
                    .with_state(state.clone()),
                false,
            ),
        ] {
            let reply = router
                .oneshot(
                    Request::builder()
                        .uri("/v2/meta")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(reply.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(reply.into_body(), 65536)
                .await
                .unwrap();
            let meta: vapor_events::Meta = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(
                meta.has_feature(vapor_proto::search::HISTORY_HYBRID_FEATURE),
                expected
            );
            assert_eq!(meta.has_feature(vapor_proto::chapters::FEATURE), expected);
            assert_eq!(
                meta.has_feature(vapor_proto::chapters::TIMELINE_FEATURE),
                expected
            );
            assert_eq!(meta.has_feature("history-session-summaries-v1"), expected);
            assert_eq!(meta.has_feature("history-session-summaries-v2"), expected);
            assert_eq!(meta.has_feature("history-reply-excerpt-v1"), expected);
            assert_eq!(meta.has_feature("history-turn-original-v1"), expected);
            assert_eq!(meta.has_feature("history-auto-summaries-v1"), expected);
            assert_eq!(meta.has_feature("history-auto-summaries-v2"), expected);
            assert_eq!(meta.has_feature("routing-review-v1"), expected);
            assert_eq!(meta.has_feature(vapor_proto::rex_grid::FEATURE), expected);
            assert_eq!(meta.has_feature("notes-v1"), expected);
            assert_eq!(meta.has_feature("notes-library-v1"), expected);
            assert_eq!(
                meta.has_feature(vapor_proto::session_approval::FEATURE),
                expected
            );
            assert_eq!(
                meta.features.iter().any(|feature| {
                    feature.name == vapor_proto::session_approval::FEATURE
                        && feature
                            .levels
                            .iter()
                            .any(|level| level == "launch-choice-v1")
                }),
                expected
            );
            assert_eq!(
                meta.features.iter().any(|feature| {
                    feature.name == vapor_proto::session_approval::FEATURE
                        && feature.levels.iter().any(|level| level == "native-hook-v1")
                }),
                expected
            );
            assert!(!meta.has_feature("rename"));
            assert_eq!(
                meta.has_feature(vapor_proto::chapters::COMPLETION_FEATURE),
                expected
            );
        }
    }

    #[tokio::test]
    async fn only_authenticated_person_on_local_transport_can_read_prompt_history() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        state.set_local_token("local-test".into());
        let (wrapper, session) = state
            .tokens()
            .issue("history-fixture", "wake")
            .unwrap()
            .unwrap();
        let local = crate::http::router(state.clone());
        for (app, token, status) in [
            (local.clone(), "", StatusCode::UNAUTHORIZED),
            (local.clone(), wrapper.as_str(), StatusCode::FORBIDDEN),
            (local.clone(), session.as_str(), StatusCode::FORBIDDEN),
            (
                crate::http::relay_router(state.clone()),
                "local-test",
                StatusCode::NOT_FOUND,
            ),
            (local, "local-test", StatusCode::OK),
        ] {
            let mut req = Request::builder().uri("/v1/history/prompts");
            if !token.is_empty() {
                req = req.header("authorization", format!("Bearer {token}"));
            }
            let response = app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(response.status(), status);
            if status == StatusCode::OK {
                assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            }
        }
    }
}
