// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A session can read, add, sign in to, or renew a login. The event log records the session.
//! Only the person can remove a login, lift an old hold, choose the active login, or spend
//! a free reset.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use vapor_proto::{AccountRecord, ProviderKind};
use vapor_providers::codex_rpc::ClaimRequester;

use crate::connections::{from_a_wrapper, not_from_a_session};
use crate::events_v2::Guard;
use crate::http::Peer;
use crate::state::DaemonState;
use crate::tokens::Writer;

type Refusal = (StatusCode, String);

fn only_the_person() -> Refusal {
    let why = "only the person can do this, in a terminal of their own";
    (StatusCode::FORBIDDEN, why.into())
}

/// Looks at processes, which can take long on a busy computer.
async fn off_thread<T: Send + 'static>(
    check: impl FnOnce() -> Result<T, Refusal> + Send + 'static,
) -> Result<T, Refusal> {
    crate::blocking::run(check)
        .await
        .map_err(|error| (StatusCode::SERVICE_UNAVAILABLE, error.to_string()))?
}

/// Reads a new login of this machine at once, so that the person sees what it has left before
/// the daemon's next turn. The reading goes on without this request.
pub(crate) async fn read_new(state: &DaemonState, login: &AccountRecord) {
    let folder = login.config_dir.as_deref().map(Path::new);
    let known = folder.is_some_and(Path::is_dir) || login.provider == ProviderKind::Antigravity;
    if known && crate::trail::local_enrollment(login, state.host_id()) {
        let _ = state.probe_local_usage_shared(Duration::ZERO).await;
    }
}

/// Whoever changes a login, by the token that the page guard accepted: the person, or a session.
pub(crate) struct By(pub(crate) Writer);

impl FromRequestParts<DaemonState> for By {
    type Rejection = Refusal;

    async fn from_request_parts(parts: &mut Parts, state: &DaemonState) -> Result<Self, Refusal> {
        let writer = parts.extensions.get::<Writer>().cloned();
        let writer = writer.ok_or_else(only_the_person)?;
        if writer == Writer::Person {
            let peer = parts.extensions.get::<ConnectInfo<Peer>>();
            let peer = peer.map(|peer| peer.0.named_by(&parts.headers));
            let state = state.clone();
            off_thread(move || Ok(not_from_a_session(&state, peer)?)).await?;
        }
        Ok(Self(writer))
    }
}

/// The person, for what no session does.
pub(crate) struct ByThePerson;

impl FromRequestParts<DaemonState> for ByThePerson {
    type Rejection = Refusal;

    async fn from_request_parts(parts: &mut Parts, state: &DaemonState) -> Result<Self, Refusal> {
        match By::from_request_parts(parts, state).await?.0 {
            Writer::Person => Ok(Self),
            _ => Err(only_the_person()),
        }
    }
}

/// Who claims a reset: the person, or a session's wrapper at a limit. The wrapper of a session
/// that began under 0.7 sends no token, so its process counts.
pub(crate) async fn claimer(
    state: &DaemonState,
    guard: Arc<Guard>,
    headers: HeaderMap,
    peer: Option<Peer>,
) -> Result<ClaimRequester, Refusal> {
    let state = state.clone();
    off_thread(move || {
        let named = peer.map(|peer| peer.named_by(&headers));
        let writer = guard.authenticated_writer(&headers, named).ok();
        match writer {
            Some(Writer::Person) if not_from_a_session(&state, named).is_ok() => {
                Ok(ClaimRequester::Person)
            }
            Some(Writer::Wrapper { .. }) => Ok(ClaimRequester::Unattended),
            Some(Writer::Session { .. }) => Err(only_the_person()),
            _ if from_a_wrapper(&state, peer) => Ok(ClaimRequester::Unattended),
            _ => Err(only_the_person()),
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use serde_json::{Value, json};
    use tower::ServiceExt as _;

    /// This test's process stands in for a session's wrapper, and a child of it for the agent.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_session_changes_logins_with_its_token_and_only_the_person_removes_one() {
        let dir = crate::TempDir::new("vapord-logins");
        let pool = Some(dir.join("pool.json"));
        let state = DaemonState::load_or_new(Default::default(), pool, None)
            .unwrap()
            .with_home_dir(dir.to_path_buf());
        state.set_local_token("person".into());
        let mut agent = std::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let inside = Peer::Process(agent.id());
        let wrapper = Peer::Process(std::process::id());
        let terminal = Peer::Process(1);
        let send =
            async |method: &str, path: &str, token: Option<&str>, peer: Peer, body: Value| {
                let mut request = Request::builder()
                    .method(method)
                    .uri(format!("/v1/{path}"))
                    .header("content-type", "application/json")
                    .extension(ConnectInfo(peer));
                if let Some(token) = token {
                    request = request.header("authorization", format!("Bearer {token}"));
                }
                let request = request.body(Body::from(body.to_string())).unwrap();
                let router = crate::http::router(state.clone());
                router.oneshot(request).await.unwrap().status().as_u16()
            };
        let here = state.host_id().clone();
        // A Claude login without a profile starts no usage probe. Antigravity
        // probes on add, which can leave the first Home read without rows.
        let session = json!({
            "session_id": "one", "pid": std::process::id(), "host_id": here, "cwd": "/work",
            "account_id": "claude:a", "provider": "claude",
        });
        assert_eq!(
            send("POST", "sessions/adopt", None, wrapper, session).await,
            200
        );
        let (wrappers, agents) = state.tokens().issue("one", "report").unwrap().unwrap();
        let login = json!({
            "id": "claude:a", "label": "a", "provider": "claude", "readiness": "ready",
            "active_sessions": 0, "active_frontier_sessions": 0, "supports_images": true,
        });

        // A token counts only where its owner is.
        let check = async |method: &str, path: &str, body: Value, a_session_may: bool| {
            let ask = async |token, peer| send(method, path, token, peer, body.clone()).await;
            assert_ne!(ask(None, terminal).await, 200, "{method} {path}");
            assert_eq!(ask(Some("person"), inside).await, 403, "{method} {path}");
            let expected = if a_session_may { 200 } else { 403 };
            assert_eq!(
                ask(Some(&*agents), inside).await,
                expected,
                "{method} {path}"
            );
            assert_eq!(ask(Some("person"), terminal).await, 200, "{method} {path}");
        };
        let profile = vapor_proto::AgySignIn::ROUTE.strip_prefix("/v1/").unwrap();
        let preflight = vapor_proto::AgySignIn::CHECK.strip_prefix("/v1/").unwrap();
        check("POST", preflight, json!({}), false).await;
        // [usage.actions] A session cannot enroll a folder or set a default,
        // even with a payload naming an actual local login.
        let command = json!({"email": "work@example.org", "id":"agy:work", "prefer":true});
        for (token, peer) in [(Some(&*agents), inside), (Some("person"), inside)] {
            assert_eq!(
                send("POST", profile, token, peer, command.clone()).await,
                403
            );
        }
        check("POST", "accounts", login.clone(), true).await;
        assert!(
            !state.has_read_logins(),
            "the fixture started a usage probe"
        );
        let usage = crate::home::usage::read(&state);
        assert_eq!(usage.logins.len(), 1, "{:?}", usage.outlook);
        let changed = usage.logins[0].changed.clone();
        let changed = changed.map(|change| (change.what, change.by));
        let record = state.task_id_for_session("one");
        assert_eq!(changed, Some((vapor_proto::home::Changed::Added, record)));
        // [usage.actions] Older clients can't pause a login, even for an hour.
        let id = vapor_proto::AccountId("claude:a".into());
        for (token, peer) in [(Some(&*agents), inside), (Some("person"), terminal)] {
            for body in [
                json!({}),
                json!({"until_secs": DaemonState::now_secs() + 3600}),
            ] {
                let status = send("POST", "accounts/claude:a/hold", token, peer, body).await;
                assert_eq!(status, 404);
                assert_eq!(
                    state.account(&id).await.unwrap().readiness,
                    vapor_proto::AccountReadiness::Ready
                );
            }
        }
        for until in [None, Some(DaemonState::now_secs() + 60)] {
            let mut old = login.clone();
            old["readiness"] = json!(vapor_core::ranking::hold_readiness("old".into(), until));
            assert_eq!(
                send("POST", "accounts", Some(&agents), inside, old).await,
                400
            );
            assert_eq!(
                state.account(&id).await.unwrap().readiness,
                vapor_proto::AccountReadiness::Ready
            );
        }
        state
            .hold_account(&id, "from an earlier release".into())
            .await
            .unwrap();
        check("POST", "accounts/claude:a/unhold", json!({}), false).await;
        let claim = "accounts/claude:a/claim-reset";
        check("POST", claim, json!({}), false).await;

        // At a limit, a session's own wrapper claims. One that began under 0.7 sends no token.
        for token in [Some(&*wrappers), None] {
            assert_eq!(send("POST", claim, token, wrapper, json!({})).await, 200);
        }
        assert_eq!(send("POST", claim, None, inside, json!({})).await, 403);
        let lease = json!({
            "session_id": "one", "host_id": here, "provider": "claude", "tier": "standard",
            "exclude_accounts": [], "allow_model_fallback": false, "allow_cross_provider": false,
            "has_queued_images": false, "ttl_secs": 60,
        });
        assert_eq!(
            send("POST", "leases/acquire", None, wrapper, lease).await,
            200
        );
        check("DELETE", "accounts/claude:a?force=true", json!({}), false).await;

        // The log says who it was.
        let record = state.task_id_for_session("one");
        let db = state.vapor_store().unwrap();
        let log = db.events_after("", 0, 500, &Default::default()).unwrap();
        let changes = log.events.iter().filter_map(|event| {
            let by = event.data["by"].as_str()?;
            Some((event.event_type.as_str(), by, event.refs.session.clone()))
        });
        assert_eq!(
            changes.collect::<Vec<_>>(),
            [
                ("harness.added", "session", record),
                ("harness.released", "person", None),
                ("harness.reset.claimed", "person", None),
            ]
        );
        drop(agent.stdin.take());
        agent.wait().unwrap();
    }
}
