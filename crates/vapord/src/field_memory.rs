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
    use axum::body::{Body, to_bytes};
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use vapor_providers::mission_receipts;

    // spec[ref field.memory.access] spec[ref field.memory.record]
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

    async fn post(
        router: &Router,
        path: &str,
        bearer: Option<&str>,
        content: &str,
    ) -> (StatusCode, Option<HeaderValue>, Value) {
        post_as(router, Some("localhost"), path, bearer, content).await
    }

    /// The relay agent builds its requests in this process, without a `Host`.
    async fn post_as(
        router: &Router,
        host: Option<&str>,
        path: &str,
        bearer: Option<&str>,
        content: &str,
    ) -> (StatusCode, Option<HeaderValue>, Value) {
        let mut req = axum::http::Request::builder()
            .method("POST")
            .uri(path)
            .header("content-type", "application/json");
        if let Some(host) = host {
            req = req.header("host", host);
        }
        if let Some(b) = bearer {
            req = req.header("authorization", format!("Bearer {b}"));
        }
        let r = router
            .clone()
            .oneshot(req.body(Body::from(content.to_owned())).unwrap())
            .await
            .unwrap();
        let status = r.status();
        let cache = r.headers().get(header::CACHE_CONTROL).cloned();
        let data = to_bytes(r.into_body(), 32 * 1024).await.unwrap();
        (
            status,
            cache,
            serde_json::from_slice(&data).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn a_pass_uses_its_own_capability_and_grant_on_local_field_routes() {
        let home = tempfile::tempdir().unwrap();
        let state =
            DaemonState::new(Default::default(), None, None).with_home_dir(home.path().to_owned());
        state.set_local_token("fixture-owner".into());
        let db = state.vapor_store().unwrap();
        let host = &state.host_id().0;
        let now = DaemonState::now_secs();
        let command=serde_json::from_value(json!({"host":host,"mission_id":"reader","request_id":"create","expected_revision":0,
            "action":{"kind":"create","brief":{"title":"Check fixture","project":"books","cwd":home.path(),"instructions":"Read fixture",
            "work_class":"routine","daily_microfuel":0,"capacity_microfuel":100,"estimate_microfuel":10,"wake":{"kind":"at","at_secs":now}}}})).unwrap();
        db.mission_command(host, &command, now).unwrap();
        let run = db.mission_admit(host, now).unwrap().unwrap().id;
        assert!(db.mission_claim_launch(host, &run).unwrap());
        mission_receipts::prepare(home.path(), &run).unwrap();
        let cap = mission_receipts::capability(home.path(), &run).unwrap();
        let grant = json!({"project":"books","run_id":run,"scope":"notes","readable":[],"quotes":[],"allow_firsthand":true,
            "allow_claims":false,"max_writes":1,"expires_at":now+120,"retain_until":now+300,
            "disclosure":{"purpose":"review","records":["observation/blue#r1"],"quotes":[],"expires_at":now+90}});
        let write = json!({"project":"books","scope":"notes","operation_id":"first","reference":"observation/blue","expected_revision":0,
            "body":{"kind":"observation","text":"blue jacket","source":{"kind":"firsthand"}}});
        let read = json!({"project":"books","reference":"observation/blue#r1"});
        let owner = Some("fixture-owner");
        let app = crate::http::router(state.clone());
        let relay = crate::http::relay_router(state.clone());
        let wrap = |key: &str, r: &Value| json!({"capability":key,"request":r}).to_string();
        let read_route = format!("/v1/missions/passes/{run}/field/read");
        let write_route = format!("/v1/missions/passes/{run}/field/write");
        let pgrant = "/v1/field/memory/grant";
        assert_eq!(
            post_as(&relay, None, pgrant, owner, &grant.to_string())
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            post_as(&relay, None, &read_route, None, &wrap(&cap, &read))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            post(&app, pgrant, None, &grant.to_string()).await.0,
            StatusCode::UNAUTHORIZED
        );
        let duplicate =
            write
                .to_string()
                .replacen("\"project\":", "\"project\":\"another\",\"project\":", 1);
        let response = post(&app, "/v1/field/memory/write", owner, &duplicate).await;
        assert_eq!(response.0, StatusCode::BAD_REQUEST);
        assert_eq!(response.2, Value::Null);
        let oversized = format!(r#"{{"extra":"{}"}}"#, "x".repeat(32 * 1024));
        assert_eq!(
            post(&app, "/v1/field/memory/write", owner, &oversized)
                .await
                .0,
            StatusCode::PAYLOAD_TOO_LARGE
        );
        // An active pass with its own capability still needs the person's specific grant.
        let denied = post(&app, &write_route, None, &wrap(&cap, &write)).await;
        assert_eq!(denied.2, json!({"status":"unavailable"}));
        // Register a synthetic protected value only in this test daemon's memory store.
        const PROTECTED: &str = "review-bound-forest-observation-example-42";
        state.set_connections(true);
        assert!(
            state
                .with_forum_quote_check(|check| check(PROTECTED))
                .unwrap()
        );
        let registration = json!({"name":"fixture","kind":"bearer","hosts":["fixture.example"],"about":"Test field",
            "value_b64":"cmV2aWV3LWJvdW5kLWZvcmVzdC1vYnNlcnZhdGlvbi1leGFtcGxlLTQy"});
        assert!(
            post(
                &app,
                "/v2/connections/add",
                owner,
                &registration.to_string()
            )
            .await
            .0
            .is_success()
        );
        assert!(
            !state
                .with_forum_quote_check(|check| check(PROTECTED))
                .unwrap()
        );
        let mut protected_grant = grant.clone();
        protected_grant["disclosure"]["purpose"] = json!(PROTECTED);
        let refused = post(&app, pgrant, owner, &protected_grant.to_string()).await;
        assert_eq!(refused.0, StatusCode::NOT_FOUND);
        assert_eq!(refused.2, Value::Null);
        assert_eq!(refused.1.unwrap(), "no-store");
        assert_eq!(
            post(&app, pgrant, owner, &grant.to_string()).await.2,
            json!({"applied":true})
        );
        assert_eq!(
            post(&app, &write_route, None, &wrap("incorrect", &write))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        let stored = post(&app, &write_route, None, &wrap(&cap, &write)).await;
        assert_eq!(stored.2["status"], "saved");
        let missing_purpose = post(&app, &read_route, None, &wrap(&cap, &read)).await;
        assert_eq!(missing_purpose.0, StatusCode::NOT_FOUND);
        assert_eq!(missing_purpose.2, Value::Null);
        let mut for_review = read.clone();
        for_review["purpose"] = json!("review");
        let current = post(&app, &read_route, None, &wrap(&cap, &for_review)).await;
        assert_eq!(current.1.unwrap(), "no-store");
        assert_eq!(current.2["body"]["text"], "blue jacket");
        assert_eq!(current.2["producing_pass"], run);
        let search_route = format!("/v1/missions/passes/{run}/field/search");
        let mut q = json!({"project":"books","pins":["observation/blue#r1","observation/unknown#r1","claim/other#r1"],"text":"BLUE","purpose":"review"});
        assert_eq!(
            post_as(&relay, None, &search_route, None, &wrap(&cap, &q))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            post_as(
                &relay,
                None,
                "/v1/field/memory/search",
                owner,
                &q.to_string()
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            post(&app, &search_route, None, &wrap("incorrect", &q))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        let page = post(&app, &search_route, None, &wrap(&cap, &q)).await;
        assert_eq!(page.1.unwrap(), "no-store");
        assert_eq!(page.2, json!({"rows":[current.2],"next_offset":2}));
        q["purpose"] = json!("other");
        assert_eq!(
            post(&app, &search_route, None, &wrap(&cap, &q)).await.0,
            StatusCode::NOT_FOUND
        );
        q["purpose"] = json!("review");

        assert_eq!(
            post(&app, "/v1/field/memory/read", owner, &read.to_string())
                .await
                .2,
            current.2
        );
        let feedback = json!({"project":"books"});
        let coverage = "/v1/field/feedback/coverage";
        let enrollment = "/v1/field/feedback/enroll";
        let offer = format!("/v1/missions/passes/{run}/field/offer");
        let grade = format!("/v1/missions/passes/{run}/field/grade");
        let policy = json!({"project":"books","mode":"intensive","until":now+60});
        assert_eq!(
            post(&app, coverage, owner, &feedback.to_string()).await.2["eligible_passes"],
            0
        );
        assert_eq!(
            post_as(&relay, None, enrollment, owner, &policy.to_string())
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            post(&app, enrollment, None, &policy.to_string()).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            post(&app, enrollment, owner, &policy.to_string()).await.0,
            StatusCode::OK
        );
        q["lookup_id"] = json!("a".repeat(32));
        for offset in [0, 2, 0] {
            q["offset"] = json!(offset);
            assert_eq!(
                post(&app, &search_route, None, &wrap(&cap, &q)).await.0,
                StatusCode::OK
            );
        }
        assert_eq!(
            post(&app, &offer, None, &wrap("wrong", &feedback)).await.0,
            StatusCode::FORBIDDEN
        );
        let invited = post(&app, &offer, None, &wrap(&cap, &feedback)).await.2;
        assert_eq!(invited["invitation"]["lookup_id"], q["lookup_id"]);
        assert_eq!(invited["invitation"]["result_count"], 1);
        assert_eq!(
            post(&app, &offer, None, &wrap(&cap, &feedback)).await.2,
            invited
        );
        let mut judgment = json!({"project":"books","receipt_id":invited["invitation"]["receipt_id"],"response":{"kind":"grade","usefulness":"helpful","rank":2,"evidence":"supported"}});
        assert_eq!(
            post(&app, &grade, None, &wrap(&cap, &judgment)).await.0,
            StatusCode::NOT_FOUND
        );
        judgment["response"]["rank"] = json!(1);
        for _ in 0..2 {
            assert_eq!(
                post(&app, &grade, None, &wrap(&cap, &judgment)).await.2,
                json!({"applied":true})
            );
        }
        let totals = post(&app, coverage, owner, &feedback.to_string()).await.2;
        for key in [
            "eligible_passes",
            "eligible_lookups",
            "sampled",
            "answered",
            "returned",
        ] {
            assert_eq!(totals[key], 1, "{key}");
        }
        assert_eq!(totals["cited"], Value::Null);
        assert_eq!(totals["grade_microfuel"], Value::Null);
        let revoke = json!({"project":"books","run_id":run});
        assert_eq!(
            post(&app, "/v1/field/memory/revoke", owner, &revoke.to_string())
                .await
                .2,
            json!({"applied":true})
        );
        assert_eq!(
            post(&app, &grade, None, &wrap(&cap, &judgment)).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            post(
                &app,
                enrollment,
                owner,
                &json!({"project":"books","mode":"off"}).to_string()
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            post(&app, coverage, owner, &feedback.to_string()).await.2["eligible_lookups"],
            0
        );
        let withdrawal = post(&app, &search_route, None, &wrap(&cap, &q)).await;
        assert_eq!(withdrawal.0, StatusCode::NOT_FOUND);
        assert_eq!(withdrawal.2, Value::Null);
        let lost = post(&app, &read_route, None, &wrap(&cap, &for_review)).await;
        assert_eq!(lost.0, StatusCode::NOT_FOUND);
        assert_eq!(lost.2, Value::Null);
        assert_eq!(lost.1.unwrap(), "no-store");
    }
}
