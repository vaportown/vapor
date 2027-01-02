// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use crate::{
    events_v2::Guard,
    http::{Peer, PrivateJson},
    state::DaemonState,
};
use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use vapor_search::history;

#[path = "automatic_summaries.rs"]
pub(crate) mod automatic;
#[path = "chapter_reads.rs"]
pub(crate) mod chapter_reads;
#[path = "chapter_history.rs"]
mod chapters;
pub(crate) use chapters::permitted_on_disk;

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .merge(automatic::routes())
        .route("/v1/history/chapters", get(chapters::read))
        .route("/v1/history/session-summaries", post(chapters::summaries))
        .route("/v1/history/forget", post(forget))
}

pub(crate) type Origin = Option<Extension<ConnectInfo<Peer>>>;

#[derive(Deserialize)]
pub(crate) struct Words {
    q: String,
    #[serde(default)]
    project: String,
}

/// What `vapor search` prints: the sessions whose title or summaries match, open and
/// closed, best first. A project is the name of the session's folder.
pub(crate) async fn search(
    State(state): State<DaemonState>,
    Query(Words { q, project }): Query<Words>,
) -> Response {
    if q.trim().is_empty() || q.len() > 512 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let found = crate::blocking::run(move || {
        let (sessions, chapters) = crate::home::sessions::search_project(&state, &q, &project);
        json!({"sessions": sessions, "chapters": chapters})
    })
    .await;
    match found {
        Ok(found) => ([(header::CACHE_CONTROL, "no-store")], Json(found)).into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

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
    if task.uses_connection()
        || task.host_id.as_ref() != Some(state.host_id())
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
    let Some(sid) = crate::trail::trail_session_id(task.provider.as_str(), native) else {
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
            crate::home::sessions::moved(&state, &task.id);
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
    match crate::home::sessions::withdraw(&state, req.session_id, None).await {
        Ok(removed) => Json(json!({"removed":removed})).into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    use vapor_core::RoutingPolicy;
    use vapor_search::SearchIndex;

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
    async fn only_the_person_sets_the_summaries_and_forgets_a_session() {
        let dir = tempfile::tempdir().unwrap();
        let state = DaemonState::new(
            RoutingPolicy::default(),
            Some(dir.path().join("pool.json")),
            None,
        )
        .with_home_dir(dir.path().to_owned());
        state.set_local_token("owner-fixture".into());
        let session = "claude:000000000000000000000001";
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
        for (caller, expected) in [
            (&*token, StatusCode::FORBIDDEN),
            ("owner-fixture", StatusCode::OK),
        ] {
            let req = Request::builder()
                .uri("/v1/history/auto-summaries/models")
                .header("authorization", format!("Bearer {caller}"))
                .body(Body::empty())
                .unwrap();
            assert_eq!(app.clone().oneshot(req).await.unwrap().status(), expected);
        }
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
        let path = history::path(&state.database_path().unwrap());
        let index = SearchIndex::open_history(&path, false).unwrap();
        assert!(
            index
                .history_session_has_exclusions(&state.host_id().0, session)
                .unwrap()
        );
    }

    #[tokio::test]
    async fn hook_capability_and_history_are_advertised_on_the_local_transport_only() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        for (router, expected) in [
            (crate::http::router(state.clone()), true),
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
            for feature in [
                "history-chapters-v1",
                "history-session-timeline-v1",
                "history-turn-completion-v1",
                "history-session-summaries-v1",
                "history-session-summaries-v2",
                "history-reply-excerpt-v1",
                "history-auto-summaries-v1",
                "history-auto-summaries-v2",
            ] {
                assert_eq!(meta.has_feature(feature), expected, "{feature}");
            }
            assert!(!meta.has_feature("history-turn-original-v1"));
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
        }
    }

    #[tokio::test]
    async fn only_the_person_can_read_the_history() {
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
            (local, "local-test", StatusCode::OK),
        ] {
            let mut req = Request::builder().uri("/v1/history/auto-summaries");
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

    #[tokio::test]
    async fn a_running_session_cannot_read_chapters_or_summaries_with_the_persons_token() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None)
            .with_host_id(vapor_proto::HostId("fixture".into()));
        state.set_local_token("local-test".into());
        let pid = std::process::id();
        let session = vapor_proto::SessionId("pane".into());
        state
            .register_wrapper(&session, Some(state.host_id()), pid)
            .await
            .unwrap();
        let app = crate::http::router(state);
        let query = json!({"host_id":"fixture","tasks":[{"task_id":"focus","session_id":"pane"}]});
        for peer in [Peer::Process(pid), Peer::Unknown] {
            let chapters =
                Request::get("/v1/history/chapters?host_id=fixture&task_id=focus&session_id=pane");
            let summaries = Request::post("/v1/history/session-summaries")
                .header(header::CONTENT_TYPE, "application/json");
            for (request, body) in [
                (chapters, Body::empty()),
                (summaries, Body::from(query.to_string())),
            ] {
                let request = request
                    .extension(ConnectInfo(peer))
                    .header(header::AUTHORIZATION, "Bearer local-test")
                    .body(body)
                    .unwrap();
                let response = app.clone().oneshot(request).await.unwrap();
                assert_eq!(response.status(), StatusCode::FORBIDDEN);
            }
        }
    }

    #[tokio::test]
    async fn forgetting_restores_the_first_title_and_keeps_a_later_name_after_restart() {
        use crate::home::sessions;
        use crate::state::rex_panes::NAMED;
        use crate::trail::trail_session_id;

        let dir = tempfile::tempdir().unwrap();
        let pool = dir.path().join("pool.json");
        let daemon = || {
            DaemonState::new(RoutingPolicy::default(), Some(pool.clone()), None)
                .with_host_id(vapor_proto::HostId("fixture".into()))
                .with_home_dir(dir.path().to_owned())
        };
        let state = daemon();
        let native = "11111111-1111-1111-1111-111111111111";
        let session = trail_session_id("claude", native).unwrap();
        let host = &state.host_id().0;
        let path = history::path(&state.database_path().unwrap());
        let index = SearchIndex::open_history(&path, true).unwrap();
        for id in ["open", "renamed", "closed", "named"] {
            let task = serde_json::from_value(json!({
                "id": id, "title": "Original name", "host_id": host, "prompt": "",
                "provider": "claude", "cwd": "", "project": "books", "rex_session": "",
                "state": if id == "closed" { "exited" } else { "working" },
                "headline": "", "created_at_secs": 1, "updated_at_secs": 2,
                "facets": {vapor_proto::NATIVE_SESSION_FACET: {"provider": "claude", "id": native}}
            }))
            .unwrap();
            state.hold_tasks().upsert(task);
        }
        let exchange = |turn: u64| format!("e_{turn:024x}");
        for turn in [1, 2] {
            let source = history::DigestSource {
                session_id: session.clone(),
                exchange_id: exchange(turn),
                source_revision: format!("{turn:064x}"),
                turn,
                previous_exchange_id: (turn > 1).then(|| exchange(turn - 1)),
                member_exchange_ids: vec![exchange(turn)],
                local_status: None,
                started_at_secs: turn,
                project: None,
            };
            let history::DigestState::Ready {
                generation,
                expected_previous_revision,
                ..
            } = index.prepare_digest(host, &source).unwrap()
            else {
                panic!()
            };
            let text = history::DigestText {
                short_turn: "Reviewed the page.".into(),
                chapter: history::ChapterText {
                    title: format!("Zircon chapter {turn}"),
                    summary: "Reviewed both editions.".into(),
                },
                finalized: (turn == 2).then(|| history::ChapterText {
                    title: "Zircon review".into(),
                    summary: "Reviewed the first edition.".into(),
                }),
            };
            index
                .commit_digest(host, &source, generation, expected_previous_revision, text)
                .unwrap();
            for id in ["open", "renamed", "closed"] {
                sessions::summarized(&state, id).await;
                assert_eq!(
                    state.get_task(id).unwrap().title,
                    format!("Zircon chapter {turn}")
                );
            }
        }
        assert!(
            state
                .retitle("renamed", "Zircon chapter 2", "My name".into())
                .await
        );
        let chapter = crate::state::TitleFrom::Chapter {
            source: &session,
            first: 1,
        };
        // A person chose the same words as the chapter while another title was in flight.
        assert!(
            state
                .retitle_from("named", "Original name", "My tab".into(), Some(chapter))
                .await
        );
        state
            .change_session("named", |task| {
                task.facets.insert(NAMED.into(), json!(true));
            })
            .await;
        assert!(
            !state
                .retitle_from("named", "My tab", "Late title".into(), Some(chapter))
                .await
        );
        // The title came from the earlier conversation, even after a switch.
        state
            .change_session("open", |task| {
                task.facets
                    .get_mut(vapor_proto::NATIVE_SESSION_FACET)
                    .unwrap()["id"] = json!("22222222-2222-2222-2222-222222222222");
            })
            .await;
        let state = daemon();
        state.reload_tasks();
        assert!(!sessions::search(&state, "zircon").0.is_empty());
        state.set_local_token("owner-fixture".into());
        let app = crate::http::router(state.clone());
        for (sid, status) in [
            ("bad", StatusCode::BAD_REQUEST),
            (session.as_str(), StatusCode::OK),
            (session.as_str(), StatusCode::OK),
        ] {
            let request = Request::builder()
                .method("POST")
                .uri("/v1/history/forget")
                .header("content-type", "application/json")
                .header("authorization", "Bearer owner-fixture")
                .body(Body::from(json!({"session_id":sid}).to_string()))
                .unwrap();
            assert_eq!(app.clone().oneshot(request).await.unwrap().status(), status);
        }
        sessions::summarized(&state, "closed").await;
        let restarted = daemon();
        restarted.reload_tasks();
        for reader in [&state, &restarted] {
            assert!(sessions::search(reader, "zircon").0.is_empty());
            assert!(sessions::read(reader, &[]).2.is_empty());
            let named = reader.get_task("named").unwrap();
            assert_eq!(named.title, "My tab");
            assert!(named.facets.contains_key(NAMED));
            assert!(!named.facets.contains_key("vapor.chapter_title"));
            for id in ["open", "closed", "renamed"] {
                let task = reader.get_task(id).unwrap();
                assert_eq!(
                    task.title,
                    if id == "renamed" {
                        "My name"
                    } else {
                        "Original name"
                    }
                );
                assert!(!serde_json::to_string(&task).unwrap().contains("Zircon"));
            }
        }
    }

    #[tokio::test]
    async fn a_search_finds_a_session_by_its_title_within_its_project() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let task: vapor_proto::TaskRecord = serde_json::from_value(json!({
            "id": "task-pager", "project": "books", "cwd": "/src/books", "prompt": "",
            "rex_session": "", "headline": "",
            "title": "Tune the pager", "provider": "claude", "state": "exited",
            "host_id": state.host_id(), "created_at_secs": 1, "updated_at_secs": 2,
            "facets": {"vapor.native_session": {"provider": "claude", "id": "11111111-1111-1111-1111-111111111111"}},
        }))
        .unwrap();
        // Enough newer hits in another folder to fill an unfiltered response.
        for n in 0..vapor_core::find::CLOSED {
            let mut newer = task.clone();
            newer.id = format!("newer-{n}");
            newer.cwd = "/src/manuals".into();
            newer.project = "manuals".into();
            newer.updated_at_secs += 1;
            newer
                .facets
                .get_mut(vapor_proto::NATIVE_SESSION_FACET)
                .unwrap()["id"] = json!(format!("{n:08}-1111-1111-1111-111111111111"));
            state.hold_tasks().upsert(newer);
        }
        state.hold_tasks().upsert(task);
        let app = crate::http::router(state);
        for (uri, found) in [
            ("/v1/search?q=pager", vapor_core::find::CLOSED),
            ("/v1/search?q=pager&project=books", 1),
            ("/v1/search?q=pager&project=other", 0),
            ("/v1/search?q=submarine", 0),
        ] {
            let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
            let reply = app.clone().oneshot(request).await.unwrap();
            assert_eq!(reply.status(), StatusCode::OK, "{uri}");
            let bytes = axum::body::to_bytes(reply.into_body(), 65536)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["sessions"].as_array().unwrap().len(), found, "{uri}");
        }
    }
}
