// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::{DaemonState, http::PrivateJson, prompt_history::Origin, tokens::Writer};
use axum::{
    Extension, Json,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use vapor_proto::guidance::{Instruction, Request};

pub(crate) async fn handle(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    peer: Origin,
    PrivateJson(request): PrivateJson<Request>,
) -> Response {
    let peer = peer.map(|p| p.0.0);
    let result = crate::blocking::run(move || {
        let denied = || {
            (
                StatusCode::FORBIDDEN,
                "Read guidance from a local terminal or active Vapor session. \
                 Edit it only from your own terminal."
                    .to_owned(),
            )
        };
        let (folder, id) =
            crate::field::caller(&state, &writer, peer, request.folder).ok_or_else(denied)?;
        if id.is_some() && request.edit.is_some() {
            return Err(denied());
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
                .map(|entry| vec![entry])
                .map_err(conflict);
        }
        let provider = match (id, writer) {
            (None, Writer::Person) => None,
            (Some(id), Writer::Session { session }) => {
                let task = state.get_task(&id).ok_or_else(denied)?;
                if task.cwd != folder || task.session_id.as_ref().is_none_or(|s| s.0 != session) {
                    return Err(denied());
                }
                Some(task.provider)
            }
            _ => return Err(denied()),
        };
        db.guidance(&project, provider).map_err(conflict)
    })
    .await;
    match result {
        Ok(Ok(reply)) => ([(header::CACHE_CONTROL, "no-store")], Json(reply)).into_response(),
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
    use vapor_proto::{ProviderKind, SessionId, guidance::ROUTE};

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
}
