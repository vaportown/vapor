// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Private local-person and Mission-pass access to advisory Forum ownership.
use crate::{DaemonState, http::PrivateJson};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    middleware,
    routing::post,
};
use vapor_proto::forum_claim::{
    ClaimCommand, ClaimLookup, ClaimOperation, ClaimReceipt, ClaimView,
};
use vapor_store::{VaporStore, forum_quotes::TextCheck};

pub(crate) fn routes(state: DaemonState) -> Router<DaemonState> {
    Router::new()
        .route("/v1/forum/claims", post(person))
        .route("/v1/forum/claims/read", post(person_read))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .route_layer(middleware::from_fn_with_state(
            state,
            crate::local_auth::person_only,
        ))
}

type Error = (axum::http::StatusCode, String);

async fn person(
    State(state): State<DaemonState>,
    PrivateJson(command): PrivateJson<ClaimCommand>,
) -> Result<Json<ClaimReceipt>, Error> {
    apply(state, None, command).await.map(Json)
}

async fn person_read(
    State(state): State<DaemonState>,
    PrivateJson(lookup): PrivateJson<ClaimLookup>,
) -> Result<Json<ClaimView>, Error> {
    read(state, None, lookup).await.map(Json)
}

fn check_shared(check: &TextCheck<'_>, text: &str) -> Result<(), String> {
    if vapor_store::scrub_text_secrets(text).1 > 0 || !check(text)? {
        return Err("Remove private values before sharing this Forum work item".into());
    }
    Ok(())
}

pub(crate) async fn read(
    state: DaemonState,
    run: Option<String>,
    lookup: ClaimLookup,
) -> Result<ClaimView, Error> {
    with_store(state, move |state, store, check| {
        check_shared(check, &lookup.project)?;
        check_shared(check, &lookup.work_item_id)?;
        let view = store.read_forum_claim(
            &state.host_id().0,
            run.as_deref(),
            &lookup,
            DaemonState::now_secs,
        )?;
        if let Some(holder) = &view.holder {
            check_shared(check, holder)?;
        }
        Ok(view)
    })
    .await
}

async fn with_store<T: Send + 'static>(
    state: DaemonState,
    work: impl FnOnce(&DaemonState, &VaporStore, &TextCheck<'_>) -> Result<T, String> + Send + 'static,
) -> Result<T, Error> {
    use axum::http::StatusCode;
    crate::blocking::run(move || {
        let store = state.vapor_store().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Forum storage unavailable".into(),
            )
        })?;
        state
            .with_forum_quote_check(|check| work(&state, &store, check))
            .map_err(|e| (StatusCode::CONFLICT, e))
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Forum storage worker unavailable".into(),
        )
    })?
}

pub(crate) async fn apply(
    state: DaemonState,
    run: Option<String>,
    command: ClaimCommand,
) -> Result<ClaimReceipt, Error> {
    with_store(state, move |state, store, check| {
        for value in [&command.project, &command.work_item_id, &command.request_id] {
            check_shared(check, value)?;
        }
        if let ClaimOperation::Claim {
            title,
            advisory_paths,
            depends_on,
            ..
        } = &command.operation
        {
            check_shared(check, title)?;
            for value in advisory_paths.iter().chain(depends_on) {
                check_shared(check, value)?;
            }
        }
        let mut receipt = match run.as_deref() {
            Some(id) => {
                store.mission_forum_claim(&state.host_id().0, id, &command, DaemonState::now_secs)
            }
            None => store.person_forum_claim(&state.host_id().0, &command, DaemonState::now_secs),
        }?;
        // Old overlap IDs may have become private since the commit. Check
        // each against the current matcher before returning it on replay.
        let mut visible = Vec::new();
        for id in receipt.overlapping_tasks {
            if vapor_store::scrub_text_secrets(&id).1 == 0 && check(&id)? {
                visible.push(id);
            }
        }
        receipt.overlapping_tasks = visible;
        state.sync_wake().notify_one();
        Ok(receipt)
    })
    .await
}
