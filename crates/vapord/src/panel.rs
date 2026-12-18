// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

mod context;
mod library;
mod semantic;

use crate::{events_v2::Guard, http::Peer, state::DaemonState, tokens::Writer};
use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{ConnectInfo, DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::post,
};
use std::sync::Arc;
use vapor_proto::panel::{Kind, Panel, Subject};
use vapor_store::panel::ResultPanel;

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/v1/panel/read", post(handle))
        .route("/v1/panel/context", post(handle))
        .route("/v1/panel/set", post(handle))
        .layer(DefaultBodyLimit::max(65536))
        .route(
            "/v1/panel/forum",
            post(handle).layer(DefaultBodyLimit::max(
                vapor_proto::panel::Publication::MAX_BYTES,
            )),
        )
        .route(
            "/v1/notes/save",
            post(handle).layer(DefaultBodyLimit::max(vapor_proto::panel::NOTE_SAVE_BYTES)),
        )
        .merge(
            Router::new()
                .route("/v1/notes/{operation}", post(handle))
                .route("/v1/links/{operation}", post(handle))
                .layer(DefaultBodyLimit::max(2 * 1024 * 1024)),
        )
}

async fn publish(
    state: DaemonState,
    guard: Arc<Guard>,
    headers: HeaderMap,
    session: String,
    body: Bytes,
) -> Result<Response, StatusCode> {
    use vapor_proto::panel::{Publication, PublicationReceipt};

    let input: Publication = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    if !input.valid() || input.subject.host_id != state.host_id().0 {
        return Err(StatusCode::BAD_REQUEST);
    }
    if let Some(title) = &input.title
        && state.checked_name_text(title.clone()).await.ok().as_ref() != Some(title)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let receipt = crate::blocking::run(move || {
        let writer = guard
            .authenticated_writer(&headers)
            .map_err(|_| StatusCode::FORBIDDEN)?;
        let Writer::Session { session: current } = writer else {
            return Err(StatusCode::FORBIDDEN);
        };
        let task = state
            .get_task(&input.subject.id)
            .ok_or(StatusCode::FORBIDDEN)?;
        if session != current
            || state.task_id_for_session(&session).as_ref() != Some(&task.id)
            || task.session_id.as_ref().is_none_or(|s| s.0 != session)
            || task.project != input.project
        {
            return Err(StatusCode::FORBIDDEN);
        }
        let db = state
            .vapor_store()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let post = db
            .session_forum_post(&task, &session, &input, DaemonState::now_secs())
            .map_err(|_| StatusCode::CONFLICT)?;
        Ok(PublicationReceipt {
            subject: input.subject,
            request_id: input.request_id,
            provider: task.provider,
            session_created_at_secs: task.created_at_secs,
            post,
        })
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)??;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(receipt)).into_response())
}

async fn handle(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    (headers, uri): (HeaderMap, Uri),
    body: Bytes,
) -> Result<Response, StatusCode> {
    let writer = guard.authenticated_writer(&headers).map_err(|e| e.0)?;
    // spec[impl field.agent.own-session-only]
    let context = uri.path() == "/v1/panel/context";
    let publication = uri.path() == "/v1/panel/forum";
    if context
        && (!matches!(writer, Writer::Session { .. })
            || !headers.contains_key("vapor-acting-session")
            || body.as_ref() != b"{}")
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let session = match &writer {
        Writer::Person => {
            if let Some(r) =
                crate::http::local_person_refusal(&state, &guard, &headers, peer.map(|v| v.0.0))
            {
                return Ok(r);
            }
            None
        }
        Writer::Session { session } => Some(session.clone()),
        Writer::Wrapper { .. } => return Err(StatusCode::FORBIDDEN),
    };
    let mut hints = headers.get_all("vapor-acting-session").iter();
    if let Some(hint) = hints.next()
        && (hints.next().is_some()
            || !session
                .as_deref()
                .is_some_and(|session| hint.as_bytes() == session.as_bytes()))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    if publication {
        if !headers.contains_key("vapor-acting-session") {
            return Err(StatusCode::FORBIDDEN);
        }
        return publish(
            state,
            guard,
            headers,
            session.ok_or(StatusCode::FORBIDDEN)?,
            body,
        )
        .await;
    }
    if !uri.path().starts_with("/v1/panel/") {
        return library::handle(&state, &guard, session, &headers, uri.path(), body).await;
    }
    let host = state.host_id().0.clone();
    let (subject, change) = if uri.path().ends_with("/set") {
        let p: Panel = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
        if !p.valid() {
            return Err(StatusCode::BAD_REQUEST);
        }
        for tab in &p.tabs {
            if state
                .checked_name_text(tab.title.clone())
                .await
                .ok()
                .as_ref()
                != Some(&tab.title)
            {
                return Err(StatusCode::BAD_REQUEST);
            }
        }
        (p.subject.clone(), Some(p))
    } else if session.is_some() && body.as_ref() == b"{}" {
        let id = state
            .task_id_for_session(session.as_deref().unwrap_or_default())
            .ok_or(StatusCode::FORBIDDEN)?;
        (
            Subject {
                host_id: host.clone(),
                kind: Kind::Session,
                id,
            },
            None,
        )
    } else {
        (
            serde_json::from_slice::<Subject>(&body).map_err(|_| StatusCode::BAD_REQUEST)?,
            None,
        )
    };
    if subject.host_id != host || !subject.valid() {
        return Err(StatusCode::BAD_REQUEST);
    }
    if let Some(s) = &session
        && subject.kind == Kind::Session
        && state.task_id_for_session(s).as_ref() != Some(&subject.id)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    if guard.authenticated_writer(&headers).ok().as_ref() != Some(&writer) {
        return Err(StatusCode::FORBIDDEN);
    }
    let result = if let Some(pass) = &session
        && subject.kind == Kind::Mission
    {
        context::pass_panel(&state, pass, Some(&subject), change).await?
    } else {
        let db = state
            .vapor_store()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        crate::blocking::run(move || db.conversation_panel(&subject, session.as_deref(), change))
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?
    };
    match result {
        ResultPanel::Ready(p) if context => {
            let Writer::Session { session } = &writer else {
                return Err(StatusCode::FORBIDDEN);
            };
            let reply = context::read(&state, p, session).await?;
            if guard.authenticated_writer(&headers).ok() != Some(writer) {
                return Err(StatusCode::FORBIDDEN);
            }
            Ok(([(header::CACHE_CONTROL, "no-store")], Json(reply)).into_response())
        }
        ResultPanel::Ready(p) => {
            Ok(([(header::CACHE_CONTROL, "no-store")], Json(p)).into_response())
        }
        ResultPanel::Conflict => Err(StatusCode::CONFLICT),
        ResultPanel::Denied => Err(StatusCode::FORBIDDEN),
    }
}
