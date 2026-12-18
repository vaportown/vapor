// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local commands for mission actors. Each request takes its issuer from the
//! authenticated transport, including reads of a previously admitted request.

use crate::{
    DaemonState,
    events_v2::Guard,
    http::{Peer, PrivateJson},
    tokens::Writer,
};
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

mod edit;
mod kept;

type Response = (StatusCode, Json<Value>);
type Caller = (
    State<DaemonState>,
    Extension<Arc<Guard>>,
    HeaderMap,
    Option<Extension<ConnectInfo<Peer>>>,
);

fn identified(peer: Option<Extension<ConnectInfo<Peer>>>) -> Option<Peer> {
    peer.map(|p| p.0.0)
        .filter(|p| !matches!(p, Peer::Unknown | Peer::Process(0)))
}

#[derive(serde::Deserialize)]
struct Target {
    host_id: Option<String>,
}

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/missions", post(create))
        .merge(kept::routes())
        .route("/missions/{mission}/edit", post(edit::edit))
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
    (State(state), Extension(guard), headers, peer): Caller,
    target: Target,
    operation: Operation,
) -> Response {
    if headers.get_all("authorization").iter().count() > 1 {
        return refused(StatusCode::FORBIDDEN, "grant");
    }
    let writer = match guard.authenticated_writer(&headers) {
        Ok(writer) => writer,
        Err((status, _)) => return refused(status, "authentication"),
    };
    // A session credential retains its own namespace. A person credential
    // always needs the local process check, even on a receipt or replay.
    if matches!(writer, Writer::Person) {
        let Some(peer) = identified(peer) else {
            return refused(StatusCode::FORBIDDEN, "grant");
        };
        let caller = state.clone();
        if !matches!(
            crate::blocking::run(move || crate::connections::not_from_a_session(
                &caller,
                Some(peer)
            ))
            .await,
            Ok(Ok(()))
        ) {
            return refused(StatusCode::FORBIDDEN, "grant");
        }
    } else if matches!(&operation, Operation::Command { body, .. }
        if matches!(body.command.as_str(), "turn.summarize" | "turn.summarize@1"))
    {
        return refused(StatusCode::FORBIDDEN, "grant");
    }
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
    caller: Caller,
    Query(target): Query<Target>,
    PrivateJson(body): PrivateJson<MissionStartRequest>,
) -> Response {
    respond(caller, target, Operation::Create(body)).await
}

async fn command(
    caller: Caller,
    Path(mission): Path<String>,
    Query(target): Query<Target>,
    PrivateJson(body): PrivateJson<CommandRequest>,
) -> Response {
    respond(caller, target, Operation::Command { mission, body }).await
}

async fn receipt(
    caller: Caller,
    Path((mission, request)): Path<(String, String)>,
    Query(target): Query<Target>,
) -> Response {
    respond(caller, target, Operation::Receipt { mission, request }).await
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
    async fn a_person_needs_one_credential_and_an_identifiable_peer_on_every_actor_route() {
        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("local-fixture".into());
        let app = crate::http::router(state);
        let peer = |pid| {
            app.clone()
                .layer(Extension(ConnectInfo(Peer::Process(pid))))
        };
        let local = peer(std::process::id());
        let unknown = app.clone().layer(Extension(ConnectInfo(Peer::Unknown)));
        let duplicate = local.layer(axum::middleware::map_request(
            |mut req: axum::extract::Request| async {
                req.headers_mut()
                    .append("authorization", "Bearer local-fixture".parse().unwrap());
                req
            },
        ));
        for (path, body) in [
            (
                "/v2/missions",
                Some(json!({"request_id":"start","start":{"prompt":{"text":"Test"}}})),
            ),
            (
                "/v2/missions/root/commands",
                Some(
                    json!({"request_id":"set","command":"state.set","args":{"path":"count","value":1}}),
                ),
            ),
            ("/v2/missions/root/requests/start", None),
            (
                "/v2/missions/root/edit",
                Some(json!({"id":"root","action":"preview"})),
            ),
            ("/v2/missions/kept", None),
            (
                "/v2/missions/keep",
                Some(
                    json!({"request_id":"keep","subject":{"host_id":"host","task_id":"record","session_id":"wrap","created_at_secs":1}}),
                ),
            ),
            (
                "/v2/missions/root/prompt",
                Some(
                    json!({"request_id":"prompt","host_id":"host","expected_revision":1,"prompt":"Test"}),
                ),
            ),
        ] {
            for rejected in [&app, &unknown, &peer(0), &duplicate] {
                assert_eq!(
                    request(rejected, path, Some("local-fixture"), None, body.clone())
                        .await
                        .0,
                    StatusCode::FORBIDDEN,
                    "{path}"
                );
            }
        }
    }

    #[tokio::test]
    async fn mission_routes_keep_the_recorded_issuer_on_commands_replays_and_reads() {
        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("fixture-person".into());
        let db = state.vapor_store().unwrap();
        let app = crate::http::router(state.clone()).layer(Extension(ConnectInfo(
            crate::http::Peer::Process(std::process::id()),
        )));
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
