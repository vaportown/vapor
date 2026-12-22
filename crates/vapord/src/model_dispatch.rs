// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::events_v2::HostRule;
use crate::state::{DaemonState, DispatchError};
use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, State},
    http::{HeaderMap, Method, StatusCode},
    routing::post,
};
use serde_json::{Value, json};
use std::path::PathBuf;
use vapor_core::mission_routing::{MissionRoutingPreferences, ModelFamily};
use vapor_proto::{
    ProviderKind,
    dispatch::{ModelChoice, RoutedDispatchRequest, RoutedDispatchResponse},
    missions::WorkClass,
};

const PREFERENCES_UNREADABLE: &str =
    "Vapor couldn't read the routing preferences. Run vapor routing show on this host.";
const PROVIDER_CONFLICT: &str =
    "This selection conflicts with the assigned provider. Choose a model for that provider.";
const NO_READY_HARNESS: &str =
    "No harness is ready for this selection on this host. Check Harnesses for limits or sign-in.";
const MODELS_UNVERIFIED: &str =
    "Vapor couldn't verify available models on this host. Check Harnesses and retry.";
const NO_MATCHING_MODEL: &str =
    "Vapor found no matching model on this host. Choose another model or check Harnesses.";
const FRONTIER_LIMIT: &str = "Frontier limits block this selection. Check usage in Harnesses or pick a model under Standard.";
const NO_CODEX: &str = "No Codex harness is ready on this host. Check Harnesses for limits or sign-in, or choose Auto to let Vapor pick a model.";
const NO_CLAUDE: &str = "No Claude Code harness is ready on this host. Check Harnesses for limits or sign-in, or choose Auto to let Vapor pick a model.";
const NO_ANTIGRAVITY: &str = "No Antigravity harness is ready on this host. Check Harnesses for limits or sign-in, or choose Auto to let Vapor pick a model.";

/// `POST /v2/dispatch`, which starts a session with a chosen model. Every caller passes the
/// page guard, and [`dispatch`] then accepts only the person. The routes for another network
/// interface leave this one out.
pub(crate) fn routes(
    state: DaemonState,
    rule: HostRule,
    auth_token: Option<String>,
) -> Router<DaemonState> {
    let action = Router::new()
        .route("/v2/dispatch", post(dispatch))
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024));
    if rule == HostRule::Relay {
        // Only the host's authenticated device channel builds this router. The
        // allowlist grants precisely this action and no other event-store writes.
        action.layer(Extension(rule))
    } else {
        crate::events_v2::guarded(action, state, rule, auth_token)
    }
}

#[derive(serde::Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Input {
    Prompt(RoutedDispatchRequest),
    WithCapture {
        capture: crate::files::capture::Capture,
        prompt: String,
        project: Option<String>,
        cwd: Option<String>,
        host_id: vapor_proto::HostId,
        route: vapor_proto::dispatch::DispatchRoute,
    },
}

async fn dispatch(
    State(state): State<DaemonState>,
    Extension(rule): Extension<HostRule>,
    writer: Option<Extension<crate::tokens::Writer>>,
    peer: Option<Extension<ConnectInfo<crate::http::Peer>>>,
    headers: HeaderMap,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
    Json(input): Json<Input>,
) -> Result<Json<RoutedDispatchResponse>, (StatusCode, Json<Value>)> {
    let (mut req, capture) = match input {
        Input::Prompt(request) => (request, None),
        Input::WithCapture {
            prompt,
            project,
            cwd,
            host_id,
            route,
            capture,
        } => (
            RoutedDispatchRequest {
                prompt,
                project,
                cwd,
                host_id: Some(host_id),
                route,
                receipt: None,
                provider: None,
            },
            Some(capture),
        ),
    };
    let refused = |status, reason: &str| (status, Json(json!({"error": reason})));
    if rule == HostRule::Relay {
        crate::events_v2::check_page_headers(rule, &Method::POST, &headers)
            .map_err(|(s, m)| refused(s, m))?;
        if req.host_id.as_ref() != Some(state.host_id()) {
            return Err(refused(
                StatusCode::CONFLICT,
                "Select the host that will run this session.",
            ));
        }
    } else if !matches!(writer, Some(Extension(crate::tokens::Writer::Person))) {
        return Err(refused(
            StatusCode::FORBIDDEN,
            "Starting this session requires the person.",
        ));
    }
    if rule != HostRule::Relay {
        let peer = peer.map(|Extension(ConnectInfo(peer))| peer);
        let caller = state.clone();
        if !matches!(
            crate::blocking::run(move || crate::connections::not_from_a_session(&caller, peer))
                .await,
            Ok(Ok(()))
        ) {
            return Err(refused(
                StatusCode::FORBIDDEN,
                "Starting this session requires the person.",
            ));
        }
    }
    // A launch receipt belongs to the person on one local host. Run the same caller
    // checks on a receipt read and on a start, including after the session attaches.
    if req.receipt.is_some()
        && (!matches!(rule, HostRule::Socket | HostRule::Loopback(_))
            || req.host_id.as_ref() != Some(state.host_id()))
    {
        return Err(refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Select the local host for this launch receipt.",
        ));
    }
    if let Err(reason) = vapor_core::dispatch::check_direct_prompt(&req.prompt) {
        return Err(refused(StatusCode::UNPROCESSABLE_ENTITY, &reason));
    }
    if req.route.ultra {
        return Err(refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "This host has no qualified Ultra launch mode. Turn off Ultra or select another host.",
        ));
    }
    let person = capture.is_none()
        && rule != HostRule::Remote
        && !matches!(
            req.receipt.as_ref().map(|r| r.action),
            Some(vapor_proto::dispatch::ReceiptAction::Check)
        )
        && crate::writing_links::attributed(
            &state,
            req.host_id.as_ref(),
            query.as_deref(),
            &headers,
        );
    let writing = crate::writing_links::prompt(&state, &req.prompt, person).await;
    let mut attached_file = None;
    if let Some(capture) = capture {
        if rule != HostRule::Relay {
            return Err(refused(
                StatusCode::FORBIDDEN,
                "Attach files from a paired device.",
            ));
        }
        // The generated file instruction must never stand in for the person's prompt.
        if vapor_core::dispatch::extract_at_project(&req.prompt)
            .1
            .is_empty()
        {
            return Err(refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Write a prompt before attaching a file.",
            ));
        }
        // Reserve the reference before importing. No mobile path or original
        // file name enters the prompt, task, or event log.
        let reference = |id: &str| {
            format!("\n\nRead the attached file on this host with `vapor files cat {id}`.")
        };
        if req.prompt.len() + reference("f_00000000000000000000000000").len()
            > vapor_core::dispatch::MAX_DIRECT_PROMPT_BYTES
        {
            return Err(refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Shorten the prompt to fit the file reference.",
            ));
        }
        let id = capture.import(state.clone()).await?;
        req.prompt.push_str(&reference(id.as_str()));
        attached_file = Some(id);
    }
    let receipt = req.receipt.clone();
    let result = crate::spawn_background(async move {
        let (response, fresh) = state.dispatch_routed(req, attached_file).await?;
        if fresh && let Some(writing) = writing {
            writing.confirm(&state, &response.task).await;
        }
        Ok(state.presented_dispatch(response))
    })
    .await
    .map_err(|_| {
        refused(
            StatusCode::BAD_GATEWAY,
            "The host did not confirm the session start.",
        )
    })?;
    result.map(|response| Json(RoutedDispatchResponse { task:response.task, receipt })).map_err(|error| match error {
        DispatchError::BadRequest(detail) => {
            let message = match detail.as_str() {
                PREFERENCES_UNREADABLE | PROVIDER_CONFLICT | NO_READY_HARNESS
                | MODELS_UNVERIFIED | NO_MATCHING_MODEL | FRONTIER_LIMIT
                | NO_CODEX | NO_CLAUDE | NO_ANTIGRAVITY => detail.as_str(),
                crate::state::DISPATCH_KEY_CONFLICT => crate::state::DISPATCH_KEY_CONFLICT,
                crate::state::REX_PREFLIGHT_FAILED => crate::state::REX_PREFLIGHT_FAILED,
                crate::rex_client::MODEL_WRAPPER_UNAVAILABLE => crate::rex_client::MODEL_WRAPPER_UNAVAILABLE,
                "prompt must not be empty" => "Enter a prompt.",
                "dispatch targets a different host" => "Select the host that will run this session.",
                _ => "Check the selected host, project and folder.",
            };
            refused(StatusCode::UNPROCESSABLE_ENTITY, message)
        }
        DispatchError::Failed(_) => refused(
            StatusCode::BAD_GATEWAY,
            "The host did not confirm the session start. Check the session list before sending again.",
        ),
    })
}

/// Capture the allowed order once. Both the daemon and the wrapper resolve real
/// offers from the enrolled harnesses. A missing offer can never widen the order.
pub(crate) async fn admit(
    state: &DaemonState,
    cwd: PathBuf,
    class: WorkClass,
    choice: ModelChoice,
    pinned_provider: Option<ProviderKind>,
    scoped: Option<&crate::scoped_settings::Snapshot>,
) -> Result<(Vec<ModelFamily>, ProviderKind), DispatchError> {
    let home = state.effective_home_dir();
    let prefs = scoped.map(|s| s.preferences.clone());
    let accounts = state.ready_catalog_accounts().await;
    let policy = state.policy().clone();
    let refuse = |reason: &str| DispatchError::BadRequest(reason.into());
    crate::blocking::run(move || {
        let prefs = match prefs {
            Some(prefs) => prefs,
            None => vapor_providers::mission_routing::load_preferences(&home)
                .map_err(|_| refuse(PREFERENCES_UNREADABLE))?,
        };
        let mut order = prefs.choice_order(class, choice);
        order.retain(|family| pinned_provider.is_none_or(|p| family.provider() == p));
        if order.is_empty() {
            return Err(refuse(PROVIDER_CONFLICT));
        }
        if !accounts
            .iter()
            .any(|a| order.iter().any(|family| family.provider() == a.provider))
        {
            // Only an explicit family identifies one provider. Auto cannot override a pin.
            let reason = match order.as_slice() {
                [family] if choice != ModelChoice::Auto && pinned_provider.is_none() => {
                    match family.provider() {
                        ProviderKind::Codex => NO_CODEX,
                        ProviderKind::Claude => NO_CLAUDE,
                        ProviderKind::Antigravity => NO_ANTIGRAVITY,
                    }
                }
                _ => NO_READY_HARNESS,
            };
            return Err(refuse(reason));
        }
        let fixed = MissionRoutingPreferences::fixed_order(order.clone());
        let routes = vapor_providers::mission_routing::resolve_for_admission(
            &home, &cwd, class, &accounts, &fixed,
        )
        .map_err(|_| refuse(MODELS_UNVERIFIED))?;
        // Only confirmed offers reach the Frontier check.
        if routes.is_empty() {
            return Err(refuse(NO_MATCHING_MODEL));
        }
        let route = routes
            .iter()
            .find(|r| {
                r.family.tier() != vapor_proto::ModelTier::Frontier
                    || accounts.iter().any(|a| {
                        a.id == r.account_id && vapor_core::ranking::can_use_frontier(a, &policy)
                    })
            })
            .ok_or_else(|| refuse(FRONTIER_LIMIT))?;
        Ok((order, route.provider))
    })
    .await
    .map_err(|_| DispatchError::Failed("Model discovery did not finish.".into()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    async fn start(app: &Router, token: Option<&str>, body: &Value) -> StatusCode {
        let mut request = Request::post("/v2/dispatch").header("content-type", "application/json");
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let request = request.body(Body::from(body.to_string())).unwrap();
        app.clone().oneshot(request).await.unwrap().status()
    }

    #[tokio::test]
    async fn only_the_person_on_this_host_can_start_a_session_with_a_chosen_model() {
        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("local-test".into());
        let (wrapper, session) = state.tokens().issue("fixture", "test").unwrap().unwrap();
        let app = crate::http::router(state.clone());
        let body = json!({"prompt":"work","route":{"choice":"auto","ultra":true}});
        for (token, expected) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some(wrapper.as_str()), StatusCode::FORBIDDEN),
            (Some(session.as_str()), StatusCode::FORBIDDEN),
            // The person passes both guards, and only the unavailable mode stops this start.
            (Some("local-test"), StatusCode::UNPROCESSABLE_ENTITY),
        ] {
            assert_eq!(start(&app, token, &body).await, expected, "{token:?}");
        }
        assert!(state.list_tasks().is_empty());
    }
}
