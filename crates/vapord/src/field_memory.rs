// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Confidential, host-local Field memory for the person and individually admitted Mission passes.
use crate::DaemonState;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Request, State, rejection::JsonRejection},
    http::{HeaderValue, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::value::RawValue;
use vapor_proto::field_evidence::MemoryAction;
use vapor_proto::field_feedback::{Answer, Enrollment, Project};
use vapor_proto::field_memory::MemoryGrant;

pub(crate) fn person_routes() -> Router<DaemonState> {
    Router::new()
        .route("/v1/field/feedback/enroll", post(person))
        .route("/v1/field/feedback/coverage", post(person))
        .route("/v1/field/feedback/export", post(person))
        .route("/v1/field/memory/grant", post(person))
        .route("/v1/field/memory/revoke", post(person))
        .route("/v1/field/memory/read", post(person))
        .route("/v1/field/memory/search", post(person))
        .route("/v1/field/memory/write", post(person))
}

pub(crate) fn pass_routes() -> Router<DaemonState> {
    Router::new()
        .route("/v1/missions/passes/{id}/field/offer", post(pass))
        .route("/v1/missions/passes/{id}/field/grade", post(pass))
        .route("/v1/missions/passes/{id}/field/read", post(pass))
        .route("/v1/missions/passes/{id}/field/search", post(pass))
        .route("/v1/missions/passes/{id}/field/write", post(pass))
        .layer(DefaultBodyLimit::max(32 * 1024))
        .route_layer(middleware::from_fn(private_response))
}

async fn private_response(req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PassRequest {
    capability: String,
    request: Box<RawValue>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revoke {
    project: String,
    run_id: String,
}

enum Operation {
    Revoke(Revoke),
    Checked(CheckedOperation),
}

// Every operation that can carry person or Mission text takes the current matcher.
enum CheckedOperation {
    Enroll(Enrollment),
    Coverage(Project),
    Export(Project),
    Offer(Project),
    Grade(Answer),
    Grant(MemoryGrant),
    Entry(MemoryAction),
}

fn decode<T: DeserializeOwned>(body: &RawValue) -> Result<T, StatusCode> {
    serde_json::from_slice(body.get().as_bytes()).map_err(|_| StatusCode::BAD_REQUEST)
}

fn entry(op: &str, body: &RawValue) -> Result<CheckedOperation, StatusCode> {
    if !matches!(op, "search" | "read" | "write") {
        return Err(StatusCode::NOT_FOUND);
    }
    MemoryAction::decode(op, body.get().as_bytes())
        .map(CheckedOperation::Entry)
        .ok_or(StatusCode::BAD_REQUEST)
}

async fn person(
    State(state): State<DaemonState>,
    uri: Uri,
    body: Result<Json<Box<RawValue>>, JsonRejection>,
) -> Result<Response, StatusCode> {
    let Json(body) = body.map_err(|e| e.status())?;
    let op = match uri.path().rsplit('/').next().unwrap_or_default() {
        "enroll" => Operation::Checked(CheckedOperation::Enroll(decode(&body)?)),
        "coverage" => Operation::Checked(CheckedOperation::Coverage(decode(&body)?)),
        "export" => Operation::Checked(CheckedOperation::Export(decode(&body)?)),
        "grant" => Operation::Checked(CheckedOperation::Grant(decode(&body)?)),
        "revoke" => Operation::Revoke(decode(&body)?),
        other => Operation::Checked(entry(other, &body)?),
    };
    execute(state, None, op).await
}

async fn pass(
    State(state): State<DaemonState>,
    Path(run): Path<String>,
    uri: Uri,
    body: Result<Json<PassRequest>, JsonRejection>,
) -> Result<Response, StatusCode> {
    let Json(body) = body.map_err(|e| e.status())?;
    let op = match uri.path().rsplit('/').next().unwrap_or_default() {
        "offer" => CheckedOperation::Offer(decode(&body.request)?),
        "grade" => CheckedOperation::Grade(decode(&body.request)?),
        other => entry(other, &body.request)?,
    };
    execute(state, Some((run, body.capability)), Operation::Checked(op)).await
}

async fn execute(
    state: DaemonState,
    pass: Option<(String, String)>,
    op: Operation,
) -> Result<Response, StatusCode> {
    crate::blocking::run(move || {
        if let Some((id, cap)) = &pass {
            crate::missions::authorize(&state, id, cap).map_err(|_| StatusCode::FORBIDDEN)?;
        }
        let actor = pass.as_ref().map(|(id, _)| id.as_str());
        let host = &state.host_id().0;
        let db = state
            .vapor_store()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        // Revocation must remain possible when the registered-value matcher is unavailable.
        match op {
            Operation::Checked(CheckedOperation::Enroll(e))
                if e.mode == vapor_proto::field_feedback::Mode::Off =>
            {
                db.enroll_field_feedback(host, &e, DaemonState::now_secs, &|_| Ok(true))
                    .map(applied)
            }
            Operation::Revoke(r) => db
                .revoke_field_memory(host, &r.project, &r.run_id)
                .map(applied),
            Operation::Checked(op) => state.with_forum_quote_check(|check| {
                Ok(match op {
                    CheckedOperation::Enroll(e) => {
                        applied(db.enroll_field_feedback(host, &e, DaemonState::now_secs, check)?)
                    }
                    CheckedOperation::Coverage(p) => {
                        match db.field_feedback_coverage(
                            host,
                            &p.project,
                            DaemonState::now_secs,
                            check,
                        )? {
                            Some(summary) => Json(summary).into_response(),
                            None => StatusCode::NOT_FOUND.into_response(),
                        }
                    }
                    CheckedOperation::Export(p) => {
                        match db.field_feedback_cohort(
                            host,
                            &p.project,
                            DaemonState::now_secs,
                            check,
                        )? {
                            Some(cohort) => Json(cohort).into_response(),
                            None => StatusCode::NOT_FOUND.into_response(),
                        }
                    }
                    CheckedOperation::Offer(p) => {
                        match db.field_feedback_after_use(
                            host,
                            actor.unwrap_or_default(),
                            &p.project,
                            None,
                            DaemonState::now_secs,
                            check,
                        )? {
                            Some(offer) => Json(offer).into_response(),
                            None => StatusCode::NOT_FOUND.into_response(),
                        }
                    }
                    CheckedOperation::Grade(a) => {
                        let response = db.field_feedback_after_use(
                            host,
                            actor.unwrap_or_default(),
                            &a.project,
                            Some(&a),
                            DaemonState::now_secs,
                            check,
                        )?;
                        applied(response.is_some_and(|r| r.invitation.is_some()))
                    }
                    CheckedOperation::Grant(g) => {
                        applied(db.grant_field_memory(host, &g, DaemonState::now_secs, check)?)
                    }
                    CheckedOperation::Entry(MemoryAction::Write(w)) => Json(
                        db.write_field_memory(host, actor, &w, DaemonState::now_secs, check)?,
                    )
                    .into_response(),
                    CheckedOperation::Entry(MemoryAction::Search(q)) => {
                        match db.search_field_memory(
                            host,
                            actor,
                            &q,
                            DaemonState::now_secs,
                            check,
                        )? {
                            Some(page) => Json(page).into_response(),
                            None => StatusCode::NOT_FOUND.into_response(),
                        }
                    }
                    CheckedOperation::Entry(MemoryAction::Read(r)) => {
                        match db.read_field_memory(host, actor, &r, DaemonState::now_secs, check)? {
                            Some(row) => Json(row).into_response(),
                            None => StatusCode::NOT_FOUND.into_response(),
                        }
                    }
                })
            }),
        }
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
}

fn applied(ok: bool) -> Response {
    if ok {
        Json(serde_json::json!({"applied":true})).into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_actions_match_the_cli_for_person_and_pass_requests() {
        for case in include_str!("../../vapor-proto/fixtures/field-memory-actions.txt").lines() {
            let (op, rest) = case.split_once(' ').unwrap();
            let (expected, body) = rest.split_once(' ').unwrap();
            let person: &RawValue = serde_json::from_str(body).unwrap();
            let pass: PassRequest =
                serde_json::from_str(&format!(r#"{{"capability":"fixture","request":{body}}}"#))
                    .unwrap();
            for request in [person, pass.request.as_ref()] {
                let result = entry(op, request);
                match expected {
                    "ok" => assert!(result.is_ok(), "{case}"),
                    "reject" => assert_eq!(result.err(), Some(StatusCode::BAD_REQUEST), "{case}"),
                    _ => panic!("Unknown case {case}"),
                }
            }
        }
        for op in ["grant", "revoke", "unknown"] {
            let body: &RawValue = serde_json::from_str("{}").unwrap();
            assert_eq!(entry(op, body).err(), Some(StatusCode::NOT_FOUND));
        }
    }
}
