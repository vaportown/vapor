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
use vapor_store::selection_effects::{Refusal, SelectionOutput, WrapperGeneration};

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
        .map_err(status)
}

fn status(e: Refusal) -> StatusCode {
    match e {
        Refusal::Unavailable => StatusCode::NOT_FOUND,
        Refusal::Conflict => StatusCode::CONFLICT,
        Refusal::Storage => StatusCode::SERVICE_UNAVAILABLE,
    }
}

fn before_output(
    state: &DaemonState,
    db: &vapor_store::VaporStore,
    output: SelectionOutput<'_>,
    generation: &WrapperGeneration<'_>,
) -> Result<(), StatusCode> {
    let current = state
        .with_forum_quote_check(|check| {
            Ok(db.selection_output_current(
                &state.host_id().0,
                output,
                DaemonState::now_secs(),
                check,
                generation,
            ))
        })
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .map_err(status)?;
    current.then_some(()).ok_or(StatusCode::CONFLICT)
}

#[cfg(test)]
#[derive(Clone)]
struct BeforeSelectionOutput(Arc<dyn Fn(&str) + Send + Sync>);

async fn handle(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    Extension(writer): Extension<Writer>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    (headers, uri): (HeaderMap, Uri),
    #[cfg(test)] hook: Option<Extension<BeforeSelectionOutput>>,
    Json(body): Json<Box<RawValue>>,
) -> Result<Response, StatusCode> {
    let op = uri
        .path()
        .rsplit('/')
        .next()
        .ok_or(StatusCode::NOT_FOUND)?
        .to_owned();
    let peer = peer.map(|p| p.0.0);
    let receiving = matches!(op.as_str(), "receive" | "settle");
    if !receiving
        && let Some(answer) = crate::http::local_person_refusal(&state, &guard, &headers, peer)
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
                serde_json::from_slice::<$ty>(body.get().as_bytes())
                    .map_err(|_| StatusCode::BAD_REQUEST)?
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
                let result = state
                    .with_forum_quote_check(|check| {
                        Ok(db.prepare_selection(&r, now, check, &generation))
                    })
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                #[cfg(test)]
                if let Some(hook) = &hook {
                    (hook.0.0)("prepare");
                }
                let preview = result.map_err(status)?;
                before_output(
                    &state,
                    &db,
                    SelectionOutput::Preview(&r, &preview),
                    &generation,
                )?;
                if let Some(refused) =
                    crate::http::local_person_refusal(&state, &guard, &headers, peer)
                {
                    return Ok(refused);
                }
                response(Ok(preview))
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
                #[cfg(test)]
                if result.as_ref().is_ok_and(Option::is_some)
                    && let Some(hook) = &hook
                {
                    (hook.0.0)("receive");
                }
                let claimed = result.map_err(status)?;
                if let Some(issued) = &claimed {
                    before_output(
                        &state,
                        &db,
                        SelectionOutput::Claim(&wrapper, &p, issued),
                        &generation,
                    )?;
                }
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
                response(Ok(claimed))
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
    #[tokio::test]
    async fn a_quote_forgotten_after_preparation_or_claim_never_leaves_the_response() {
        use sha2::{Digest, Sha256};
        use vapor_store::forum_quotes::{QuoteSelection, QuoteSource};
        for boundary in ["prepare", "receive"] {
            let state = DaemonState::new(Default::default(), None, None)
                .with_host_id(vapor_proto::HostId("desk".into()));
            let person = "synthetic-person";
            state.set_local_token(person.into());
            let db = state.vapor_store().unwrap();
            let mut task:vapor_proto::TaskRecord=serde_json::from_value(json!({"id":"recipient","host_id":"desk","title":"example","prompt":"example","cwd":"/example","project":"books","rex_session":"example","state":"launching","headline":"example","provider":"codex","created_at_secs":1,"updated_at_secs":1})).unwrap();
            db.create_local_session_task("desk", &task).unwrap();
            task.session_id = Some(vapor_proto::SessionId("wrapper".into()));
            task.pid = Some(31);
            task.account_id = Some(vapor_proto::AccountId("codex:fixture".into()));
            task.state = vapor_proto::TaskState::Idle;
            task.updated_at_secs = 2;
            db.upsert_task(&task).unwrap();
            let (thread, post) = db
                .forum_post("books", None, "Source", "Reader", "Private example", 1)
                .unwrap();
            let source = QuoteSource {
                host_id: "desk".into(),
                project: "books".into(),
                thread_id: thread.id,
                post_id: post.id,
                body_sha256: format!("{:x}", Sha256::digest("Private example")),
            };
            let check = |_: &str| Ok(true);
            let revision = db.prepare_forum_quote(&source, &check).unwrap().unwrap();
            let quote = "a".repeat(32);
            let selection:QuoteSelection=serde_json::from_value(json!({"host_id":"desk","project":"books","thread_id":source.thread_id,"post_id":source.post_id,"body_sha256":source.body_sha256,"source_revision":revision,"request_id":quote,"start_utf8":0,"end_utf8":7,"surface":{"view_id":"forum","instance_id":"desk","component_id":"body","revision":1},"comment":""})).unwrap();
            db.save_forum_quote_checked(&selection, &check).unwrap();
            let (wrapper, _) = state.tokens().issue("wrapper", "first").unwrap().unwrap();
            let withdraw = quote.clone();
            let hook = BeforeSelectionOutput(Arc::new(move |op| {
                if op == boundary {
                    db.forget_forum_quote("desk", &withdraw).unwrap();
                }
            }));
            let app = crate::http::router(state).layer(Extension(hook));
            let call = |op: &str, who: &str, body: serde_json::Value| {
                app.clone().oneshot(
                    Request::post(format!("/v2/selection-effects/{op}"))
                        .header("host", "127.0.0.1:7845")
                        .header("authorization", format!("Bearer {who}"))
                        .header("content-type", "application/json")
                        .body(Body::from(serde_json::to_vec(&body).unwrap()))
                        .unwrap(),
                )
            };
            let presence = json!({"session_id":"recipient","binding":{"pid":31,"child_pid":32,"provider":"codex","payer":"codex:fixture"}});
            assert_eq!(
                call("receive", &wrapper, presence.clone())
                    .await
                    .unwrap()
                    .status(),
                StatusCode::OK
            );
            let id = "b".repeat(32);
            let req = json!({"host_id":"desk","project":"books","request_id":id,"source":{"kind":"field_forum_quote","quote_id":quote,"revision":revision},"recipient":{"session_id":"recipient"}});
            let prepared = call("prepare", person, req).await.unwrap();
            let output = if boundary == "prepare" {
                prepared
            } else {
                assert_eq!(prepared.status(), StatusCode::OK);
                let p: SelectionPreview =
                    serde_json::from_slice(&to_bytes(prepared.into_body(), 8192).await.unwrap())
                        .unwrap();
                let consent = json!({"host_id":"desk","request_id":id,"receipt":p.receipt,"operation":"disclose_to_existing_model"});
                assert_eq!(
                    call("confirm", person, consent).await.unwrap().status(),
                    StatusCode::OK
                );
                call("receive", &wrapper, presence.clone()).await.unwrap()
            };
            assert_eq!(output.status(), StatusCode::CONFLICT, "{boundary}");
            assert!(to_bytes(output.into_body(), 8192).await.unwrap().is_empty());
            if boundary == "receive" {
                let status = call("status", person, json!({"host_id":"desk","request_id":id}))
                    .await
                    .unwrap();
                let outcome: SelectionStatus =
                    serde_json::from_slice(&to_bytes(status.into_body(), 8192).await.unwrap())
                        .unwrap();
                assert_eq!(outcome.phase, SelectionPhase::OutcomeUnknown);
                let replay = call("receive", &wrapper, presence).await.unwrap();
                assert_eq!(
                    &to_bytes(replay.into_body(), 8192).await.unwrap()[..],
                    b"null"
                );
            }
        }
    }
}
