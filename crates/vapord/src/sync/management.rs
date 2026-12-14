// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The local person can inspect and recover queued edits. Never serve queue
//! contents to a linked device, a session, a browser page, or a remote host.
use super::DaemonState;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::StatusCode,
    middleware,
    routing::{get, post},
};
use serde::Serialize;
use serde_json::{Value, json};
use vapor_store::VaporStore;

#[derive(Default, Clone, Serialize)]
pub(crate) struct Activity {
    pub enabled: bool,
    pub last_pull_secs: Option<u64>,
    pub transfer_problem: Option<&'static str>,
    pub push_problem: Option<&'static str>,
}

pub(crate) fn management(state: DaemonState) -> Router<DaemonState> {
    Router::new()
        .route("/sync/status", get(status))
        .route("/sync/issues/{seq}", get(export))
        .route("/sync/issues/{seq}/retry", post(retry))
        .route("/sync/answers", post(answers))
        .route("/sync/select-answer", post(select_answer))
        .layer(DefaultBodyLimit::max(8192))
        .route_layer(middleware::from_fn_with_state(
            state,
            crate::local_auth::person_only,
        ))
}

async fn with_store<T: Send + 'static>(
    state: DaemonState,
    work: impl FnOnce(&VaporStore) -> Result<T, String> + Send + 'static,
) -> Result<T, StatusCode> {
    crate::blocking::run(move || work(&state.vapor_store().map_err(|e| e.to_string())?))
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    #[serde(default)]
    after: i64,
    questions_after: Option<String>,
}

async fn status(
    State(state): State<DaemonState>,
    Query(page): Query<Page>,
) -> Result<Json<Value>, StatusCode> {
    if page.after < 0
        || page
            .questions_after
            .as_ref()
            .is_some_and(|s| s.is_empty() || s.len() > 1024)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let activity = state.sync_activity().clone();
    with_store(state, move |store| {
        let queue = store.sync_queue_status()?;
        let mut issues = store.sync_issues_after(page.after, 101)?;
        let next_after = (issues.len() > 100).then(|| issues[99].local_seq);
        issues.truncate(100);
        let mut questions = store.unresolved_answers(page.questions_after.as_deref(), 101)?;
        let next_question_after =
            (questions.len() > 100).then(|| questions[99].question_id.clone());
        questions.truncate(100);
        Ok(Json(json!({
            "activity": activity, "queue": queue,
            "issues": issues, "next_after": next_after,
            "unresolved_answers": questions, "next_question_after": next_question_after
        })))
    })
    .await
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Question {
    project: String,
    question_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    project: String,
    question_id: String,
    expected_id: String,
    expected_version: String,
    chosen_id: String,
}

async fn answers(
    State(state): State<DaemonState>,
    Json(q): Json<Question>,
) -> Result<Json<vapor_store::forum_answers::ForumAnswerState>, StatusCode> {
    with_store(state, move |db| {
        Ok(db.forum_answer_state(&q.project, &q.question_id))
    })
    .await?
    .map(Json)
    .map_err(|e| {
        if e == "question not found" {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        }
    })
}

async fn select_answer(
    State(state): State<DaemonState>,
    Json(q): Json<Choice>,
) -> Result<Json<vapor_store::forum_answers::ForumAnswerState>, StatusCode> {
    if [&q.expected_id, &q.expected_version, &q.chosen_id]
        .into_iter()
        .any(|id| {
            id.len() != 64
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let answer = with_store(state.clone(), move |db| {
        Ok(db.forum_select_answer(
            &q.project,
            &q.question_id,
            &q.expected_id,
            &q.expected_version,
            &q.chosen_id,
            DaemonState::now_secs(),
        ))
    })
    .await?
    .map_err(|_| StatusCode::CONFLICT)?;
    state.sync_wake().notify_one();
    state.mission_wake().notify_one();
    Ok(Json(answer))
}

async fn retry(
    State(state): State<DaemonState>,
    Path(seq): Path<i64>,
) -> Result<Json<Value>, StatusCode> {
    if seq <= 0 {
        return Err(StatusCode::BAD_REQUEST);
    }
    if !with_store(state.clone(), move |db| db.retry_sync_issue(seq)).await? {
        return Err(StatusCode::CONFLICT);
    }
    state.sync_wake().notify_one();
    Ok(Json(json!({ "requeued": seq })))
}

async fn export(
    State(state): State<DaemonState>,
    Path(seq): Path<i64>,
) -> Result<Json<vapor_proto::SyncOp>, StatusCode> {
    if seq <= 0 {
        return Err(StatusCode::BAD_REQUEST);
    }
    with_store(state, move |db| db.export_sync_issue(seq))
        .await?
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;

    // spec[verify ui.local.origin-check+2]
    #[tokio::test]
    async fn a_private_answer_choice_requires_a_current_version_and_local_authority() {
        let state = DaemonState::new(Default::default(), None, None);
        let app = crate::http::router_with_auth(state.clone(), Some("person".into()));
        let relay = crate::http::relay_router(state.clone());
        let db = state.vapor_store().unwrap();
        let other = VaporStore::open_in_memory("peer").unwrap();
        let question = db
            .forum_ask_question(
                "demo",
                vapor_proto::ForumQuestionAudience::Owner,
                "agent",
                "Which color?",
                1,
            )
            .unwrap()
            .id;
        let change = |op: vapor_proto::SyncOp, seq| {
            let mut env = op.envelope;
            let clocks = env
                .as_object_mut()
                .unwrap()
                .remove("_col_hlcs")
                .unwrap_or(json!({}));
            serde_json::from_value(json!({
                "serverSeq":seq,"namespace":op.namespace,"table":op.table,"pk":op.pk,
                "op":op.op,"hlc":op.hlc,"fence":op.fence,"envelope":env,"colHlcs":clocks
            }))
            .unwrap()
        };
        other
            .apply_remote_changes(&[change(db.pending_outbox_ops(1).unwrap().remove(0), 1)], 1)
            .unwrap();
        db.forum_answer_question(&question, "owner", "blue", false, 2)
            .unwrap();
        other
            .forum_answer_question(&question, "peer", "green", false, 3)
            .unwrap();
        let changes = other
            .pending_outbox_ops(10)
            .unwrap()
            .into_iter()
            .enumerate()
            .map(|(n, o)| change(o, n + 2))
            .collect::<Vec<_>>();
        db.apply_remote_changes(&changes, 3).unwrap();
        let call = |name: &str, token: &str, body: &Value| {
            Request::post(format!("/v2/sync/{name}"))
                .header("host", "localhost")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(body.to_string()))
                .unwrap()
        };
        let status = |tail: &str| {
            Request::get(format!("/v2/sync/status{tail}"))
                .header("host", "localhost")
                .header("authorization", "Bearer person")
                .body(Body::empty())
                .unwrap()
        };
        async fn value(r: axum::response::Response) -> Value {
            assert_eq!(r.status(), StatusCode::OK);
            serde_json::from_slice(&to_bytes(r.into_body(), 16384).await.unwrap()).unwrap()
        }
        let page = value(app.clone().oneshot(status("")).await.unwrap()).await;
        let q = json!({"project":"demo","question_id":question});
        assert_eq!(page["unresolved_answers"], json!([q]));
        assert!(!page.to_string().contains("green"));
        let next = value(
            app.clone()
                .oneshot(status(&format!("?questions_after={question}")))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(next["unresolved_answers"], json!([]));
        let list = value(
            app.clone()
                .oneshot(call("answers", "person", &q))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(list["unresolved"], true);
        let revisions = list["revisions"].as_array().unwrap();
        assert_eq!(revisions.len(), 2);
        let chosen = &revisions
            .iter()
            .find(|r| r["id"] != list["selected_id"])
            .unwrap()["id"];
        let mut selection = json!({"question_id":question,"project":"demo",
            "expected_id":list["selected_id"],"expected_version":"0".repeat(64),"chosen_id":chosen});
        for (endpoint, body) in [("answers", &q), ("select-answer", &selection)] {
            assert_eq!(
                app.clone()
                    .oneshot(call(endpoint, "wrong", body))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::UNAUTHORIZED
            );
            assert!(
                !relay
                    .clone()
                    .oneshot(call(endpoint, "person", body))
                    .await
                    .unwrap()
                    .status()
                    .is_success()
            );
        }
        assert_eq!(
            app.clone()
                .oneshot(call("select-answer", "person", &selection))
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        selection["expected_version"] = list["version"].clone();
        let selected = value(
            app.clone()
                .oneshot(call("select-answer", "person", &selection))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(selected["selected_id"], *chosen);
        assert_eq!(selected["unresolved"], false);
        let done = value(app.oneshot(status("")).await.unwrap()).await;
        assert_eq!(done["unresolved_answers"], json!([]));
    }

    // spec[verify ui.local.origin-check+2]
    #[tokio::test]
    async fn queue_is_local_private_and_disabled_by_default() {
        let state = DaemonState::new(Default::default(), None, None);
        let app = crate::http::router_with_auth(state.clone(), Some("person".into()));
        let relay = crate::http::relay_router(state.clone());
        let db = state.vapor_store().unwrap();
        db.forum_post("project", None, "topic", "author", "private text", 1)
            .unwrap();
        let request = |token: &str, path: &str| {
            Request::get(path)
                .header("host", "localhost")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap()
        };
        let path = "/v2/sync/status";
        let response = app.clone().oneshot(request("person", path)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");
        let body = to_bytes(response.into_body(), 16384).await.unwrap();
        let result: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(result["activity"]["enabled"], false);
        assert_eq!(result["queue"]["pending"], 2);
        assert!(!result.to_string().contains("private text"));
        for path in [path, "/v2/sync/issues/1"] {
            assert_eq!(
                app.clone()
                    .oneshot(request("wrong", path))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::UNAUTHORIZED
            );
            let mut page = request("person", path);
            page.headers_mut()
                .insert("origin", "http://localhost".parse().unwrap());
            assert_eq!(
                app.clone().oneshot(page).await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
            assert!(
                !relay
                    .clone()
                    .oneshot(request("person", path))
                    .await
                    .unwrap()
                    .status()
                    .is_success()
            );
        }
        let pending = "/v2/sync/issues/1";
        assert_eq!(
            app.clone()
                .oneshot(request("person", pending))
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        let mut again = request("person", "/v2/sync/issues/1/retry");
        *again.method_mut() = axum::http::Method::POST;
        again
            .headers_mut()
            .insert("content-type", "application/json".parse().unwrap());
        assert_eq!(
            app.clone().oneshot(again).await.unwrap().status(),
            StatusCode::CONFLICT
        );
        let seq = db
            .pending_outbox_ops(2)
            .unwrap()
            .into_iter()
            .find(|o| o.table == "posts")
            .unwrap()
            .local_seq;
        db.defer_oversize_op(seq).unwrap();
        let path = format!("/v2/sync/issues/{seq}");
        let export = app.clone().oneshot(request("person", &path)).await.unwrap();
        assert_eq!(export.status(), StatusCode::OK);
        let edit: vapor_proto::SyncOp =
            serde_json::from_slice(&to_bytes(export.into_body(), 16384).await.unwrap()).unwrap();
        assert_eq!(edit.envelope["body"], "private text");
        let mut retry = request("person", &format!("{path}/retry"));
        *retry.method_mut() = axum::http::Method::POST;
        retry
            .headers_mut()
            .insert("content-type", "application/json".parse().unwrap());
        assert_eq!(app.oneshot(retry).await.unwrap().status(), StatusCode::OK);
        assert_eq!(db.sync_queue_status().unwrap().deferred, 0);
    }
}
