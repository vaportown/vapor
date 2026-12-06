//! Read the host's routing policy and preview eligible models without acquiring a lease.
use crate::DaemonState;
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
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
    let path = Path::new(cwd);
    if !path.is_absolute() {
        return Err("Choose an absolute project directory.".into());
    }
    let path = path
        .canonicalize()
        .map_err(|_| "The project directory is unavailable.")?;
    if path.is_dir()
        && state.list_projects().await.iter().any(|p| {
            p.host_id.as_ref() == Some(state.host_id())
                && p.name == project
                && Path::new(&p.path).canonicalize().ok().as_deref() == Some(path.as_path())
        })
    {
        return Ok(path);
    }
    Err("Select a project and its matching directory on this host.".into())
}

async fn preview(State(state): State<DaemonState>, Json(request): Json<Preview>) -> Reply {
    let cwd = project_directory(&state, &request.project, &request.cwd)
        .await
        .map_err(|_| (StatusCode::BAD_REQUEST, "Select a project on this host"))?;
    let home = state.effective_home_dir();
    let host = state.host_id();
    let accounts: Vec<_> = state
        .snapshot()
        .await
        .accounts
        .into_iter()
        .filter(|a| crate::trail::local_ready(a, host))
        .collect();
    let routes = crate::blocking::run(move || {
        vapor_providers::mission_routing::resolve(&home, &cwd, request.work_class, &accounts)
    })
    .await
    .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "Host unavailable"))?;
    match routes {
        Ok(routes) if !routes.is_empty() => {
            let public: Vec<_> = routes
                .iter()
                .map(|r| {
                    json!({
                        "family":r.family, "provider":r.provider, "model":r.model,
                        "effort":r.effort, "account_id":r.account_id
                    })
                })
                .collect();
            Ok(Json(json!({"host":host, "routes":public})))
        }
        _ => Ok(Json(
            json!({"host":host, "routes":[], "reason":"Waiting for an eligible account and model."}),
        )),
    }
}
