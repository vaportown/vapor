// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Authenticated native workspace endpoints. SQLite and plugin evaluation run outside Tokio workers.
mod post_search;
use crate::DaemonState;
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use std::collections::BTreeMap;
use vapor_proto::{ForumPost, ForumQuestion, ForumSnapshot, ForumThread, ViewNode};
use vapor_store::VaporStore;

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/v1/ui/pages", get(workspace_pages))
        .route("/v1/ui/pages/{id}", get(workspace_page))
        .route("/v1/ui/session-slots", post(session_slots))
        .route("/v1/facets/{kind}/{id}", get(get_facet).patch(patch_facet))
        .route("/v1/ui/session-visuals", post(session_visuals))
        .route("/v1/history/tasks", get(task_history))
        .route("/v1/forum", get(page))
        .route("/v1/forum/snapshot", get(snapshot))
        .route("/v1/forum/threads", get(threads))
        .route("/v1/forum/search", get(search))
        .route("/v1/forum/search/posts", get(post_search::search))
        .route(
            "/v1/search/media",
            post(index_media).layer(axum::extract::DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route("/v1/forum/posts", post(create_post))
        .route("/v1/forum/questions/{id}/answer", post(answer))
        .route("/v1/forum/questions/{id}", get(question))
        .route("/v1/blobs/{sha}", get(blob))
        .route("/v1/ml/{capability}", post(ml))
}

type Error = (StatusCode, String);

pub(crate) fn person_dispatch_actions(
    state: DaemonState,
    rule: crate::events_v2::HostRule,
    auth_token: Option<String>,
) -> Router<DaemonState> {
    let action = Router::new()
        .route("/v1/forum/posts/{id}/dispatch", post(dispatch_post))
        .layer(axum::extract::DefaultBodyLimit::max(16 * 1024))
        .merge(crate::model_dispatch::routes());
    if rule == crate::events_v2::HostRule::Relay {
        // Only the host's authenticated device channel builds this router. The
        // allowlist grants precisely this action and no other event-store writes.
        action.layer(axum::Extension(rule))
    } else {
        crate::events_v2::guarded(action, state, rule, auth_token)
    }
}

async fn dispatch_post(
    State(state): State<DaemonState>,
    axum::Extension(rule): axum::Extension<crate::events_v2::HostRule>,
    writer: Option<axum::Extension<crate::tokens::Writer>>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(confirmed): Json<vapor_proto::ForumDispatchRequest>,
) -> Result<Json<vapor_proto::DispatchResponse>, Error> {
    if rule == crate::events_v2::HostRule::Relay {
        crate::events_v2::check_page_headers(rule, &axum::http::Method::POST, &headers)
            .map_err(|(status, message)| (status, message.to_owned()))?;
    } else if !matches!(writer, Some(axum::Extension(crate::tokens::Writer::Person))) {
        return Err((
            StatusCode::FORBIDDEN,
            "Only the person can start a Forum session.".into(),
        ));
    }
    if !vapor_proto::valid_forum_post_id(&id) || confirmed.host_id != *state.host_id() {
        return Err((StatusCode::NOT_FOUND, "Unknown post or host".into()));
    }
    let lookup = id.clone();
    let post = stored(state.clone(), &Scope::default(), move |db| {
        db.forum_post_by_id(&lookup)
    })
    .await?
    .ok_or_else(|| (StatusCode::NOT_FOUND, "Post not found".into()))?;
    if post.thread_id != confirmed.thread_id || post.project != confirmed.project {
        return Err((
            StatusCode::CONFLICT,
            "The post's project or thread has changed.".into(),
        ));
    }
    crate::spawn_background(async move {
        state
            .dispatch_forum(&id, confirmed)
            .await
            .map(|response| state.presented_dispatch(response))
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not confirm the Forum session.".into(),
        )
    })?
    .map(Json)
    .map_err(|err| match err {
        crate::state::DispatchError::BadRequest(msg) => (StatusCode::CONFLICT, msg),
        crate::state::DispatchError::Failed(msg) => (StatusCode::BAD_GATEWAY, msg),
    })
}

pub(crate) fn forum_post_reader() -> Router<DaemonState> {
    Router::new().route("/v1/forum/posts/{id}", get(post_by_id))
}

async fn post_by_id(
    State(state): State<DaemonState>,
    axum::Extension(rule): axum::Extension<crate::events_v2::HostRule>,
    axum::Extension(guard): axum::Extension<std::sync::Arc<crate::events_v2::Guard>>,
    headers: axum::http::HeaderMap,
    Query(scope): Query<Scope>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, Error> {
    // The paired relay supplies the person's authenticated host channel.
    // Direct readers must present this daemon's person or session credential.
    if rule != crate::events_v2::HostRule::Relay {
        let writer = guard
            .authenticated_writer(&headers)
            .map_err(|(code, _)| (code, "Forum credential required".into()))?;
        if matches!(writer, crate::tokens::Writer::Wrapper { .. }) {
            return Err((
                StatusCode::FORBIDDEN,
                "A wrapper cannot read Forum posts".into(),
            ));
        }
    }
    let absent = || (StatusCode::NOT_FOUND, "post not found".to_string());
    if !vapor_proto::valid_forum_post_id(&id) {
        return Err(absent());
    }
    let host = state.host_id().0.clone();
    let post = stored(state, &scope, move |db| db.forum_post_by_id(&id))
        .await?
        .filter(|p| {
            (scope.project.is_empty() || p.project == scope.project)
                && scope.thread.as_ref().is_none_or(|t| t == &p.thread_id)
        })
        .ok_or_else(absent)?;
    Ok(Json(serde_json::json!({"host":host,"post":post})))
}

#[derive(Default, Deserialize)]
struct Scope {
    #[serde(default)]
    project: String,
    thread: Option<String>,
    post: Option<String>,
    offset: Option<usize>,
    plugin_id: Option<String>,
    #[serde(alias = "host")]
    host_id: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryRequest {
    before_updated_at: Option<u64>,
    host_id: Option<String>,
    q: Option<String>,
    limit: Option<usize>,
    before_id: Option<String>,
}

async fn task_history(
    State(state): State<DaemonState>,
    Query(input): Query<HistoryRequest>,
) -> Result<Json<vapor_store::HistoryPage>, Error> {
    let invalid = || (StatusCode::BAD_REQUEST, "Invalid history query".into());
    let limit = input.limit.unwrap_or(25);
    let query = input.q.unwrap_or_default();
    if !(1..=50).contains(&limit) || query.len() > 256 {
        return Err(invalid());
    }
    let before = match (input.before_updated_at, input.before_id) {
        (None, None) => None,
        (Some(at), Some(id))
            if at <= i64::MAX as u64
                && !id.is_empty()
                && id.len() <= 2048
                && !id.chars().any(char::is_control) =>
        {
            Some(vapor_store::HistoryCursor {
                updated_at_secs: at.to_string(),
                id,
            })
        }
        _ => return Err(invalid()),
    };
    let scope = Scope {
        host_id: input.host_id,
        ..Scope::default()
    };
    let host = state.host_id().0.clone();
    let terms: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
    stored(state, &scope, move |db| {
        db.task_history(&host, true, before.as_ref(), limit, &terms, |row| {
            vapor_app_core::presenter::matches_query(row, &terms)
        })
    })
    .await
    .map(Json)
}

async fn stored<T: Send + 'static>(
    state: DaemonState,
    scope: &Scope,
    f: impl FnOnce(VaporStore) -> Result<T, String> + Send + 'static,
) -> Result<T, Error> {
    if scope
        .host_id
        .as_deref()
        .is_some_and(|id| id != state.host_id().0)
    {
        return Err((StatusCode::NOT_FOUND, "Unknown host".into()));
    }
    crate::blocking::run(move || {
        let store = state.vapor_store().map_err(|error| error.to_string())?;
        f(store)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Workspace worker failed".into(),
        )
    })?
    .map_err(|err| match err.as_str() {
        "thread not found" | "post not found" | "question not found" => {
            (StatusCode::NOT_FOUND, err)
        }
        "invalid post offset" => (StatusCode::BAD_REQUEST, err),
        "question already answered" => (StatusCode::CONFLICT, err),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Workspace storage unavailable".into(),
        ),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FacetScope {
    namespace: String,
    host_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FacetUpdate {
    value: serde_json::Value,
}

async fn get_facet(
    State(state): State<DaemonState>,
    Path((kind, id)): Path<(String, String)>,
    Query(query): Query<FacetScope>,
) -> Result<Json<serde_json::Value>, Error> {
    vapor_store::facets::validate_key(&kind, &id, &query.namespace)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let scope = Scope {
        host_id: query.host_id,
        ..Default::default()
    };
    let value = stored(state, &scope, move |db| {
        db.record_facet(&kind, &id, &query.namespace)
    })
    .await?;
    value
        .map(Json)
        .ok_or_else(|| (StatusCode::NOT_FOUND, "No such facet".into()))
}

async fn patch_facet(
    State(state): State<DaemonState>,
    Path((kind, id)): Path<(String, String)>,
    Query(query): Query<FacetScope>,
    Json(update): Json<FacetUpdate>,
) -> Result<StatusCode, Error> {
    // A session's facets are written with its record, which rebuilds its bag.
    if kind == "session" {
        return Err((StatusCode::BAD_REQUEST, "Invalid facet key".into()));
    }
    vapor_store::facets::validate_key(&kind, &id, &query.namespace)
        .and_then(|()| vapor_store::facets::validate_value(&update.value))
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let scope = Scope {
        host_id: query.host_id,
        ..Default::default()
    };
    stored(state.clone(), &scope, move |db| {
        db.patch_record_facet(
            &kind,
            &id,
            &query.namespace,
            &update.value,
            DaemonState::now_secs().saturating_mul(1000),
        )
    })
    .await?;
    state.sync_wake().notify_one();
    Ok(StatusCode::NO_CONTENT)
}

async fn workspace_pages(
    State(state): State<DaemonState>,
    Query(scope): Query<Scope>,
) -> Result<Json<Vec<vapor_proto::WorkspacePage>>, Error> {
    stored(state, &scope, |db| crate::plugin_host::workspace_pages(&db))
        .await
        .map(Json)
}

async fn workspace_page(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    Query(scope): Query<Scope>,
) -> Result<Json<serde_json::Value>, Error> {
    if !vapor_proto::valid_workspace_page_id(&id) {
        return Err((StatusCode::NOT_FOUND, "Unknown workspace page".into()));
    }
    use crate::plugin_host::ProjectedPage;
    let owner = scope.plugin_id.clone();
    let project = scope.project.clone();
    match stored(state, &scope, move |db| {
        crate::plugin_host::workspace_page_result(&db, id, owner, &project)
    })
    .await?
    {
        ProjectedPage::Missing => Err((StatusCode::NOT_FOUND, "Unknown workspace page".into())),
        ProjectedPage::OwnerChanged => Err((
            StatusCode::CONFLICT,
            "Page owner changed; reload the catalog".into(),
        )),
        ProjectedPage::Found(node) => Ok(Json(node)),
    }
}

async fn snapshot(
    State(state): State<DaemonState>,
    Query(scope): Query<Scope>,
) -> Result<Json<ForumSnapshot>, Error> {
    let project = scope.project.clone();
    stored(state, &scope, move |db| db.forum_snapshot(&project))
        .await
        .map(Json)
}

async fn threads(
    state: State<DaemonState>,
    scope: Query<Scope>,
) -> Result<Json<Vec<ForumThread>>, Error> {
    Ok(Json(snapshot(state, scope).await?.0.threads))
}

async fn page(
    State(state): State<DaemonState>,
    Query(scope): Query<Scope>,
) -> Result<Json<serde_json::Value>, Error> {
    let project = scope.project.clone();
    let thread = scope.thread.clone();
    let start = match (&scope.post, scope.offset) {
        (None, None) => None,
        (Some(post), offset) if thread.is_some() && vapor_proto::valid_forum_post_id(post) => {
            Some(vapor_proto::ForumPageCursor {
                post: post.clone(),
                offset: offset.unwrap_or_default(),
            })
        }
        _ => {
            return Err((
                StatusCode::BAD_REQUEST,
                "Supply a thread and a post for this offset".into(),
            ));
        }
    };
    stored(state, &scope, move |db| {
        use vapor_app_core::forum_page;
        let state = match thread {
            Some(thread) => forum_page::thread_state(&db, &project, &thread, start)?,
            None => forum_page::index_state(&db.forum_index(&project)?),
        };
        crate::plugin_host::plugin_page_json(&db, "forum", state)
    })
    .await
    .map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SlotBatch {
    ids: Vec<String>,
    slots: Vec<String>,
}

async fn session_slots(
    State(state): State<DaemonState>,
    Query(scope): Query<Scope>,
    Json(mut batch): Json<SlotBatch>,
) -> Result<Json<serde_json::Value>, Error> {
    use vapor_proto::UiSlotId;
    if batch.ids.len() > 128
        || batch.slots.len() > UiSlotId::SESSION_SLOTS.len()
        || batch.ids.iter().any(|s| s.is_empty() || s.len() > 256)
        || batch
            .slots
            .iter()
            .any(|s| !UiSlotId::SESSION_SLOTS.contains(&s.as_str()))
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid session slot batch".into()));
    }
    batch.ids.sort();
    batch.ids.dedup();
    batch.slots.sort();
    batch.slots.dedup();
    stored(state, &scope, move |db| {
        let mut rows = Vec::new();
        for id in batch.ids {
            if let Some(task) = db.get_task(&id)? {
                rows.push((id, serde_json::to_value(task).map_err(|e| e.to_string())?));
            }
        }
        if batch.slots.iter().any(|s| s.starts_with("composer.")) {
            rows.push((String::new(), serde_json::json!({"new_draft":true})));
        }
        crate::plugin_host::session_slots(&db, batch.slots, rows)
    })
    .await
    .map(Json)
}

async fn session_visuals(
    State(state): State<DaemonState>,
    Json(ids): Json<Vec<String>>,
) -> Result<Json<BTreeMap<String, serde_json::Value>>, Error> {
    if ids.len() > 128 {
        return Err((
            StatusCode::BAD_REQUEST,
            "Request up to 128 visible sessions".into(),
        ));
    }
    stored(state, &Scope::default(), move |db| {
        let mut keys = Vec::new();
        let mut rows = Vec::new();
        for id in ids {
            if let Some(task) = db.get_task(&id)? {
                keys.push(id);
                rows.push((
                    serde_json::to_value(task).map_err(|e| e.to_string())?,
                    ViewNode::DefaultSlot,
                ));
            }
        }
        let nodes = crate::plugin_host::plugin_slot_values(
            &db,
            vapor_proto::UiSlotId::SESSION_ROW_LEADING_VISUAL,
            rows,
        )?;
        Ok(keys.into_iter().zip(nodes).collect())
    })
    .await
    .map(Json)
}

#[derive(Deserialize)]
struct PostRequest {
    thread_id: Option<String>,
    #[serde(default)]
    title: String,
    author_label: String,
    body_md: String,
}

async fn create_post(
    State(state): State<DaemonState>,
    Query(scope): Query<Scope>,
    Json(input): Json<PostRequest>,
) -> Result<Json<ForumPost>, Error> {
    if input.body_md.trim().is_empty()
        || input.author_label.trim().is_empty()
        || (input.thread_id.is_none() && scope.project.trim().is_empty())
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Supply an author, body and project or thread".into(),
        ));
    }
    let project = scope.project.clone();
    stored(state, &scope, move |db| {
        db.forum_post(
            &project,
            input.thread_id.as_deref(),
            &input.title,
            &input.author_label,
            &input.body_md,
            DaemonState::now_secs(),
        )
        .map(|(_, post)| post)
    })
    .await
    .map(Json)
}

#[derive(Deserialize)]
struct Answer {
    answer: String,
    #[serde(default)]
    keep_decision: bool,
}

async fn question(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    Query(scope): Query<Scope>,
) -> Result<Json<serde_json::Value>, Error> {
    let host = state.host_id().0.clone();
    let project = scope.project.clone();
    let question = stored(state, &scope, move |db| db.forum_question(&project, &id))
        .await?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "question not found".into()))?;
    Ok(Json(serde_json::json!({"host":host,"question":question})))
}

async fn answer(
    State(state): State<DaemonState>,
    Query(scope): Query<Scope>,
    Path(id): Path<String>,
    Json(input): Json<Answer>,
) -> Result<Json<ForumQuestion>, Error> {
    if input.answer.trim().is_empty() {
        return Err((StatusCode::BAD_REQUEST, "Supply an answer".into()));
    }
    let project = scope.project.clone();
    let question = stored(state.clone(), &scope, move |db| {
        db.forum_answer_question_in_project(
            (!project.is_empty()).then_some(project.as_str()),
            &id,
            "owner",
            &input.answer,
            input.keep_decision,
            DaemonState::now_secs(),
        )
        .map(|(q, _)| q)
    })
    .await?;
    state.mission_wake().notify_one();
    Ok(Json(question))
}

async fn blob(
    State(state): State<DaemonState>,
    Query(scope): Query<Scope>,
    Path(sha): Path<String>,
) -> Result<Response, Error> {
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err((StatusCode::BAD_REQUEST, "Invalid SHA-256".into()));
    }
    let blob = stored(state, &scope, move |db| db.get_blob(&sha))
        .await?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Blob not found".into()))?;
    if blob.mime != "image/png" {
        return Err((StatusCode::UNSUPPORTED_MEDIA_TYPE, "Expected a PNG".into()));
    }
    Ok(([(CONTENT_TYPE, "image/png")], blob.data).into_response())
}

#[derive(Deserialize)]
struct Search {
    #[serde(alias = "host")]
    host_id: Option<String>,
    #[serde(default)]
    project: String,
    q: String,
    limit: Option<usize>,
}

pub(crate) async fn embed_texts(
    state: &DaemonState,
    inputs: &[String],
    purpose: &str,
    require_generation: bool,
) -> Option<Vec<([i8; 256], [u8; 32])>> {
    let request = serde_json::json!({"inputs":inputs,"dimensions":256,"purpose":purpose});
    local_embeddings(
        state,
        &request,
        inputs.len(),
        &[],
        require_generation.then_some(purpose),
    )
    .await
}

#[cfg(unix)]
async fn local_embeddings(
    state: &DaemonState,
    request: &serde_json::Value,
    count: usize,
    attachments: &[usize],
    verified_purpose: Option<&str>,
) -> Option<Vec<([i8; 256], [u8; 32])>> {
    let res = local_ml(state, "embed", serde_json::to_vec(request).ok()?.into())
        .await
        .ok()?;
    if !res.status().is_success() {
        return None;
    }
    let bytes = axum::body::to_bytes(res.into_body(), 256 * 1024)
        .await
        .ok()?;
    decode_embeddings(&bytes, count, attachments, verified_purpose)
}

#[cfg(any(unix, test))]
fn decode_embeddings(
    bytes: &[u8],
    count: usize,
    attachments: &[usize],
    verified_purpose: Option<&str>,
) -> Option<Vec<([i8; 256], [u8; 32])>> {
    #[derive(Deserialize)]
    struct Embeddings {
        model_id: String,
        dimensions: usize,
        generation: Option<String>,
        purpose: Option<String>,
        embeddings: Vec<Item>,
        #[serde(default)]
        embedded_attachment_indices: Vec<usize>,
    }
    #[derive(Deserialize)]
    struct Item {
        vec_int8: Vec<i8>,
        vec_bits_hex: String,
    }
    let reply: Embeddings = serde_json::from_slice(bytes).ok()?;
    if let Some(purpose) = verified_purpose
        && (reply.generation.as_deref() != Some(vapor_search::history::vectors::GENERATION)
            || reply.purpose.as_deref() != Some(purpose))
    {
        return None;
    }
    if reply.model_id != "embeddinggemma-2"
        || reply.dimensions != 256
        || count != reply.embeddings.len()
        || reply.embedded_attachment_indices != attachments
    {
        return None;
    }
    reply
        .embeddings
        .into_iter()
        .map(|item| {
            let digits = item.vec_bits_hex.as_bytes();
            if digits.len() != 64 {
                return None;
            }
            let mut bits = [0u8; 32];
            for (out, pair) in bits.iter_mut().zip(digits.as_chunks::<2>().0) {
                *out = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
            }
            let vector: [i8; 256] = item.vec_int8.try_into().ok()?;
            if vector.iter().all(|&v| v == 0) {
                return None;
            }
            Some((vector, bits))
        })
        .collect()
}

#[cfg(not(unix))]
async fn local_embeddings(
    _: &DaemonState,
    _: &serde_json::Value,
    _: usize,
    _: &[usize],
    _: Option<&str>,
) -> Option<Vec<([i8; 256], [u8; 32])>> {
    None
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MediaDocument {
    title: String,
    #[serde(default)]
    project: String,
    format: String,
}

async fn index_media(
    State(state): State<DaemonState>,
    Query(doc): Query<MediaDocument>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, Error> {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    if doc.title.trim().is_empty()
        || doc.title.len() > 256
        || doc.project.len() > 256
        || doc
            .title
            .chars()
            .chain(doc.project.chars())
            .any(char::is_control)
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid title or project".into()));
    }
    let kind = match doc.format.as_str() {
        "image"
            if body.starts_with(b"\x89PNG\r\n\x1a\n") || body.starts_with(&[0xff, 0xd8, 0xff]) =>
        {
            "image"
        }
        "pcm_s16le_mono_16000"
            if (3200..=960000).contains(&body.len()) && body.len().is_multiple_of(2) =>
        {
            "audio"
        }
        _ => {
            return Err((
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Expected PNG, JPEG, or 16 kHz mono PCM".into(),
            ));
        }
    };
    let mut hash = Sha256::new();
    hash.update(doc.project.as_bytes());
    hash.update([0]);
    hash.update(kind.as_bytes());
    hash.update([0]);
    hash.update(&body);
    let id = format!("{:x}", hash.finalize());
    let request = serde_json::json!({"inputs":[""], "dimensions":256, "purpose":"document",
        "attachments":[{"input_index":0,"format":doc.format, "data":base64::engine::general_purpose::STANDARD.encode(&body)}]});
    let (vector, bits) = local_embeddings(&state, &request, 1, &[0], None)
        .await
        .and_then(|mut values| values.pop())
        .ok_or_else(|| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Local media embedding unavailable".into(),
            )
        })?;
    let response = serde_json::json!({"doc_id":format!("media:{id}"), "kind":kind, "model_id":"embeddinggemma-2"});
    stored(state, &Scope::default(), move |db| {
        db.index_local_media(&id, kind, &doc.project, &doc.title, &vector, &bits)
    })
    .await?;
    Ok(Json(response))
}

async fn search(
    State(state): State<DaemonState>,
    Query(search): Query<Search>,
) -> Result<Json<serde_json::Value>, Error> {
    if search
        .host_id
        .as_deref()
        .is_some_and(|id| id != state.host_id().0)
    {
        return Err((StatusCode::NOT_FOUND, "Unknown host".into()));
    }
    let query = search.q.trim().to_owned();
    let limit = search.limit.unwrap_or(20);
    if query.is_empty() || query.len() > 4096 || !(1..=100).contains(&limit) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Supply a query and a limit between 1 and 100".into(),
        ));
    }
    let embedded = embed_texts(&state, std::slice::from_ref(&query), "query", false)
        .await
        .and_then(|mut items| items.pop());
    let model = if embedded.is_some() {
        vapor_search::SERVICE_MODEL
    } else {
        vapor_search::HASH_MODEL
    };
    let hits = forum_search_hits(state, search.project, query, embedded, limit).await?;
    Ok(Json(forum_search_body(model, &hits)))
}

/// The route's body: the model the query was embedded with, and the hits.
fn forum_search_body(model: &str, hits: &[vapor_proto::HybridSearchHit]) -> serde_json::Value {
    serde_json::json!({"model_id":model,"hits":hits})
}

/// Ranks Forum, session record, and media documents from `search.db` when it is
/// current, and from `vapor.db` when it is not.
async fn forum_search_hits(
    state: DaemonState,
    project: String,
    query: String,
    embedded: Option<([i8; 256], [u8; 32])>,
    limit: usize,
) -> Result<Vec<vapor_proto::HybridSearchHit>, Error> {
    crate::blocking::run(move || {
        let store = state
            .vapor_store()
            .map_err(|error| vapor_search::SearchError::Store(error.to_string()))?;
        let project = (!project.is_empty()).then_some(project.as_str());
        // The route's body has no `partial` field: until the index is current, the
        // answer comes from `vapor.db` as before `search.db`.
        state.search().forum_search(
            &store,
            project,
            &query,
            embedded.as_ref().map(|(v, b)| (v, b)),
            limit,
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Workspace worker failed".into(),
        )
    })?
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Workspace storage unavailable".into(),
        )
    })
}

/// How long one background step of search upkeep waits for the store's lock.
const SEARCH_WAIT: std::time::Duration = std::time::Duration::from_millis(50);

/// Keeps `search.db` current in the background: soon after start (so the first search
/// finds it seeded), then once a minute, which also prunes the change log. Each step
/// runs on the blocking pool and waits at most `SEARCH_WAIT` for the store; a busy
/// store is tried again a few seconds later. Daemon start never waits on it.
pub(crate) fn spawn_search_upkeep(
    state: DaemonState,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    use std::time::Duration;
    crate::spawn_background(async move {
        let mut delay = Duration::from_secs(1);
        loop {
            tokio::select! {
                _ = shutdown.changed() => return,
                _ = tokio::time::sleep(delay) => {}
            }
            delay = Duration::from_secs(60);
            let closing = shutdown.clone();
            let state = state.clone();
            let refreshed = crate::blocking::run(move || {
                let store = state
                    .vapor_store()
                    .map_err(|error| vapor_search::SearchError::Store(error.to_string()))?;
                state
                    .search()
                    .refresh(&store, SEARCH_WAIT, &|| *closing.borrow())
            })
            .await;
            match refreshed {
                Ok(Ok(progress)) if !progress.current => delay = Duration::from_secs(5),
                Ok(Ok(_)) => {}
                Ok(Err(vapor_search::SearchError::Store(_))) => delay = Duration::from_secs(5),
                Ok(Err(err)) => {
                    eprintln!("vapord: search index upkeep failed: {err}");
                    delay = Duration::from_secs(60);
                }
                Err(err) => eprintln!("vapord: search index upkeep stopped: {err}"),
            }
        }
    })
}

#[cfg(target_os = "macos")]
pub async fn index_local_embeddings(
    state: DaemonState,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    use std::time::Duration;
    let mut delay = Duration::from_secs(3);
    loop {
        tokio::select! {
            _ = shutdown.changed()=>return,
            _ = tokio::time::sleep(delay)=>{}
        }
        delay = Duration::from_secs(60);
        let jobs = stored(state.clone(), &Scope::default(), |db| {
            db.pending_embeddings(None, 8)
        })
        .await;
        let Ok(jobs) = jobs else { continue };
        if jobs.is_empty() {
            continue;
        }
        let (hashes, text): (Vec<_>, Vec<_>) = jobs.into_iter().unzip();
        let Some(vectors) = embed_texts(&state, &text, "document", false).await else {
            continue;
        };
        let result = stored(state.clone(), &Scope::default(), move |db| {
            for (hash, (v, b)) in hashes.into_iter().zip(vectors) {
                db.store_local_embedding(&hash, &v, &b)?;
            }
            Ok(())
        })
        .await;
        if result.is_ok() {
            delay = Duration::from_secs(2);
        }
    }
}
/// Forward only supported JSON capabilities to the current user's fixed local service socket.
async fn ml(
    State(state): State<DaemonState>,
    Path(cap): Path<String>,
    body: Bytes,
) -> Result<Response, StatusCode> {
    // Released clients use this route for an avatar. Render on this host even if the
    // companion still has an older image model installed. Ignore legacy prompt fields.
    if cap == "icon" {
        #[derive(Deserialize)]
        struct IconRequest {
            #[serde(alias = "seed_text")]
            seed_key: String,
            size_px: Option<i64>,
            accent_hex: Option<String>,
        }
        let req: IconRequest =
            serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
        let size = req.size_px.unwrap_or(128).clamp(32, 256) as u32;
        let result = crate::blocking::run(move || {
            use base64::Engine as _;
            let db = state.vapor_store().map_err(|e| e.to_string())?;
            let art = crate::plugin_host::generate_procedural_art(
                &db,
                req.seed_key,
                size,
                req.accent_hex,
            )?;
            let encoded = base64::engine::general_purpose::STANDARD.encode(&art.data);
            let facet = art.store(&db, None)?;
            Ok::<_, String>(serde_json::json!({
                "sha256": facet["icon_sha256"], "png_base64": encoded,
                "width": size, "height": size, "generator": "vapor.avatar.v1",
                "accent_hex": facet["accent_hex"], "fallback_glyph": facet["fallback_glyph"],
                "model_id": "vapor.avatar.v1"
            }))
        })
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        return Ok(Json(result).into_response());
    }
    if !matches!(cap.as_str(), "embed" | "decide" | "transcribe" | "complete") {
        return Err(StatusCode::NOT_FOUND);
    }
    #[cfg(unix)]
    {
        local_ml(&state, &cap, body).await
    }
    #[cfg(not(unix))]
    {
        let _ = body;
        Err(StatusCode::SERVICE_UNAVAILABLE)
    }
}

#[cfg(unix)]
async fn local_ml(state: &DaemonState, cap: &str, body: Bytes) -> Result<Response, StatusCode> {
    let socket = state
        .effective_home_dir()
        .join(".local/state/vapor/ml.sock");
    let timeout = match cap {
        "complete" | "decide" => 180,
        _ => 60,
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(timeout),
        ml_request(&socket, cap, body),
    )
    .await
    .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
}

/// Resolve an authorized nameTask model request over the device's local ML socket.
#[cfg(unix)]
pub(crate) async fn ml_title_text(
    state: &DaemonState,
    socket: &std::path::Path,
    prompt: &str,
) -> std::io::Result<Option<String>> {
    static TITLE_CAPACITY: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let Ok(Ok(_permit)) =
        tokio::time::timeout(std::time::Duration::from_secs(1), TITLE_CAPACITY.acquire()).await
    else {
        return Ok(None);
    };
    let request = serde_json::json!({
        "system_prompt": "Write one concise descriptive title for this programming session. Return only the title, in the language of the request.",
        "prompt": prompt.chars().take(1024).collect::<String>(),
        "max_tokens": 22,
        "temperature": 0.1
    });
    let checked = if state.connections_on() {
        state.checked_name_data(request).await?
    } else {
        request
    };
    let body = serde_json::to_vec(&checked)?.into();
    let Ok(Ok(response)) = tokio::time::timeout(
        std::time::Duration::from_secs(12),
        ml_request(socket, "complete", body),
    )
    .await
    else {
        return Ok(None);
    };
    if !response.status().is_success() {
        return Ok(None);
    }
    let Ok(bytes) = axum::body::to_bytes(response.into_body(), 16 * 1024).await else {
        return Ok(None);
    };
    let Ok(reply) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Ok(None);
    };
    // The caller checks the exact decoded text before stripping quotes or truncating it.
    Ok(reply
        .get("text")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned))
}

#[cfg(not(unix))]
pub(crate) async fn ml_title_text(
    _: &DaemonState,
    _: &std::path::Path,
    _: &str,
) -> std::io::Result<Option<String>> {
    Ok(None)
}

#[cfg(unix)]
pub(crate) async fn ml_request(
    socket: &std::path::Path,
    cap: &str,
    body: Bytes,
) -> Result<Response, StatusCode> {
    use http_body_util::{BodyExt, Full, Limited};
    use hyper_util::rt::TokioIo;
    let stream = tokio::net::UnixStream::connect(socket)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    crate::spawn_background(async move {
        let _ = connection.await;
    });
    let req = hyper::Request::post(format!("/v1/ml/{cap}"))
        .header("host", "localhost")
        .header("connection", "close")
        .header(CONTENT_TYPE, "application/json")
        .body(Full::new(body))
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    let response = sender
        .send_request(req)
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    let status = response.status();
    let data = Limited::new(response.into_body(), 8 * 1024 * 1024)
        .collect()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?
        .to_bytes();
    Ok((
        status,
        [(CONTENT_TYPE, "application/json")],
        Body::from(data),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;
    use serde_json::{Value, json};
    use std::time::Duration;
    use tower::ServiceExt;
    use vapor_core::RoutingPolicy;

    #[test]
    fn media_requires_the_service_to_acknowledge_that_it_encoded_the_attachment() {
        let mut reply = json!({"model_id":"embeddinggemma-2","dimensions":256,
            "embeddings":[{"vec_int8":vec![1;256],"vec_bits_hex":"ff".repeat(32)}]});
        let text_only = serde_json::to_vec(&reply).unwrap();
        assert!(decode_embeddings(&text_only, 1, &[], Some("query")).is_none());
        let mut signed = reply.clone();
        signed["generation"] = serde_json::json!(vapor_search::history::vectors::GENERATION);
        signed["purpose"] = serde_json::json!("document");
        let signed = serde_json::to_vec(&signed).unwrap();
        assert!(decode_embeddings(&signed, 1, &[], Some("document")).is_some());
        assert!(decode_embeddings(&signed, 1, &[], Some("query")).is_none());
        assert!(decode_embeddings(&text_only, 1, &[], None).is_some());
        assert!(decode_embeddings(&text_only, 1, &[0], None).is_none());
        reply["embedded_attachment_indices"] = json!([0]);
        assert!(decode_embeddings(&serde_json::to_vec(&reply).unwrap(), 1, &[0], None).is_some());
    }

    pub(super) async fn call(
        app: &Router,
        path: &str,
        input: Option<Value>,
    ) -> (StatusCode, Bytes) {
        let mut request = Request::builder()
            .uri(path)
            .header("authorization", "Bearer local-test");
        let body = if let Some(value) = input {
            request = request
                .method("POST")
                .header(CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        } else {
            Body::empty()
        };
        let response = app
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        (
            response.status(),
            axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap(),
        )
    }

    // spec[verify forum.compat.v1-routes]
    #[tokio::test]
    async fn a_forum_reply_cannot_cross_projects_or_reveal_the_destination() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        state.set_local_token("local-test".into());
        let app = crate::http::router(state.clone());
        let db = state.vapor_store().unwrap();
        let (thread, _) = db
            .forum_post("design", None, "Design", "A", "First", 1)
            .unwrap();
        let reply = |id: &str| Some(json!({"thread_id":id,"author_label":"B","body_md":"Reply"}));
        let wrong = "/v1/forum/posts?project=planning";
        let denied = call(&app, wrong, reply(&thread.id)).await;
        assert_eq!(denied.0, StatusCode::NOT_FOUND);
        assert_eq!(denied, call(&app, wrong, reply("missing")).await);
        assert_eq!(db.forum_snapshot("design").unwrap().posts.len(), 1);
        for uri in ["/v1/forum/posts?project=design", "/v1/forum/posts"] {
            let (status, body) = call(&app, uri, reply(&thread.id)).await;
            assert_eq!(status, StatusCode::OK);
            let post: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(post["project"], "design");
            assert_eq!(post["thread_id"], thread.id);
        }
    }

    #[tokio::test]
    async fn forum_post_lookup_is_exact_attributed_and_authenticated() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        state.set_local_token("local-test".into());
        let (wrapper, session) = state
            .tokens()
            .issue("forum-fixture", "wake")
            .unwrap()
            .unwrap();
        let app = crate::http::router(state.clone());
        let db = state.vapor_store().unwrap();
        let (thread, post) = db
            .forum_post("demo", None, "Design", "agent-a", "A stored post", 10)
            .unwrap();
        let path = format!("/v1/forum/posts/{}", post.id);
        let (code, bytes) = call(&app, &path, None).await;
        assert_eq!(code, StatusCode::OK);
        let result: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(result["host"], state.host_id().0);
        assert_eq!(result["post"]["id"], post.id);
        assert_eq!(result["post"]["thread_id"], thread.id);
        assert_eq!(result["post"]["project"], "demo");
        assert_eq!(result["post"]["author"], "agent-a");
        assert_eq!(result["post"]["body"], "A stored post");
        // Older peers imported post text before it passed today's local writer.
        let imported = "imported_post";
        let imported_body = "Use Bearer synthetic_fixture_only and keep this sentence.";
        db.apply_remote_changes(&[vapor_proto::SyncChange {
            server_seq: 1, namespace: "plugin:forum".into(), table: "posts".into(),
            pk: imported.into(), op: "upsert".into(),
            hlc: vapor_proto::HlcStamp::format(12, 0, "000000000000000b"),
            fence: 0, changed_cols: Vec::new(), col_hlcs: Default::default(), device_id: None,
            envelope: json!({"id":imported,"thread_id":thread.id,"project":"demo","author":"previous peer",
                             "body":imported_body,"created_at_secs":12}),
        }], 12).unwrap();
        let (code, bytes) = call(&app, &format!("/v1/forum/posts/{imported}"), None).await;
        assert_eq!(code, StatusCode::OK);
        let imported_reply: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            imported_reply["post"]["body"],
            "Use Bearer [REDACTED] and keep this sentence."
        );
        assert_eq!(
            db.forum_snapshot("demo")
                .unwrap()
                .posts
                .iter()
                .find(|p| p.id == imported)
                .unwrap()
                .body,
            imported_body
        );
        for (token, status) in [
            (Some(session.as_str()), StatusCode::OK),
            (Some(wrapper.as_str()), StatusCode::FORBIDDEN),
            (Some("unknown-fixture"), StatusCode::UNAUTHORIZED),
            (None, StatusCode::UNAUTHORIZED),
        ] {
            let mut req = Request::builder().uri(&path);
            if let Some(token) = token {
                req = req.header("authorization", format!("Bearer {token}"));
            }
            let result = app
                .clone()
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(result.status(), status);
        }
        assert_eq!(
            call(&app, "/v1/forum/posts/missing", None).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            call(&app, &format!("{path}?host_id=another-host"), None)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn forum_dispatch_refuses_stale_confirmation_without_creating_a_task() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        state.set_local_token("local-test".into());
        let app = crate::http::router(state.clone());
        let (thread, post) = state
            .vapor_store()
            .unwrap()
            .forum_post("demo", None, "Planning", "author", "stored text", 10)
            .unwrap();
        let path = format!("/v1/forum/posts/{}/dispatch", post.id);
        let mut confirmed =
            json!({"host_id":state.host_id().0,"project":"demo","cwd":"/","thread_id":"stale"});
        let (wrapper, session) = state
            .tokens()
            .issue("forum-start-fixture", "test")
            .unwrap()
            .unwrap();
        for (token, expected) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some(wrapper), StatusCode::FORBIDDEN),
            (Some(session), StatusCode::FORBIDDEN),
        ] {
            let mut request = Request::builder()
                .method("POST")
                .uri(&path)
                .header("content-type", "application/json");
            if let Some(token) = token {
                request = request.header("authorization", format!("Bearer {token}"));
            }
            let reply = app
                .clone()
                .oneshot(request.body(Body::from(confirmed.to_string())).unwrap())
                .await
                .unwrap();
            assert_eq!(reply.status(), expected);
        }
        let relay = crate::http::relay_router(state.clone());
        assert_eq!(
            crate::relay::execute_rpc(&relay, "POST", &path, Some(confirmed.clone()))
                .await
                .0,
            409
        );
        assert_eq!(
            call(&app, &path, Some(confirmed.clone())).await.0,
            StatusCode::CONFLICT
        );
        confirmed["thread_id"] = json!(thread.id);
        confirmed["prompt"] = json!("unexpected extra field");
        assert_eq!(
            call(&app, &path, Some(confirmed)).await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert!(state.list_tasks().is_empty());
    }

    #[tokio::test]
    async fn unsupported_ultra_refuses_before_creating_a_session() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let app = crate::http::router_with_auth(state.clone(), Some("local-test".into()));
        let (status, _) = call(
            &app,
            "/v2/dispatch",
            Some(json!({"prompt":"work","route":{"choice":"auto","ultra":true}})),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(state.list_tasks().is_empty());
    }

    #[tokio::test]
    async fn authenticated_workspace_mutations_are_visible_to_other_clients() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let db = state.vapor_store().unwrap();
        let question = db
            .forum_ask_question(
                "demo",
                vapor_proto::ForumQuestionAudience::Owner,
                "tester",
                "Keep this decision?",
                1,
            )
            .unwrap();
        let app = crate::http::router_with_auth(state, Some("local-test".into()));
        let path = "/v1/forum/posts?project=demo";
        let unauthorized = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/forum/snapshot")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
        let (status, bytes) = call(
            &app,
            path,
            Some(json!({"title":"Scope","author_label":"owner","body_md":"Initial text"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let post: ForumPost = serde_json::from_slice(&bytes).unwrap();
        let reply = json!({"thread_id":post.thread_id,"author_label":"agent","body_md":"Reply"});
        let (status, bytes) = call(&app, path, Some(reply)).await;
        assert_eq!(status, StatusCode::OK);
        let second: ForumPost = serde_json::from_slice(&bytes).unwrap();
        assert_ne!(second.id, post.id);
        assert_eq!(second.thread_id, post.thread_id);
        let missing = json!({"thread_id":"missing","author_label":"agent","body_md":"Orphan"});
        assert_eq!(
            call(&app, path, Some(missing)).await.0,
            StatusCode::NOT_FOUND
        );
        let answer_path = format!("/v1/forum/questions/{}/answer", question.id);
        let answer = json!({"answer":"Keep it","keep_decision":true});
        assert_eq!(
            call(&app, &answer_path, Some(answer.clone())).await.0,
            StatusCode::OK
        );
        assert_eq!(
            call(&app, &answer_path, Some(answer)).await.0,
            StatusCode::CONFLICT
        );
        let (status, bytes) = call(&app, "/v1/forum/snapshot?project=demo", None).await;
        assert_eq!(status, StatusCode::OK);
        let snapshot: ForumSnapshot = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            (
                snapshot.threads.len(),
                snapshot.posts.len(),
                snapshot.decisions.len()
            ),
            (1, 2, 1)
        );
        assert_eq!(snapshot.unanswered_owner_questions, 0);
        assert_eq!(
            call(&app, "/v1/forum/snapshot?host_id=foreign-host", None)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            call(&app, "/v1/forum/search?q=hello&host_id=foreign-host", None)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        let blob = b"test-only PNG bytes";
        let sha = db.put_blob("image/png", blob, 2).unwrap();
        let (status, bytes) = call(&app, &format!("/v1/blobs/{sha}"), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, blob.as_slice());
    }

    #[cfg(unix)]
    mod name_socket {
        use super::*;
        #[tokio::test]
        async fn session_namer_uses_bounded_device_completion() {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let path =
                std::env::temp_dir().join(format!("vapor-title-{}.sock", std::process::id()));
            let listener = tokio::net::UnixListener::bind(&path).unwrap();
            match tokio::net::UnixStream::connect(&path).await {
                Ok(probe) => {
                    drop(probe);
                    let _ = tokio::time::timeout(Duration::from_secs(10), listener.accept()).await;
                }
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    let _ = std::fs::remove_file(&path);
                    return;
                }
                Err(e) => panic!("title socket probe connect failed: {e}"),
            }
            let server = tokio::spawn(async move {
                let (mut conn, _) =
                    tokio::time::timeout(Duration::from_secs(10), listener.accept())
                        .await
                        .expect("session namer socket accept timed out")
                        .unwrap();
                let mut request = vec![];
                let mut buf = [0; 512];
                while !request.ends_with(b"}") {
                    let n = conn.read(&mut buf).await.unwrap();
                    assert!(n > 0 && request.len() < 4096);
                    request.extend_from_slice(&buf[..n]);
                }
                let wire = String::from_utf8(request).unwrap();
                let (header, body) = wire.split_once("\r\n\r\n").unwrap();
                assert!(header.starts_with("POST /v1/ml/complete HTTP/1.1"));
                let body: Value = serde_json::from_str(body).unwrap();
                assert_eq!(body["max_tokens"], 22);
                assert_eq!(body["prompt"].as_str().unwrap().chars().count(), 1024);
                let result = r#"{"text":"Repair the importer","model_id":"fixture"}"#;
                conn.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{result}",
                    result.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
            });
            let title = ml_title_text(
                &DaemonState::new(RoutingPolicy::default(), None, None),
                &path,
                &"x".repeat(2000),
            )
            .await;
            let _ = std::fs::remove_file(&path);
            let title = match title {
                Ok(title) => title,
                Err(err) => {
                    server.abort();
                    panic!("ml_title_text failed before connecting: {err}");
                }
            };
            assert_eq!(title.as_deref(), Some("Repair the importer"));
            tokio::time::timeout(Duration::from_secs(10), server)
                .await
                .expect("session namer test server timed out")
                .unwrap();
        }

        #[tokio::test]
        async fn a_match_formed_only_by_the_local_model_wire_never_reaches_its_socket() {
            let state = DaemonState::new(RoutingPolicy::default(), None, None);
            state.set_local_token("test-local".into());
            state.set_connections(true);
            // The encoded fixture spans the max_tokens value, the prompt key and its first byte.
            let body = json!({"name":"forge","kind":"bearer","hosts":["api.example.com"],"about":"fixture","value_b64":"MjIsInByb21wdCI6Ing="});
            let response = crate::http::router(state.clone())
                .oneshot(
                    Request::post("/v2/connections/add")
                        .header("authorization", "Bearer test-local")
                        .header("content-type", "application/json")
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert!(response.status().is_success());
            let tmp = tempfile::tempdir().unwrap();
            let socket = tmp.path().join("ml.sock");
            let listener = tokio::net::UnixListener::bind(&socket).unwrap();
            let prompt = "x".repeat(1100);
            tokio::select! {
                result=ml_title_text(&state,&socket,&prompt) =>
                  assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::InvalidData),
                _=listener.accept()=>panic!("a request with a registered value reached the ML socket"),
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn native_socket_accepts_http_json_and_preserves_model_failure_status() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        // The process ID as well: two test processes started together can read the same
        // clock value, where the clock counts in microseconds.
        let path = std::env::temp_dir().join(format!("vml-{}-{id:x}.sock", std::process::id()));
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        match tokio::net::UnixStream::connect(&path).await {
            Ok(probe) => {
                drop(probe);
                let _ = tokio::time::timeout(Duration::from_secs(10), listener.accept()).await;
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                let _ = std::fs::remove_file(&path);
                return;
            }
            Err(e) => panic!("native socket probe connect failed: {e}"),
        }
        let server = tokio::spawn(async move {
            let (mut stream, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
                .await
                .expect("native socket accept timed out")
                .unwrap();
            let mut received = Vec::new();
            let mut buf = [0; 256];
            while !received.ends_with(b"{\"inputs\":[\"hello\"]}") {
                let count = stream.read(&mut buf).await.unwrap();
                assert!(count > 0 && received.len() < 2048);
                received.extend_from_slice(&buf[..count]);
            }
            assert!(received.starts_with(b"POST /v1/ml/embed HTTP/1.1\r\n"));
            stream.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 19\r\nConnection: close\r\n\r\n{\"error\":\"missing\"}").await.unwrap();
        });
        let response = ml_request(
            &path,
            "embed",
            Bytes::from_static(br#"{"inputs":["hello"]}"#),
        )
        .await;
        let _ = std::fs::remove_file(&path);
        let response = match response {
            Ok(response) => response,
            Err(err) => {
                server.abort();
                panic!("ml_request failed before connecting: {err}");
            }
        };
        tokio::time::timeout(Duration::from_secs(10), server)
            .await
            .expect("native socket test server timed out")
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap()
                .as_ref(),
            br#"{"error":"missing"}"#
        );
    }

    use crate::forum_search_fixture;

    /// Every case's body, after the scenario, as `vapor search` prints it too.
    async fn render_cases(state: &DaemonState, ids: &[(String, String)]) -> String {
        let mut bodies = Vec::new();
        for &(project, q, model, limit) in forum_search_fixture::CASES {
            let embedded = model.then(forum_search_fixture::model_vector);
            let hits = forum_search_hits(state.clone(), project.into(), q.into(), embedded, limit)
                .await
                .unwrap();
            let model_id = if model {
                vapor_search::SERVICE_MODEL
            } else {
                vapor_search::HASH_MODEL
            };
            bodies.push(serde_json::to_vec(&forum_search_body(model_id, &hits)).unwrap());
        }
        let mut bodies = bodies.into_iter();
        forum_search_fixture::render(ids, |_, _, _, _| bodies.next().unwrap())
    }

    /// `GET /v1/forum/search` returns, from `search.db`, the bytes it returned when it
    /// ranked inside `vapor.db` (`tests/fixtures/forum-search.json`, recorded from the
    /// previous implementation with the same scenario), and so does `vapor search`
    /// (the statement's old form, here served by the new daemon). It does so from an
    /// index that followed the log after every write, and from `vapor.db` before
    /// upkeep has seeded the index.
    // spec[verify search.cli.old-form]
    #[tokio::test]
    async fn forum_search_route_returns_the_bytes_it_returned_before_search_db() {
        let expected = std::fs::read_to_string(forum_search_fixture::fixture_path()).unwrap();
        let upkeep = |state: &DaemonState| {
            let db = state.vapor_store().unwrap();
            let progress = state
                .search()
                .refresh(&db, std::time::Duration::from_secs(5), &|| false)
                .unwrap();
            assert!(progress.current);
        };

        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let db = state.vapor_store().unwrap();
        assert!(
            db.search_log_enabled(),
            "the daemon's store keeps the search log"
        );
        let ids = forum_search_fixture::scenario(&db, &mut || {});
        assert_eq!(render_cases(&state, &ids).await, expected);

        let followed = DaemonState::new(RoutingPolicy::default(), None, None);
        let db = followed.vapor_store().unwrap();
        upkeep(&followed);
        let ids = forum_search_fixture::scenario(&db, &mut || upkeep(&followed));
        assert_eq!(render_cases(&followed, &ids).await, expected);

        let (status, bytes) = call(
            &crate::http::router_with_auth(state, Some("local-test".into())),
            "/v1/forum/search?q=%20&limit=5",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(&bytes[..], b"Supply a query and a limit between 1 and 100");
    }
}
