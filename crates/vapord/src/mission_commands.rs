// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local commands for mission actors. Each request takes its issuer from the
//! authenticated transport, including reads of a previously admitted request.

use crate::{DaemonState, events_v2::Guard, tokens::Writer};
use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::sync::Arc;
use vapor_kernel::shapes::{CommandRequest, MissionStartRequest};
use vapor_store::{
    VaporStore,
    mission_effects::{AdmissionAnswer, CommandWriter},
};

mod kept;

type Response = (StatusCode, Json<Value>);

#[derive(serde::Deserialize)]
struct Target {
    host_id: Option<String>,
}

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/missions", post(create))
        .merge(kept::routes())
        .route("/missions/{mission}/commands", post(command))
        .route("/missions/{mission}/requests/{request}", get(receipt))
        .layer(DefaultBodyLimit::max(64 * 1024))
}

fn refused(status: StatusCode, reason: &'static str) -> Response {
    (status, Json(json!({"reason": reason})))
}

fn acting_session(
    state: &DaemonState,
    writer: Writer,
    headers: &HeaderMap,
) -> Result<Option<String>, Response> {
    let mut values = headers.get_all("vapor-acting-session").iter();
    let hint = values
        .next()
        .map(|h| {
            h.to_str()
                .ok()
                .filter(|v| {
                    !v.is_empty() && v.len() <= 256 && v.bytes().all(|c| c.is_ascii_graphic())
                })
                .ok_or_else(|| refused(StatusCode::BAD_REQUEST, "invalid"))
        })
        .transpose()?;
    if values.next().is_some() {
        return Err(refused(StatusCode::BAD_REQUEST, "invalid"));
    }
    let wrapper = match writer {
        Writer::Wrapper { .. } => return Err(refused(StatusCode::FORBIDDEN, "grant")),
        Writer::Person => match hint {
            None => return Ok(None),
            Some(id) => id.to_owned(),
        },
        Writer::Session { session } if hint.is_none_or(|id| id == session) => session,
        Writer::Session { .. } => return Err(refused(StatusCode::FORBIDDEN, "grant")),
    };
    state
        .task_id_for_session(&wrapper)
        .map(Some)
        .ok_or_else(|| refused(StatusCode::FORBIDDEN, "session"))
}

enum Operation {
    Create(MissionStartRequest),
    Command {
        mission: String,
        body: CommandRequest,
    },
    Receipt {
        mission: String,
        request: String,
    },
}

impl Operation {
    fn apply(self, db: &VaporStore, issuer: CommandWriter<'_>) -> Result<AdmissionAnswer, String> {
        match self {
            Self::Create(body) => db.create_actor_mission(issuer, &body, DaemonState::now_secs()),
            Self::Command { mission, body } => {
                db.admit_mission_command(&mission, issuer, &body, DaemonState::now_secs())
            }
            Self::Receipt { mission, request } => db.mission_request(&mission, issuer, &request),
        }
    }
}

async fn respond(
    state: DaemonState,
    guard: Arc<Guard>,
    headers: HeaderMap,
    target: Target,
    operation: Operation,
) -> Response {
    let writer = match guard.authenticated_writer(&headers) {
        Ok(writer) => writer,
        Err((status, _)) => return refused(status, "authentication"),
    };
    if target
        .host_id
        .as_deref()
        .is_some_and(|id| id != state.host_id().0)
    {
        return refused(StatusCode::NOT_FOUND, "host");
    }
    let session = match acting_session(&state, writer, &headers) {
        Ok(session) => session,
        Err(response) => return response,
    };
    let answer = crate::blocking::run(move || {
        let db = state.vapor_store().map_err(|e| e.to_string())?;
        if !db.mission_effects_enabled() {
            return Ok(AdmissionAnswer {
                status: 404,
                body: json!({"reason":"mission"}),
            });
        }
        let issuer = session
            .as_deref()
            .map_or(CommandWriter::Person, CommandWriter::Session);
        operation.apply(&db, issuer)
    })
    .await;
    match answer {
        Ok(Ok(answer)) => (
            StatusCode::from_u16(answer.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            Json(answer.body),
        ),
        _ => refused(StatusCode::SERVICE_UNAVAILABLE, "store"),
    }
}

async fn create(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    Query(target): Query<Target>,
    headers: HeaderMap,
    Json(body): Json<MissionStartRequest>,
) -> Response {
    respond(state, guard, headers, target, Operation::Create(body)).await
}

async fn command(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    Path(mission): Path<String>,
    Query(target): Query<Target>,
    headers: HeaderMap,
    peer: Option<Extension<ConnectInfo<crate::http::Peer>>>,
    Json(body): Json<CommandRequest>,
) -> Response {
    if matches!(body.command.as_str(), "turn.summarize" | "turn.summarize@1") {
        if !matches!(guard.authenticated_writer(&headers), Ok(Writer::Person)) {
            return refused(StatusCode::FORBIDDEN, "grant");
        }
        let caller = state.clone();
        if !matches!(
            crate::blocking::run(move || crate::connections::not_from_a_session(
                &caller,
                peer.map(|p| p.0.0)
            ))
            .await,
            Ok(Ok(()))
        ) {
            return refused(StatusCode::FORBIDDEN, "grant");
        }
    }
    respond(
        state,
        guard,
        headers,
        target,
        Operation::Command { mission, body },
    )
    .await
}

async fn receipt(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    Path((mission, request)): Path<(String, String)>,
    Query(target): Query<Target>,
    headers: HeaderMap,
) -> Response {
    respond(
        state,
        guard,
        headers,
        target,
        Operation::Receipt { mission, request },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    pub(super) async fn request(
        app: &Router,
        path: &str,
        token: Option<&str>,
        hint: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().uri(path);
        if let Some(token) = token {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        if let Some(id) = hint {
            req = req.header("vapor-acting-session", id);
        }
        let req = match body {
            None => req.method("GET").body(Body::empty()),
            Some(value) => req
                .method("POST")
                .header("content-type", "application/json")
                .body(Body::from(value.to_string())),
        }
        .unwrap();
        let reply = app.clone().oneshot(req).await.unwrap();
        let code = reply.status();
        let bytes = reply.into_body().collect().await.unwrap().to_bytes();
        (code, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn mission_routes_keep_the_recorded_issuer_on_commands_replays_and_reads() {
        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("fixture-person".into());
        let db = state.vapor_store().unwrap();
        let app = crate::http::router(state.clone());
        let start = json!({"request_id":"start","start":{"prompt":{"text":"Test"}}});
        let person = Some("fixture-person");
        let path = "/v2/missions";
        assert_eq!(
            request(&app, path, person, None, Some(start.clone()))
                .await
                .0,
            404
        );
        db.enable_mission_shadow(&state.host_id().0).unwrap();
        db.enable_mission_effects().unwrap();
        let selected = format!("{}?host_id={}", path, state.host_id().0);
        assert_eq!(
            request(
                &app,
                "/v2/missions?host_id=another-host",
                person,
                None,
                Some(start.clone())
            )
            .await
            .0,
            404
        );
        let mut future_start = start.clone();
        future_start["request_id"] = json!("future-start");
        future_start["unsupported_option"] = json!(true);
        assert_eq!(
            request(&app, path, person, None, Some(future_start))
                .await
                .0,
            422
        );
        assert_eq!(
            request(
                &app,
                "/v2/missions/root/requests/future-start",
                person,
                None,
                None
            )
            .await
            .0,
            404
        );
        let (wrapper, child) = state.tokens().issue("wrap-1", "report-1").unwrap().unwrap();
        state
            .event_log()
            .note_session("child-record", Some("wrap-1"));
        let admitted = request(&app, &selected, person, None, Some(start.clone())).await;
        assert!(admitted.0.is_success(), "{admitted:?}");
        assert_eq!(
            request(&app, path, person, None, Some(start.clone())).await,
            admitted
        );
        let receipt = "/v2/missions/root/requests/start";
        assert_eq!(request(&app, receipt, person, None, None).await.0, 200);
        assert_eq!(request(&app, receipt, None, None, None).await.0, 401);
        let mission = admitted.1["mission"].as_str().unwrap();
        let commands = format!("/v2/missions/{mission}/commands");
        let command_receipt = format!("/v2/missions/{mission}/requests/update");
        let mut update =
            json!({"request_id":"update","command":"state.set","args":{"path":"count","value":1}});
        let mut future_command = update.clone();
        future_command["unsupported_option"] = json!(true);
        assert_eq!(
            request(&app, &commands, person, None, Some(future_command))
                .await
                .0,
            422
        );
        assert_eq!(
            request(&app, &command_receipt, person, None, None).await.0,
            404
        );
        let first = request(&app, &commands, person, None, Some(update.clone())).await;
        assert_eq!(first.0, StatusCode::ACCEPTED, "{first:?}");
        assert_eq!(first.1["entry"], "req/update");
        assert_eq!(
            request(&app, &commands, person, None, Some(update.clone())).await,
            first
        );
        update["args"]["value"] = json!(2);
        assert_eq!(
            request(&app, &commands, person, None, Some(update.clone()))
                .await
                .0,
            409
        );
        assert_eq!(
            request(&app, &command_receipt, person, None, None).await.0,
            200
        );
        for (who, id) in [(Some(child.as_str()), None), (person, Some("wrap-1"))] {
            assert_eq!(request(&app, &command_receipt, who, id, None).await.0, 404);
            assert_eq!(
                request(&app, &commands, who, id, Some(update.clone()))
                    .await
                    .0,
                403
            );
            assert_eq!(request(&app, receipt, who, id, None).await.0, 404);
            assert_eq!(
                request(&app, path, who, id, Some(start.clone())).await.0,
                403
            );
        }
        assert_eq!(
            request(&app, receipt, Some(&wrapper), None, None).await.0,
            403
        );
        assert_eq!(
            request(&app, receipt, Some(&child), Some("different"), None)
                .await
                .0,
            403
        );
        assert_eq!(
            request(&app, receipt, person, Some("unknown"), None)
                .await
                .0,
            403
        );
        assert_eq!(
            request(
                &crate::http::relay_router(state),
                receipt,
                person,
                None,
                None
            )
            .await
            .0,
            404
        );
    }
}
