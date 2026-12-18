// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Read the host's routing policy and preview eligible models without acquiring a lease.
use crate::{DaemonState, events_v2::Guard, http::PrivateJson, prompt_history::Origin};
use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use vapor_core::mission_routing::MissionRoutingPreferences;
use vapor_proto::missions::WorkClass;

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/v1/routing/preferences", get(preferences))
        .route("/v1/routing/preview", post(preview))
}

/// The local router supplies the person and origin checks for both methods.
pub(crate) fn review_routes() -> Router<DaemonState> {
    Router::new().route("/v1/routing/review", get(review).post(save))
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

// spec[impl routing.config.visible] spec[impl routing.decision.no-prompt-text]
// Example for a standard text turn after any earned reset. Do not reserve
// a login or send a prompt. Only the person sees the eligible login count.
async fn review(
    State(state): State<DaemonState>,
    Extension(g): Extension<Arc<Guard>>,
    peer: Origin,
    h: HeaderMap,
) -> Response {
    use vapor_core::{
        contracts::LimitDecision,
        ranking::{LimitContext, decide_on_limit, is_account_eligible, rank_accounts},
    };
    if let Some(r) = crate::http::local_person_refusal(&state, &g, &h, peer.map(|p| p.0.0)) {
        return r;
    }
    let scoped = state.routing_scoped();
    let preferences = if let Some(snapshot) = state.scoped_snapshot().await {
        snapshot.preferences.clone()
    } else {
        let home = state.effective_home_dir();
        let Ok(Ok(value)) =
            crate::blocking::run(move || vapor_providers::mission_routing::load_preferences(&home))
                .await
        else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        value
    };
    let host = state.host_id();
    // Resolve the native owner before testing readiness. Only local
    // enrollments can reach this point. Compare their pins in one spelling
    // for both the initial ranking and the simulated switch.
    let mut accounts = state.catalog_accounts().await;
    for account in &mut accounts {
        if account.pinned_host.is_some() {
            account.pinned_host = Some(host.clone());
        }
    }
    let now = DaemonState::now_secs();
    let ready: Vec<_> = rank_accounts(&accounts, now)
        .into_iter()
        .filter(|a| is_account_eligible(a, host, &[], false, now))
        .collect();
    let example = ready.first().map(|a| {
        let decision = decide_on_limit(
            &accounts,
            &LimitContext {
                current_provider: a.provider,
                has_queued_images: false,
                current_tier: vapor_proto::ModelTier::Standard,
                earned_reset_tried: true,
                host_id: host.clone(),
                now_secs: now,
                current_account: a.id.clone(),
                exclude_accounts: vec![],
            },
            state.policy(),
        );
        let destination = match decision {
            LimitDecision::SwitchAccount { provider, .. } => Some(provider),
            _ => None,
        };
        json!({"from":a.provider,"to":destination})
    });
    (
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "host":host,"preferences":preferences,"managed":scoped,
            "ready":ready.iter().map(|a|a.provider).collect::<Vec<_>>(),
            "allow_cross_provider":state.policy().allow_cross_provider,
            "allow_model_fallback":state.policy().allow_model_fallback,
            "example":example
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    host: String,
    expected: MissionRoutingPreferences,
    preferences: MissionRoutingPreferences,
}

// spec[impl routing.config.conditional-write+2]
async fn save(
    State(state): State<DaemonState>,
    Extension(g): Extension<Arc<Guard>>,
    peer: Origin,
    h: HeaderMap,
    PrivateJson(edit): PrivateJson<Edit>,
) -> Response {
    if let Some(r) = crate::http::local_person_refusal(&state, &g, &h, peer.map(|p| p.0.0)) {
        return r;
    }
    if edit.host != state.host_id().0 || state.routing_scoped() {
        return StatusCode::CONFLICT.into_response();
    }
    if edit.expected.validate().is_err() || edit.preferences.validate().is_err() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let home = state.effective_home_dir();
    match crate::blocking::run(move || {
        vapor_providers::mission_routing::save_reviewed_preferences(
            &home,
            &edit.expected,
            &edit.preferences,
        )
    })
    .await
    {
        Ok(Ok(true)) => Json(json!({"saved":true})).into_response(),
        Ok(Ok(false)) => StatusCode::CONFLICT.into_response(),
        _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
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
    let preview = state
        .model_preview(cwd, request.work_class)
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

// spec[verify harness.slot.exclusive-switching]
#[tokio::test]
async fn review_shows_only_the_local_native_owner_and_respects_a_hostname_pin() {
    use axum::body::Body;
    use tower::ServiceExt;
    use vapor_proto::{AccountId, AccountReadiness, AccountRecord, HostId, ProviderKind};
    let home = tempfile::tempdir().unwrap();
    let state = DaemonState::new(
        Default::default(),
        Some(home.path().join("pool.json")),
        None,
    )
    .with_home_dir(home.path().to_owned());
    state.set_local_token("owner-fixture".into());
    let legacy = AccountRecord {
        id: AccountId("antigravity:local".into()),
        provider: ProviderKind::Antigravity,
        label: "Legacy".into(),
        readiness: AccountReadiness::Ready,
        usage: None,
        host_id: None,
        pinned_host: None,
        config_dir: None,
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: true,
        facets: Default::default(),
    };
    let mut active = legacy.clone();
    active.id = AccountId("antigravity:named".into());
    active.facets.insert(
        vapor_proto::EXCLUSIVE_SLOT_FACET.into(),
        json!({"state":"active"}),
    );
    active.readiness = AccountReadiness::Held {
        reason: "manual".into(),
    };
    let mut local = legacy.clone();
    local.id = AccountId("claude:personal".into());
    local.provider = ProviderKind::Claude;
    local.pinned_host = Some(HostId(crate::state::local_hostname()));
    let mut away = local.clone();
    away.id = AccountId("claude:remote".into());
    away.pinned_host = Some(HostId("elsewhere.invalid".into()));
    for account in [legacy, active, local, away] {
        state.ledger().write().await.upsert_account(account);
    }
    let req = axum::http::Request::get("/v1/routing/review")
        .header("authorization", "Bearer owner-fixture")
        .body(Body::empty())
        .unwrap();
    let reply = crate::http::router(state).oneshot(req).await.unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    let body = axum::body::to_bytes(reply.into_body(), 16384)
        .await
        .unwrap();
    let review: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(review["ready"], json!(["claude"]));
    assert_eq!(review["example"], json!({"from":"claude","to":null}));
}
