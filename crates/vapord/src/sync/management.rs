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
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Serialize;
use serde_json::{Value, json};
use vapor_store::VaporStore;
use vapor_store::replication::{
    UPLOADS_CHANGED, UPLOADS_ENCRYPTED, UPLOADS_MOVED, UPLOADS_UNLINKED, UploadKind, UploadPreview,
};

#[derive(Default, Clone, Serialize)]
pub(crate) struct Activity {
    pub enabled: bool,
    pub relay_enabled: bool,
    pub relay_content: bool,
    pub last_pull_secs: Option<u64>,
    pub transfer_problem: Option<&'static str>,
    pub push_problem: Option<&'static str>,
}

pub(crate) fn management(state: DaemonState) -> Router<DaemonState> {
    Router::new()
        .route("/sync/status", get(status))
        .route("/sync/uploads", get(preview).post(choose))
        .route("/sync/uploads/pause", post(pause))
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
struct UploadChoice {
    revision: String,
    queued: Vec<UploadKind>,
    future: Vec<UploadKind>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

async fn preview(State(state): State<DaemonState>) -> Response {
    reviewed(state, VaporStore::sync_upload_preview).await
}

/// Run one upload review call and name the cause of a failure by its code.
async fn reviewed(
    state: DaemonState,
    work: impl FnOnce(&VaporStore) -> Result<UploadPreview, String> + Send + 'static,
) -> Response {
    let wake = state.clone();
    let done =
        crate::blocking::run(move || work(&state.vapor_store().map_err(|e| e.to_string())?)).await;
    match done.unwrap_or_else(|_| Err(String::new())) {
        Ok(view) => {
            // An upload change can make a held answer choice local and its Mission due.
            wake.mission_wake().notify_one();
            Json(view).into_response()
        }
        Err(error) => {
            let (status, code) = refusal(&error);
            (status, Json(json!({ "code": code }))).into_response()
        }
    }
}

/// Name the cause of a refused choice so the caller can say what to do next.
/// The code is the entire reply. Store and SQLite error text stays here.
fn refusal(error: &str) -> (StatusCode, &'static str) {
    match error {
        UPLOADS_CHANGED => (StatusCode::CONFLICT, "stale"),
        UPLOADS_UNLINKED => (StatusCode::CONFLICT, "unlinked"),
        UPLOADS_ENCRYPTED => (StatusCode::GONE, "encrypted"),
        UPLOADS_MOVED => (StatusCode::SERVICE_UNAVAILABLE, "moved"),
        _ => (StatusCode::SERVICE_UNAVAILABLE, "busy"),
    }
}

const UPLOADS_UNREADABLE: &str = "Vapor could not read the upload choices. Try again.";

/// Status names a missing preview with one of the store's fixed sentences,
/// or with a sentence that carries no store or SQLite text.
fn preview_problem(error: &str) -> &'static str {
    [
        UPLOADS_CHANGED,
        UPLOADS_UNLINKED,
        UPLOADS_ENCRYPTED,
        UPLOADS_MOVED,
    ]
    .into_iter()
    .find(|known| *known == error)
    .unwrap_or(UPLOADS_UNREADABLE)
}

// An approval replaces the entire choice for this account. An old queue
// view cannot grant access to records that arrived in the meantime: the
// choice is accepted for the edits that view counted, and a later record
// follows the future set or waits for the next review.
async fn choose(State(state): State<DaemonState>, Json(choice): Json<UploadChoice>) -> Response {
    let unique = |items: &[UploadKind]| {
        items.len() <= 3
            && items
                .iter()
                .enumerate()
                .all(|(i, kind)| !items[..i].contains(kind))
    };
    if !unique(&choice.queued)
        || !unique(&choice.future)
        || choice.revision.len() != 64
        || !choice
            .revision
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let reply = reviewed(state.clone(), move |store| {
        store.set_sync_uploads(&choice.revision, &choice.queued, &choice.future)
    })
    .await;
    if reply.status() == StatusCode::OK {
        state.sync_wake().notify_one();
    }
    reply
}

// Pausing must work even when edits arrive faster than the person can
// review them. An already submitted request may finish.
async fn pause(State(state): State<DaemonState>, Json(_): Json<Empty>) -> Response {
    reviewed(state, VaporStore::pause_sync_uploads).await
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
    with_store(state.clone(), move |store| {
        let queue = store.sync_queue_status()?;
        // A preview that cannot be read must not hide the queue and its issues.
        let (uploads, uploads_problem) = match store.sync_upload_preview() {
            Ok(view) => (Some(view), None),
            Err(error) => (None, Some(preview_problem(&error))),
        };
        let mut issues = store.sync_issues_after(page.after, 101)?;
        let next_after = (issues.len() > 100).then(|| issues[99].local_seq);
        issues.truncate(100);
        let mut questions = store.unresolved_answers(page.questions_after.as_deref(), 101)?;
        let next_question_after =
            (questions.len() > 100).then(|| questions[99].question_id.clone());
        questions.truncate(100);
        // A failed upload preview does not stop the independent live relay.
        // Read the same cutoff as a send. A failed read leaves the launch
        // choice intact and reports unknown until the store is available.
        let activity = state.sync_activity().clone();
        let mut reported = json!(activity);
        if activity.relay_content {
            reported["relay_content"] = json!(store.legacy_content_allowed().ok());
        }
        Ok(Json(json!({
            "activity": reported, "queue": queue,
            "uploads": uploads, "uploads_problem": uploads_problem,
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
    async fn upload_review_is_private_and_covers_only_the_previewed_queue() {
        let state = DaemonState::new(Default::default(), None, None);
        let app = crate::http::router_with_auth(state.clone(), Some("person".into()));
        let relay = crate::http::relay_router(state.clone());
        let db = state.vapor_store().unwrap();
        let post = |n| {
            db.forum_post(
                "private-folder",
                None,
                "private-title",
                "author",
                "private-body",
                n,
            )
            .unwrap()
        };
        post(1);
        let request = |token: &str, data: Option<&Value>| {
            let req = if data.is_some() {
                Request::post("/v2/sync/uploads")
            } else {
                Request::get("/v2/sync/uploads")
            };
            req.header("host", "localhost")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(data.map_or_else(Body::empty, |value| Body::from(value.to_string())))
                .unwrap()
        };
        async fn read(r: axum::response::Response) -> Value {
            assert_eq!(r.status(), StatusCode::OK);
            assert_eq!(r.headers()["cache-control"], "no-store");
            let data: Value =
                serde_json::from_slice(&to_bytes(r.into_body(), 8192).await.unwrap()).unwrap();
            assert!(!data.to_string().contains("private-"));
            data
        }
        let before = read(app.clone().oneshot(request("person", None)).await.unwrap()).await;
        assert!(before["account"].is_null());
        db.bind_sync_account("https://relay.invalid/", "owner")
            .unwrap();
        let preview = read(app.clone().oneshot(request("person", None)).await.unwrap()).await;
        assert_eq!(preview["account"], "owner");
        assert_ne!(before["revision"], preview["revision"]);
        let choice = json!({"revision":preview["revision"],"queued":["forum"],"future":[]});
        for body in [None, Some(&choice)] {
            assert_eq!(
                app.clone()
                    .oneshot(request("wrong", body))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::UNAUTHORIZED
            );
            let mut browser = request("person", body);
            browser
                .headers_mut()
                .insert("origin", "http://localhost".parse().unwrap());
            assert_eq!(
                app.clone().oneshot(browser).await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
            assert!(
                !relay
                    .clone()
                    .oneshot(request("person", body))
                    .await
                    .unwrap()
                    .status()
                    .is_success()
            );
        }
        // A choice covers the edits its preview counted. Later edits wait.
        post(2);
        let updated = read(
            app.clone()
                .oneshot(request("person", Some(&choice)))
                .await
                .unwrap(),
        )
        .await;
        let forum = updated["categories"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["category"] == "forum")
            .unwrap();
        assert_eq!(forum["queued"], 4);
        assert_eq!(forum["approved"], 2);
        assert_eq!(forum["future"], false);
        let bad = json!({"revision":updated["revision"],"queued":["forum"],"future":["unknown"]});
        assert!(
            app.clone()
                .oneshot(request("person", Some(&bad)))
                .await
                .unwrap()
                .status()
                .is_client_error()
        );
        let pause = |token: &str, body: Value| {
            let mut req = request(token, Some(&body));
            *req.uri_mut() = "/v2/sync/uploads/pause".parse().unwrap();
            req
        };
        let mut browser = pause("person", json!({}));
        browser
            .headers_mut()
            .insert("origin", "http://localhost".parse().unwrap());
        for req in [browser, pause("wrong", json!({})), pause("person", choice)] {
            assert!(
                app.clone()
                    .oneshot(req)
                    .await
                    .unwrap()
                    .status()
                    .is_client_error()
            );
        }
        assert!(
            !relay
                .oneshot(pause("person", json!({})))
                .await
                .unwrap()
                .status()
                .is_success()
        );
        assert!(db.has_approved_ops().unwrap());
        // A pending pause always wins, even when the preview went stale.
        post(3);
        let stopped = read(
            app.clone()
                .oneshot(pause("person", json!({})))
                .await
                .unwrap(),
        )
        .await;
        assert!(!db.has_approved_ops().unwrap());
        let stale = json!({"revision":updated["revision"],"queued":["forum"],"future":["forum"]});
        assert_eq!(
            app.oneshot(request("person", Some(&stale)))
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        assert!(
            stopped["categories"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["approved"] == 0 && row["future"] == false)
        );
    }

    // spec[verify sync.sealed.companion-cutover]
    #[tokio::test]
    async fn status_reads_a_signed_cutover_even_before_the_next_relay_send() {
        let r = review(Some("owner"));
        r.state.sync_activity().relay_enabled = true;
        r.state.sync_activity().relay_content = true;
        assert_eq!(r.status().await.1["activity"]["relay_content"], true);
        r.sql("INSERT INTO _vapor_meta(key,value) VALUES ('sync_legacy_off','1')");
        let (status, page) = r.status().await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(page["uploads"]["legacy_off"], true);
        assert_eq!(page["activity"]["relay_content"], false);
    }

    /// A daemon over a database file, so a test can change what the store reads.
    struct Review {
        dir: tempfile::TempDir,
        state: DaemonState,
        app: Router,
    }

    fn review(account: Option<&str>) -> Review {
        let dir = tempfile::tempdir().unwrap();
        let state = DaemonState::new(
            Default::default(),
            Some(dir.path().join("state.json")),
            None,
        );
        let db = state.vapor_store().unwrap();
        db.forum_post("project", None, "topic", "author", "private text", 1)
            .unwrap();
        if let Some(account) = account {
            db.bind_sync_account("https://relay.invalid/", account)
                .unwrap();
        }
        let app = crate::http::router_with_auth(state.clone(), Some("person".into()));
        Review { dir, state, app }
    }

    impl Review {
        fn sql(&self, statement: &str) {
            vapor_store::sqlite_ffi::SqliteConn::open_file(&self.state.database_path().unwrap())
                .unwrap()
                .execute(statement, &[])
                .unwrap();
        }

        // Windows refuses to move an open database, so the case cannot arise there.
        fn move_database(&self) -> bool {
            let path = self.state.database_path().unwrap();
            std::fs::rename(&path, self.dir.path().join("moved.db")).is_ok()
        }

        async fn call(
            &self,
            request: axum::http::request::Builder,
            body: Body,
        ) -> (StatusCode, Value) {
            let request = request
                .header("host", "localhost")
                .header("authorization", "Bearer person")
                .header("content-type", "application/json")
                .body(body)
                .unwrap();
            let reply = self.app.clone().oneshot(request).await.unwrap();
            let status = reply.status();
            let bytes = to_bytes(reply.into_body(), 16384).await.unwrap();
            (
                status,
                serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            )
        }

        async fn revision(&self) -> Value {
            let (status, view) = self
                .call(Request::get("/v2/sync/uploads"), Body::empty())
                .await;
            assert_eq!(status, StatusCode::OK);
            view["revision"].clone()
        }

        async fn choose(&self, revision: &Value) -> (StatusCode, Value) {
            let choice = json!({"revision":revision,"queued":["forum"],"future":[]});
            self.call(
                Request::post("/v2/sync/uploads"),
                Body::from(choice.to_string()),
            )
            .await
        }

        async fn status(&self) -> (StatusCode, Value) {
            self.call(Request::get("/v2/sync/status"), Body::empty())
                .await
        }
    }

    #[tokio::test]
    async fn a_choice_on_a_withdrawn_preview_is_refused_as_stale() {
        let review = review(Some("owner"));
        let revision = review.revision().await;
        review
            .state
            .vapor_store()
            .unwrap()
            .pause_sync_uploads()
            .unwrap();
        assert_eq!(
            review.choose(&revision).await,
            (StatusCode::CONFLICT, json!({"code":"stale"}))
        );
    }

    #[tokio::test]
    async fn a_choice_without_a_verified_destination_is_refused_as_unlinked() {
        let review = review(None);
        let revision = review.revision().await;
        assert_eq!(
            review.choose(&revision).await,
            (StatusCode::CONFLICT, json!({"code":"unlinked"}))
        );
    }

    // spec[verify sync.sealed.companion-cutover]
    #[tokio::test]
    async fn a_choice_after_the_encrypted_cutover_is_refused_as_encrypted() {
        let review = review(Some("owner"));
        review.sql("INSERT INTO _vapor_meta(key,value) VALUES ('sync_legacy_off','1')");
        let revision = review.revision().await;
        assert_eq!(
            review.choose(&revision).await,
            (StatusCode::GONE, json!({"code":"encrypted"}))
        );
    }

    #[tokio::test]
    async fn a_choice_on_a_moved_database_is_refused_as_moved() {
        let review = review(Some("owner"));
        let revision = review.revision().await;
        if !review.move_database() {
            return;
        }
        assert_eq!(
            review.choose(&revision).await,
            (StatusCode::SERVICE_UNAVAILABLE, json!({"code":"moved"}))
        );
        // A preview and a pause name the same cause, so the CLI can say to restart.
        let moved = (StatusCode::SERVICE_UNAVAILABLE, json!({"code":"moved"}));
        assert_eq!(
            review
                .call(Request::get("/v2/sync/uploads"), Body::empty())
                .await,
            moved
        );
        assert_eq!(
            review
                .call(Request::post("/v2/sync/uploads/pause"), Body::from("{}"))
                .await,
            moved
        );
    }

    #[tokio::test]
    async fn a_store_failure_during_a_choice_is_reported_as_busy() {
        let review = review(Some("owner"));
        let revision = review.revision().await;
        review.sql("DROP TABLE _vapor_upload_grant");
        assert_eq!(
            review.choose(&revision).await,
            (StatusCode::SERVICE_UNAVAILABLE, json!({"code":"busy"}))
        );
    }

    #[tokio::test]
    async fn an_accepted_choice_wakes_the_sync_loop() {
        use futures_util::FutureExt;
        let review = review(Some("owner"));
        let revision = review.revision().await;
        assert!(review.state.sync_wake().notified().now_or_never().is_none());
        // A choice or a pause can make a waiting Mission due at once.
        let missions = || review.state.mission_wake().notified().now_or_never();
        while missions().is_some() {}
        assert_eq!(review.choose(&revision).await.0, StatusCode::OK);
        assert!(review.state.sync_wake().notified().now_or_never().is_some());
        assert!(missions().is_some());
        assert!(missions().is_none());
        let paused = review
            .call(Request::post("/v2/sync/uploads/pause"), Body::from("{}"))
            .await;
        assert_eq!(paused.0, StatusCode::OK);
        assert!(missions().is_some());
    }

    #[tokio::test]
    async fn status_reports_the_queue_when_the_upload_preview_fails() {
        let broken = review(Some("owner"));
        broken.state.sync_activity().relay_enabled = true;
        broken.state.sync_activity().relay_content = true;
        broken.sql("DROP TABLE _vapor_upload_grant");
        let (status, page) = broken.status().await;
        assert_eq!(status, StatusCode::OK);
        assert!(page["uploads"].is_null());
        assert_eq!(page["uploads_problem"], UPLOADS_UNREADABLE);
        assert_eq!(page["queue"]["pending"], 2);
        assert!(!page.to_string().contains("_vapor_upload_grant"));
        // Live content can leave even when the separate upload preview fails.
        assert_eq!(page["activity"]["relay_content"], true);
        broken.sql("INSERT INTO _vapor_meta(key,value) VALUES ('sync_legacy_off','1')");
        assert_eq!(broken.status().await.1["activity"]["relay_content"], false);

        let moved = review(Some("owner"));
        moved.state.sync_activity().relay_enabled = true;
        moved.state.sync_activity().relay_content = true;
        let (status, page) = moved.status().await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(page["uploads"]["account"], "owner");
        assert!(page["uploads_problem"].is_null());
        if !moved.move_database() {
            return;
        }
        let (status, page) = moved.status().await;
        assert_eq!(status, StatusCode::OK);
        assert!(page["uploads"].is_null());
        assert_eq!(page["uploads_problem"], UPLOADS_MOVED);
        assert_eq!(page["queue"]["pending"], 2);
        assert_eq!(page["activity"].get("relay_content"), Some(&Value::Null));
        assert!(moved.state.sync_activity().relay_content);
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
        assert_eq!(result["activity"]["relay_enabled"], false);
        assert_eq!(result["activity"]["relay_content"], false);
        assert!(result["uploads"]["account"].is_null());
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
