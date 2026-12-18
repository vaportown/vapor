// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Read the host's routing policy and preview eligible models without acquiring a lease.
use crate::DaemonState;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;
use vapor_proto::missions::WorkClass;

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/v1/routing/preferences", get(preferences))
        .route("/v1/routing/preview", post(preview))
}

type Reply = Result<Json<Value>, (StatusCode, &'static str)>;

async fn preferences(State(state): State<DaemonState>) -> Reply {
    let home = state.effective_home_dir();
    let prefs =
        crate::blocking::run(move || vapor_providers::mission_routing::load_preferences(&home))
            .await
            .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "Host unavailable"))?
            .map_err(|_| {
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "Check routing preferences on the host",
                )
            })?;
    Ok(Json(json!({"host": state.host_id(), "preferences": prefs})))
}

/// The version already recorded at dispatch chooses the model even if a newer version
/// lands before Rex starts the wrapper, or while it is switching logins.
pub(crate) async fn launch_orders(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
) -> Reply {
    let Some(task) = state.get_task(&id).filter(|task| {
        task.host_id
            .as_ref()
            .is_none_or(|host| host == state.host_id())
    }) else {
        return Err((StatusCode::CONFLICT, "The admitted session is unavailable"));
    };
    let Some(facet) = task.facets.get(crate::scoped_settings::SETTINGS_FACET) else {
        return Ok(Json(Value::Null));
    };
    let Some(hash) = facet.pointer("/config/global").and_then(Value::as_str) else {
        return Err((
            StatusCode::CONFLICT,
            "The recorded routing version is invalid",
        ));
    };
    let hash = hash.to_owned();
    let prefs = crate::blocking::run(move || {
        let db = state.vapor_store().map_err(|_| ())?;
        let bytes = db
            .definition_body_at(vapor_store::definitions::GLOBAL_OWNER, &hash)
            .map_err(|_| ())?
            .ok_or(())?;
        let resolved = crate::scoped_settings::resolved_definition(&bytes).map_err(|_| ())?;
        vapor_core::settings::class_orders(&resolved).map_err(|_| ())
    })
    .await
    .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "Host unavailable"))?
    .map_err(|_| {
        (
            StatusCode::CONFLICT,
            "Cannot read the recorded routing version",
        )
    })?;
    Ok(Json(json!(prefs)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preview {
    project: String,
    cwd: String,
    work_class: WorkClass,
}

pub(crate) async fn project_directory(
    state: &DaemonState,
    project: &str,
    cwd: &str,
) -> Result<PathBuf, String> {
    state.mission_project_directory(project, cwd).await
}

async fn preview(State(state): State<DaemonState>, Json(request): Json<Preview>) -> Reply {
    let cwd = project_directory(&state, &request.project, &request.cwd)
        .await
        .map_err(|_| (StatusCode::BAD_REQUEST, "Select a project on this host"))?;
    let host = state.host_id();
    // The public snapshot omits the sign-in state below a temporary limit.
    let accounts: Vec<_> = state
        .accounts()
        .await
        .into_iter()
        .filter(|a| crate::trail::local_enrollment(a, host))
        .collect();
    let preview = state
        .model_preview(cwd, request.work_class, accounts)
        .await
        .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "Host unavailable"))?;
    if !preview.routes.is_empty() {
        let public: Vec<_> = preview
            .routes
            .iter()
            .map(|r| {
                json!({
                    "family":r.family, "provider":r.provider, "model":r.model,
                    "effort":r.effort, "account_id":r.account_id
                })
            })
            .collect();
        Ok(Json(
            json!({"host":host, "routes":public, "waiting":preview.waiting}),
        ))
    } else {
        Ok(Json(
            json!({"host":host, "routes":[], "waiting":preview.waiting, "reason":"Waiting for an eligible account and model."}),
        ))
    }
}
