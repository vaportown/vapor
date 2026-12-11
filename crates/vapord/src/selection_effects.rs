// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::{events_v2::Guard, http::Peer, state::DaemonState, tokens::Writer};
use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::value::RawValue;
use std::sync::Arc;
use vapor_proto::selection_effects::*;
use vapor_store::selection_effects::Refusal;

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/selection-effects/prepare", post(handle))
        .route("/selection-effects/confirm", post(handle))
        .route("/selection-effects/status", post(handle))
        .route("/selection-effects/cancel", post(handle))
        .route("/selection-effects/receive", post(handle))
        .route("/selection-effects/settle", post(handle))
        .layer(DefaultBodyLimit::max(8192))
}

fn response<T: serde::Serialize>(answer: Result<T, Refusal>) -> Result<Response, StatusCode> {
    answer
        .map(|value| ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response())
        .map_err(|e| match e {
            Refusal::Unavailable => StatusCode::NOT_FOUND,
            Refusal::Conflict => StatusCode::CONFLICT,
            Refusal::Storage => StatusCode::SERVICE_UNAVAILABLE,
        })
}

async fn handle(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    Extension(writer): Extension<Writer>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    headers: HeaderMap,
    uri: Uri,
    Json(body): Json<Box<RawValue>>,
) -> Result<Response, StatusCode> {
    let op = uri
        .path()
        .rsplit('/')
        .next()
        .ok_or(StatusCode::NOT_FOUND)?
        .to_owned();
    let receiving = matches!(op.as_str(), "receive" | "settle");
    if !receiving
        && let Some(answer) =
            crate::http::local_person_refusal(&state, &guard, &headers, peer.map(|p| p.0.0))
    {
        return Ok(answer);
    }
    let wrapper = match (receiving, writer) {
        (true, Writer::Wrapper { session }) => session,
        (false, Writer::Person) => String::new(),
        _ => return Err(StatusCode::FORBIDDEN),
    };
    crate::blocking::run(move || {
        let host = state.host_id().0.as_str();
        let db = state
            .vapor_store()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let now = DaemonState::now_secs();
        let tokens = state.tokens();
        let generation = |wrapper: &str| tokens.disclosure_generation(wrapper);
        macro_rules! decode {
            ($ty:ty) => {
                serde_json::from_str::<$ty>(body.get()).map_err(|_| StatusCode::BAD_REQUEST)?
            };
        }
        macro_rules! local {
            ($r:ident) => {
                if $r.host_id != host {
                    return Err(StatusCode::NOT_FOUND);
                }
            };
        }
        match op.as_str() {
            "prepare" => {
                let r = decode!(PrepareSelection);
                local!(r);
                response(
                    state
                        .with_forum_quote_check(|check| {
                            Ok(db.prepare_selection(&r, now, check, &generation))
                        })
                        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
                )
            }
            "confirm" => {
                let r = decode!(ConfirmSelection);
                local!(r);
                response(
                    state
                        .with_forum_quote_check(|check| {
                            Ok(db.confirm_selection(&r, now, check, &generation))
                        })
                        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
                )
            }
            "status" | "cancel" => {
                let r = decode!(SelectionKey);
                local!(r);
                response(
                    state
                        .with_forum_quote_check(|check| {
                            Ok(db.selection_status(&r, now, op == "cancel", check, &generation))
                        })
                        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
                )
            }
            "receive" => {
                let p = decode!(SelectionPresence);
                let bearer = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.strip_prefix("Bearer "))
                    .ok_or(StatusCode::UNAUTHORIZED)?;
                if !identity_text(&p.session_id, 256)
                    || !identity_text(&p.binding.payer, 256)
                    || p.binding.pid == 0
                    || p.binding.child_pid == 0
                {
                    return Err(StatusCode::BAD_REQUEST);
                }
                let issued = tokens
                    .register_selection_recipient(&wrapper, bearer, &p)
                    .ok_or(StatusCode::FORBIDDEN)?;
                let result = state
                    .with_forum_quote_check(|check| {
                        Ok(db.receive_selection(host, &wrapper, &p, now, check, &generation))
                    })
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                if !tokens.selection_recipient_current(&wrapper, &issued, &p) {
                    return Err(StatusCode::FORBIDDEN);
                }
                if guard.authenticated_writer(&headers).ok()
                    != Some(Writer::Wrapper {
                        session: wrapper.clone(),
                    })
                {
                    return Err(StatusCode::FORBIDDEN);
                }
                response(result)
            }
            "settle" => {
                let r = decode!(SettleSelection);
                response(db.settle_selection(host, &wrapper, &r, now, &generation))
            }
            _ => Err(StatusCode::NOT_FOUND),
        }
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use serde_json::json;
    use tower::ServiceExt;

    #[tokio::test]
    async fn disclosure_roles_are_disjoint_and_a_returning_child_cannot_reuse_its_old_response() {
        let home = tempfile::tempdir().unwrap();
        let state = DaemonState::new(
            Default::default(),
            Some(home.path().join("pool.json")),
            None,
        )
        .with_home_dir(home.path().to_path_buf());
        let person = "fixture-owner";
        state.set_local_token(person.into());
        let tokens = state.tokens();
        let (wrapper, agent) = tokens.issue("wrapper-example", "first").unwrap().unwrap();
        let app = crate::http::router(state.clone());
        let presence = SelectionPresence {
            session_id: "record".into(),
            binding: SelectionBinding {
                pid: 123,
                child_pid: 124,
                provider: vapor_proto::ProviderKind::Codex,
                payer: "example".into(),
            },
        };
        let payload = serde_json::to_string(&presence).unwrap();
        let call = |route: &str, token: &str, body: &str| {
            let req = Request::post(format!("/v2/selection-effects/{route}"))
                .header("host", "127.0.0.1:7845")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_owned()))
                .unwrap();
            app.clone().oneshot(req)
        };
        for who in [person, &agent] {
            assert_eq!(
                call("receive", who, &payload).await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                call("settle", who, "{}").await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
        }
        for who in [&wrapper, &agent] {
            for op in ["prepare", "confirm", "status", "cancel"] {
                assert_eq!(
                    call(op, who, "{}").await.unwrap().status(),
                    StatusCode::FORBIDDEN
                );
            }
        }
        let result = call("receive", &wrapper, &payload).await.unwrap();
        assert_eq!(result.status(), StatusCode::OK);
        assert_eq!(result.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(to_bytes(result.into_body(), 1000).await.unwrap(), "null");
        let first = tokens.disclosure_generation("wrapper-example").unwrap().0;
        let mut replacement = presence.clone();
        replacement.binding.child_pid += 1;
        assert_eq!(
            call(
                "receive",
                &wrapper,
                &serde_json::to_string(&replacement).unwrap()
            )
            .await
            .unwrap()
            .status(),
            StatusCode::OK
        );
        assert_eq!(
            call("receive", &wrapper, &payload).await.unwrap().status(),
            StatusCode::OK
        );
        assert!(!tokens.selection_recipient_current("wrapper-example", &first, &presence));
        let current = tokens.disclosure_generation("wrapper-example").unwrap().0;
        assert!(tokens.selection_recipient_current("wrapper-example", &current, &presence));
        let remote = crate::http::relay_router(state.clone());
        let req = Request::post("/v2/selection-effects/status")
            .header("authorization", format!("Bearer {person}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"host_id":"example","request_id":"example"}).to_string(),
            ))
            .unwrap();
        assert_ne!(remote.oneshot(req).await.unwrap().status(), StatusCode::OK);
    }
}
