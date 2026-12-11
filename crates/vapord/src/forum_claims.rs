// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Private local-person and Mission-pass writers for advisory Forum ownership.
use crate::DaemonState;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    middleware,
    routing::post,
};
use vapor_proto::forum_claim::{ClaimCommand, ClaimOperation, ClaimReceipt};

pub(crate) fn routes(state: DaemonState) -> Router<DaemonState> {
    Router::new()
        .route("/v1/forum/claims", post(person))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .route_layer(middleware::from_fn_with_state(
            state,
            crate::local_auth::person_only,
        ))
}

type Error = (axum::http::StatusCode, String);

async fn person(
    State(state): State<DaemonState>,
    Json(command): Json<ClaimCommand>,
) -> Result<Json<ClaimReceipt>, Error> {
    apply(state, None, command).await.map(Json)
}

pub(crate) async fn apply(
    state: DaemonState,
    run: Option<String>,
    command: ClaimCommand,
) -> Result<ClaimReceipt, Error> {
    use axum::http::StatusCode;
    crate::blocking::run(move || {
        let store = state.vapor_store().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Forum storage unavailable".into(),
            )
        })?;
        let receipt = state
            .with_forum_quote_check(|check| {
                let checked = |text: &str| -> Result<(), String> {
                    if vapor_store::scrub_text_secrets(text).1 > 0 || !check(text)? {
                        return Err(
                            "Remove private values before sharing this Forum work item".into()
                        );
                    }
                    Ok(())
                };
                for value in [&command.project, &command.work_item_id, &command.request_id] {
                    checked(value)?;
                }
                if let ClaimOperation::Claim {
                    title,
                    advisory_paths,
                    depends_on,
                    ..
                } = &command.operation
                {
                    checked(title)?;
                    for value in advisory_paths.iter().chain(depends_on) {
                        checked(value)?;
                    }
                }
                let mut receipt = match run.as_deref() {
                    Some(id) => store.mission_forum_claim(
                        &state.host_id().0,
                        id,
                        &command,
                        DaemonState::now_secs,
                    ),
                    None => store.person_forum_claim(
                        &state.host_id().0,
                        &command,
                        DaemonState::now_secs,
                    ),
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
                Ok(receipt)
            })
            .map_err(|e| (StatusCode::CONFLICT, e))?;
        state.sync_wake().notify_one();
        Ok(receipt)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Forum storage worker unavailable".into(),
        )
    })?
}
