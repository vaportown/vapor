// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use crate::{DaemonState, http::PrivateJson, prompt_history::Origin, tokens::Writer};
use axum::{
    Extension, Json,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use vapor_proto::{
    AccountId, ProviderKind, TaskState,
    guidance::{Instruction, Request},
};

type Failure = (StatusCode, String);

#[derive(PartialEq)]
struct Reader {
    account: AccountId,
    client: ProviderKind,
    separate: bool,
}

fn denied() -> Failure {
    (
        StatusCode::FORBIDDEN,
        "Read guidance from a local terminal or active Vapor session. \
        Edit or preview it only from your own terminal."
            .to_owned(),
    )
}

fn switching() -> Failure {
    (
        StatusCode::TOO_EARLY,
        "Read guidance again after the login switch.".to_owned(),
    )
}

// [field.project] [usage.same-files] The caller supplies a login only for a
// person's preview. A session's login can change without its credential changing.
fn reader(
    state: &DaemonState,
    writer: &Writer,
    id: Option<&str>,
    folder: &str,
    preview: Option<&AccountId>,
) -> Result<Reader, Failure> {
    let ledger = state.ledger().blocking_read();
    let (account, provider) = match (id, writer, preview) {
        (None, Writer::Person, Some(account)) => (account.clone(), None),
        (Some(id), Writer::Session { session }, None) => {
            let task = state.get_task(id).ok_or_else(denied)?;
            if task.cwd != folder
                || task.session_id.as_ref().is_none_or(|s| s.0 != *session)
                || task.host_id.as_ref() != Some(state.host_id())
                || !matches!(
                    task.state,
                    TaskState::Working | TaskState::Waiting | TaskState::Idle
                )
            {
                return Err(denied());
            }
            let account = task.account_id.ok_or_else(denied)?;
            // The next login can start while the task names the original one.
            // A registration after an outage can also outlive its lease.
            let now = DaemonState::now_secs();
            if ledger.leases().any(|lease| {
                lease.session_id.0 == *session
                    && lease.expires_at_secs > now
                    && (lease.account_id != account || lease.provider != task.provider)
            }) {
                return Err(switching());
            }
            (account, Some(task.provider))
        }
        _ => return Err(denied()),
    };
    let row = ledger
        .get_account(&account)
        .filter(|row| crate::trail::local_enrollment(row, state.host_id()))
        .filter(|row| provider.is_none_or(|client| client == row.provider))
        .ok_or_else(|| {
            if preview.is_some() {
                (
                    StatusCode::BAD_REQUEST,
                    "Choose a local login from vapor harness ls.".to_owned(),
                )
            } else {
                denied()
            }
        })?;
    Ok(Reader {
        account,
        client: row.provider,
        separate: row.is_separate(),
    })
}

pub(crate) async fn handle(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    peer: Origin,
    PrivateJson(request): PrivateJson<Request>,
) -> Response {
    let peer = peer.map(|p| p.0.0);
    let result = crate::blocking::run(move || {
        let (folder, id) =
            crate::field::caller(&state, &writer, peer, request.folder).ok_or_else(denied)?;
        if id.is_some() && (request.edit.is_some() || request.preview.is_some()) {
            return Err(denied());
        }
        if request.edit.is_some() && request.preview.is_some() {
            return Err((
                StatusCode::BAD_REQUEST,
                "Preview a login without editing guidance.".into(),
            ));
        }
        let project = vapor_field::project(&folder).ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "Open the project folder first.".to_owned(),
            )
        })?;
        let db = state.vapor_store().map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Vapor could not open guidance.".to_owned(),
            )
        })?;
        let conflict = |message| (StatusCode::CONFLICT, message);
        if let Some(edit) = request.edit {
            edit.validate()
                .map_err(|message| conflict(message.into()))?;
            let check = |text: &str| {
                if vapor_core::secrets::redact_secrets(text) != text
                    || vapor_store::scrub_text_secrets(text).1 != 0
                {
                    return Err(conflict(
                        "Leave private values out of shared guidance.".into(),
                    ));
                }
                Ok(())
            };
            check(&edit.topic)?;
            if let Instruction::Share { text, .. } = &edit.instruction {
                check(text)?;
            }
            return db
                .edit_guidance(&project, &edit)
                .map(|entry| Some(vec![entry]))
                .map_err(conflict);
        }
        if id.is_none() && request.preview.is_none() {
            return db.guidance(&project, None).map(Some).map_err(conflict);
        }
        let current = || {
            reader(
                &state,
                &writer,
                id.as_deref(),
                &folder,
                request.preview.as_ref(),
            )
        };
        let before = current()?;
        if before.separate {
            // Only the person needs to distinguish a separate login from a
            // login without matching topics. Sessions always receive a list.
            return Ok(request.preview.is_none().then(Vec::new));
        }
        let entries = db
            .guidance(&project, Some(before.client))
            .map_err(conflict)?;
        // Don't hold the ledger across SQLite work or send an earlier login's reply.
        if current()? != before {
            return Err(switching());
        }
        Ok(Some(entries))
    })
    .await;
    match result {
        Ok(Ok(Some(reply))) => ([(header::CACHE_CONTROL, "no-store")], Json(reply)).into_response(),
        Ok(Ok(None)) => (
            StatusCode::NO_CONTENT,
            [(header::CACHE_CONTROL, "no-store")],
        )
            .into_response(),
        Ok(Err((status, message))) => (
            status,
            Json(serde_json::json!({"error":message.trim_end_matches('.')})),
        )
            .into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::sessions::tests::task;
    use axum::{
        body::{Body, to_bytes},
        http::Request as HttpRequest,
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use vapor_core::RoutingPolicy;
    use vapor_proto::{SessionId, guidance::ROUTE};

    fn login(id: &str, provider: ProviderKind) -> vapor_proto::AccountRecord {
        serde_json::from_value(json!({
            "id": id, "label": id, "provider": provider, "readiness": "ready",
            "active_sessions": 0, "active_frontier_sessions": 0, "supports_images": true,
        }))
        .unwrap()
    }

    async fn send(state: &DaemonState, who: &str, body: Value, expected: StatusCode) -> Value {
        let request = HttpRequest::post(ROUTE)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {who}"))
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = crate::http::router(state.clone())
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
        if expected.is_success() {
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        }
        let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    // [field.project]
    #[tokio::test]
    async fn sessions_read_only_their_client_and_starting_project() {
        let dir = tempfile::tempdir().unwrap();
        let one = dir.path().join("one");
        let two = dir.path().join("two");
        for path in [&one, &two] {
            std::fs::create_dir(path).unwrap();
        }
        let state = DaemonState::new(
            RoutingPolicy::default(),
            Some(dir.path().join("pool.json")),
            None,
        );
        state.set_local_token("person".into());
        let mut t = task("a");
        let first = login("claude:one", ProviderKind::Claude);
        t.account_id = Some(first.id.clone());
        state.ledger().write().await.upsert_account(first);
        t.cwd = one.display().to_string();
        t.session_id = Some(SessionId("a".into()));
        t.host_id = Some(state.host_id().clone());
        state.hold_tasks().upsert(t.clone());
        let (wrapper, session) = state.tokens().issue("a", "report").unwrap().unwrap();
        let set = |global: bool, client: &str, text: &str| {
            json!({
                "folder":one,
                "edit":{"global":global,"topic":"tests","revision":0,
                    "instruction":{"share":{"clients":[client],"text":text}}}
            })
        };
        let scoped = set(false, "claude", "Project instruction");
        let global = set(true, "codex", "Global instruction");
        let read = json!({"folder":two});
        let ok = StatusCode::OK;
        let no = StatusCode::FORBIDDEN;
        let conflict = StatusCode::CONFLICT;
        send(&state, &session, scoped.clone(), no).await;
        send(&state, &wrapper, read.clone(), no).await;
        send(
            &state,
            "person",
            set(false, "claude", "line\nline"),
            conflict,
        )
        .await;
        send(&state, "person", scoped, ok).await;
        send(&state, "person", global, ok).await;
        let mut other = set(false, "claude", "Other project");
        other["folder"] = json!(two);
        send(&state, "person", other, ok).await;
        let first = send(&state, &session, read.clone(), ok).await;
        assert_eq!(first.as_array().unwrap().len(), 1);
        assert_eq!(
            first[0]["instruction"]["share"]["text"],
            "Project instruction"
        );
        let remove = json!({"folder":one,"edit":{"global":false,"topic":"tests","revision":1,"instruction":"revoke"}});
        send(&state, &session, remove.clone(), no).await;
        send(&state, "person", remove, ok).await;
        assert_eq!(send(&state, &session, read.clone(), ok).await, json!([]));
        t.provider = ProviderKind::Codex;
        let next = login("codex:two", ProviderKind::Codex);
        t.account_id = Some(next.id.clone());
        state.ledger().write().await.upsert_account(next);
        state.hold_tasks().upsert(t);
        let switched = send(&state, &session, read.clone(), ok).await;
        assert_eq!(switched.as_array().unwrap().len(), 1);
        assert_eq!(
            switched[0]["instruction"]["share"]["text"],
            "Global instruction"
        );
        let outside = send(&state, "person", read, ok).await;
        assert_eq!(outside.as_array().unwrap().len(), 2);
    }

    // [field.project] [usage.same-files]
    #[tokio::test]
    async fn kept_and_separate_logins_only_see_their_own_audience() {
        use vapor_proto::Sharing;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let state = DaemonState::new(
            RoutingPolicy::default(),
            Some(folder.join("pool.json")),
            None,
        );
        state.set_local_token("person".into());
        let mut t = task("a");
        t.cwd = folder.display().to_string();
        t.session_id = Some(SessionId("a".into()));
        t.host_id = Some(state.host_id().clone());
        let mut work = login("claude:work", ProviderKind::Claude);
        work.set_sharing(Sharing::Separate);
        state.ledger().write().await.upsert_account(work.clone());
        let mut personal = login("claude:home", ProviderKind::Claude);
        personal.set_sharing(Sharing::Kept);
        state
            .ledger()
            .write()
            .await
            .upsert_account(personal.clone());
        let (_, session) = state.tokens().issue("a", "report").unwrap().unwrap();
        let ok = StatusCode::OK;
        let no = StatusCode::FORBIDDEN;
        let read = json!({"folder": folder});
        let edit = json!({"folder":folder, "edit":{"topic":"tests","global":true,"revision":0,
            "instruction":{"share":{"clients":["claude"],"text":"List the checks."}}}});
        let saved = send(&state, "person", edit.clone(), ok).await;
        t.account_id = Some(work.id.clone());
        state.hold_tasks().upsert(t.clone());
        assert_eq!(send(&state, &session, read.clone(), ok).await, json!([]));
        let preview = |id: &str| json!({"folder":folder, "preview":id});
        send(
            &state,
            "person",
            preview(&work.id.0),
            StatusCode::NO_CONTENT,
        )
        .await;
        assert_eq!(
            send(&state, "person", preview(&personal.id.0), ok).await,
            saved
        );
        send(&state, &session, preview(&personal.id.0), no).await;
        let mut mixed = edit;
        mixed["preview"] = json!(personal.id);
        send(&state, "person", mixed, StatusCode::BAD_REQUEST).await;
        send(
            &state,
            "person",
            preview("missing"),
            StatusCode::BAD_REQUEST,
        )
        .await;
        let mut remote = login("claude:remote", ProviderKind::Claude);
        remote.pinned_host = Some(vapor_proto::HostId("another-host".into()));
        state.ledger().write().await.upsert_account(remote.clone());
        send(
            &state,
            "person",
            preview(&remote.id.0),
            StatusCode::BAD_REQUEST,
        )
        .await;
        t.account_id = Some(remote.id);
        state.hold_tasks().upsert(t.clone());
        send(&state, &session, read.clone(), no).await;
        t.account_id = Some(personal.id.clone());
        state.hold_tasks().upsert(t.clone());
        assert_eq!(send(&state, &session, read.clone(), ok).await, saved);
        // A replacement can see its prompt before the wrapper commits the switch.
        // The session ID stays the same even when the next login is separate.
        use vapor_proto::{Lease, LeaseToken, ModelTier};
        let now = DaemonState::now_secs();
        let lease = |token, account_id| Lease {
            token: LeaseToken(token),
            session_id: SessionId("a".into()),
            host_id: state.host_id().clone(),
            account_id,
            provider: ProviderKind::Claude,
            tier: ModelTier::Standard,
            acquired_at_secs: now,
            expires_at_secs: now + 120,
        };
        state.ledger().write().await.restore_leases(
            vec![lease(1, personal.id.clone()), lease(2, work.id.clone())],
            now,
        );
        send(&state, &session, read.clone(), StatusCode::TOO_EARLY).await;
        assert_eq!(
            send(&state, "person", preview(&personal.id.0), ok).await,
            saved
        );
        state.ledger().write().await.release(LeaseToken(2));
        assert_eq!(send(&state, &session, read.clone(), ok).await, saved);
        state.ledger().write().await.release(LeaseToken(1));
        personal.set_sharing(Sharing::Separate);
        state.ledger().write().await.upsert_account(personal);
        assert_eq!(send(&state, &session, read.clone(), ok).await, json!([]));
        t.provider = ProviderKind::Codex;
        state.hold_tasks().upsert(t.clone());
        send(&state, &session, read.clone(), no).await;
        for unknown in [Some(AccountId("missing".into())), None] {
            t.account_id = unknown;
            state.hold_tasks().upsert(t.clone());
            send(&state, &session, read.clone(), no).await;
        }
        assert_eq!(send(&state, "person", read, ok).await, saved);
    }
}
