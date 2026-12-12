// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::{events_v2::Guard, http::Peer, state::DaemonState};
use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, Request, State, rejection::JsonRejection},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::Response,
    routing::post,
};
use serde::Deserialize;
use std::sync::Arc;
use vapor_store::{
    VaporStore,
    forum_quotes::{QuoteScope, QuoteSelection, QuoteSource, QuoteWrite},
};

pub(crate) fn routes(state: DaemonState) -> Router<DaemonState> {
    crate::field_memory::person_routes()
        .route("/v1/field/forum-quotes/prepare", post(prepare))
        .route("/v1/field/forum-quotes/save", post(save))
        .route("/v1/field/forum-quotes/search", post(search))
        .route("/v1/field/forum-quotes/forget", post(forget))
        .layer(DefaultBodyLimit::max(32 * 1024))
        .route_layer(middleware::from_fn_with_state(state, person))
}

// spec[ref field.agents.visibility+2]
async fn person(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    request: Request,
    next: Next,
) -> Response {
    let mut response = if let Some(refused) =
        crate::http::local_person_refusal(&state, &guard, request.headers(), peer.map(|p| p.0.0))
    {
        refused
    } else {
        next.run(request).await
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn with_store<T: Send + 'static>(
    state: DaemonState,
    host: &str,
    work: impl FnOnce(DaemonState, VaporStore) -> Result<T, String> + Send + 'static,
) -> Result<T, StatusCode> {
    if host != state.host_id().0 {
        return Err(StatusCode::NOT_FOUND);
    }
    crate::blocking::run(move || {
        let db = state
            .vapor_store()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        work(state, db).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
}

async fn prepare(
    State(state): State<DaemonState>,
    body: Result<Json<QuoteSource>, JsonRejection>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let Json(source) = body.map_err(|e| e.status())?;
    let host = source.host_id.clone();
    let revision = with_store(state, &host, move |state, db| {
        state.with_forum_quote_check(|check| db.prepare_forum_quote(&source, check))
    })
    .await?
    .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(serde_json::json!({"source_revision":revision})))
}

async fn save(
    State(state): State<DaemonState>,
    body: Result<Json<QuoteSelection>, JsonRejection>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let Json(selection) = body.map_err(|e| e.status())?;
    let host = selection.host_id.clone();
    match with_store(state, &host, move |state, db| {
        state.with_forum_quote_check(|check| db.save_forum_quote_checked(&selection, check))
    })
    .await?
    {
        QuoteWrite::Saved => Ok(Json(serde_json::json!({"saved":true}))),
        QuoteWrite::Unavailable => Err(StatusCode::NOT_FOUND),
        QuoteWrite::Conflict => Err(StatusCode::CONFLICT),
        QuoteWrite::Invalid => Err(StatusCode::BAD_REQUEST),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    host_id: String,
    project: String,
    #[serde(default)]
    q: String,
    before: Option<i64>,
    request_id: Option<String>,
    origin_session_id: Option<String>,
}
async fn search(
    State(state): State<DaemonState>,
    body: Result<Json<Search>, JsonRejection>,
) -> Result<Json<vapor_store::forum_quotes::QuotePage>, StatusCode> {
    let Json(request) = body.map_err(|e| e.status())?;
    let host = request.host_id.clone();
    with_store(state, &host, move |state, db| {
        state.with_forum_quote_check(|check| {
            let scope = match (
                request.request_id.as_deref(),
                request.origin_session_id.as_deref(),
            ) {
                (None, None) => QuoteScope::Project,
                (Some(id), None) => QuoteScope::Request(id),
                (None, Some(id)) => QuoteScope::OriginSession(id),
                (Some(_), Some(_)) => return Ok(None),
            };
            db.scoped_forum_quotes_checked(
                &request.host_id,
                &request.project,
                &request.q,
                request.before,
                scope,
                check,
            )
        })
    })
    .await?
    .map(Json)
    .ok_or(StatusCode::BAD_REQUEST)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Forget {
    host_id: String,
    request_id: String,
}
async fn forget(
    State(state): State<DaemonState>,
    body: Result<Json<Forget>, JsonRejection>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let Json(request) = body.map_err(|e| e.status())?;
    let host = request.host_id.clone();
    if with_store(state, &host, move |_, db| {
        db.forget_forum_quote(&request.host_id, &request.request_id)
    })
    .await?
    {
        Ok(Json(serde_json::json!({"forgotten":true})))
    } else {
        Err(StatusCode::BAD_REQUEST)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use tower::ServiceExt;

    #[tokio::test]
    async fn only_the_local_person_can_save_search_and_remove_current_post_quotes() {
        let directory = tempfile::tempdir().unwrap();
        let state = DaemonState::new(
            Default::default(),
            Some(directory.path().join("pool.json")),
            None,
        );
        state.set_local_token("owner-fixture".into());
        let token = state
            .tokens()
            .issue("wrapped-fixture", "wake")
            .unwrap()
            .unwrap()
            .1;
        let source = "A café in a chapter.";
        let (thread, post) = state
            .vapor_store()
            .unwrap()
            .forum_post("books", None, "A chapter", "reader", source, 1)
            .unwrap();
        let host = &state.host_id().0;
        let key = "0123456789abcdef0123456789abcdef";
        let mut selection = json!({"request_id":key,"host_id":host,"post_id":post.id,"thread_id":thread.id,"project":"books",
          "surface":{"field":{"kind":"session","id":"reading-session"},"view_id":"forum","instance_id":"shipped-forum","revision":1,"component_id":"post-body"},
          "body_sha256":format!("{:x}",Sha256::digest(source)),"start_utf8":2,"end_utf8":7,"comment":"Annotated here"});
        let query = json!({"host_id":host,"project":"books","q":"café"});
        let deletion = json!({"host_id":host,"request_id":key});
        let app = crate::http::router(state.clone());
        let req = |path: &str, token: &str, body: &Value| {
            Request::builder()
                .method("POST")
                .uri(format!("/v1/field/forum-quotes/{path}"))
                .header("host", "127.0.0.1:7845")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap()
        };
        let source = json!({"host_id":host, "post_id":post.id, "thread_id":thread.id, "project":"books", "body_sha256":selection["body_sha256"]});
        let prepared = app
            .clone()
            .oneshot(req("prepare", "owner-fixture", &source))
            .await
            .unwrap();
        assert_eq!(prepared.status(), StatusCode::OK);
        let receipt: Value =
            serde_json::from_slice(&to_bytes(prepared.into_body(), 1024).await.unwrap()).unwrap();
        selection["source_revision"] = receipt["source_revision"].clone();
        for (action, body) in [
            ("prepare", &source),
            ("save", &selection),
            ("search", &query),
            ("forget", &deletion),
        ] {
            let denied = app
                .clone()
                .oneshot(req(action, &token, body))
                .await
                .unwrap();
            assert_eq!(denied.status(), StatusCode::FORBIDDEN);
            assert!(to_bytes(denied.into_body(), 1024).await.unwrap().is_empty());
            let remote = crate::http::relay_router(state.clone())
                .oneshot(req(action, "owner-fixture", body))
                .await
                .unwrap();
            assert_ne!(remote.status(), StatusCode::OK);
        }
        let saved = app
            .clone()
            .oneshot(req("save", "owner-fixture", &selection))
            .await
            .unwrap();
        assert_eq!(saved.status(), StatusCode::OK);
        assert_eq!(saved.headers()[header::CACHE_CONTROL], "no-store");
        let get = app
            .clone()
            .oneshot(req("search", "owner-fixture", &query))
            .await
            .unwrap();
        assert_eq!(get.status(), StatusCode::OK);
        let result: Value =
            serde_json::from_slice(&to_bytes(get.into_body(), 64 * 1024).await.unwrap()).unwrap();
        assert_eq!(result["items"][0]["text"], "café");
        assert_eq!(result["items"][0]["selection"], selection);
        for (id, expected) in [(key, 1), ("ffffffffffffffffffffffffffffffff", 0)] {
            let exact = json!({"host_id":host,"project":"books","request_id":id});
            let response = app
                .clone()
                .oneshot(req("search", "owner-fixture", &exact))
                .await
                .unwrap();
            let value: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 64 * 1024).await.unwrap())
                    .unwrap();
            assert_eq!(value["items"].as_array().unwrap().len(), expected);
            assert_eq!(value["next_before"], Value::Null);
        }
        let origin =
            json!({"host_id":host,"project":"books","origin_session_id":"reading-session"});
        let reply = app
            .clone()
            .oneshot(req("search", "owner-fixture", &origin))
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let page: Value =
            serde_json::from_slice(&to_bytes(reply.into_body(), 64 * 1024).await.unwrap()).unwrap();
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        for change in [json!({"origin_session_id":""}), json!({"request_id":key})] {
            let mut invalid = origin.clone();
            invalid
                .as_object_mut()
                .unwrap()
                .extend(change.as_object().unwrap().clone());
            assert_eq!(
                app.clone()
                    .oneshot(req("search", "owner-fixture", &invalid))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::BAD_REQUEST
            );
        }
        assert_eq!(
            app.clone()
                .oneshot(req("search", &token, &origin))
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        let mut wrong = query.clone();
        wrong["host_id"] = "unknown-host".into();
        assert_eq!(
            app.clone()
                .oneshot(req("search", "owner-fixture", &wrong))
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            app.clone()
                .oneshot(req("forget", "owner-fixture", &deletion))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            app.oneshot(req("save", "owner-fixture", &selection))
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
    }
}
