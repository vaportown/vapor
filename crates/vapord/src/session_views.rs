// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::{
    events_v2::{Guard, HostRule},
    http::Peer,
    state::DaemonState,
};
use axum::{
    Extension, Json, Router,
    extract::{
        ConnectInfo, DefaultBodyLimit, Request, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::value::RawValue;
use std::{sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use vapor_proto::session_views::*;
use vapor_store::{VaporStore, session_views::paired::PairedViewLifetime};

pub(crate) const WHILE_SHARED_FEATURE: &str = "sessions-paired-while-shared-v1";

/// This opt-in belongs only to the local person route. The public locator,
/// paired device requests and ordinary reusable creation keep their old schema.
fn paired_creation(
    body: &RawValue,
) -> Result<(paired::CreatePairedSessionView, PairedViewLifetime), Error> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct WhileShared {
        while_shared: Box<RawValue>,
    }
    if let Ok(request) = decode(body) {
        return Ok((request, PairedViewLifetime::Reusable));
    }
    // Struct deserialization also accepts positional arrays. Both levels must
    // be objects so the person has to name the lifetime and all coordinates.
    if !cfg!(feature = "paired-session-input") || !body.get().trim_start().starts_with('{') {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let request: WhileShared = decode(body)?;
    if !request.while_shared.get().trim_start().starts_with('{') {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    Ok((
        decode(&request.while_shared)?,
        PairedViewLifetime::WhileShared,
    ))
}

pub(crate) mod fuel;
mod fuel_field;
type Error = StatusCode;
const READ_INTERVAL: Duration = Duration::from_secs(1);
const MAX_SUBSCRIPTIONS: usize = 8;
static CONNECTIONS: Semaphore = Semaphore::const_new(64);
static READS: Semaphore = Semaphore::const_new(32);

pub(crate) fn management(state: DaemonState) -> Router<DaemonState> {
    Router::new()
        .route("/paired-notifications/prepare", post(manage))
        .route("/paired-notifications/approve", post(manage))
        .route("/paired-notifications/grants", post(manage))
        .route("/paired-notifications/revoke", post(manage))
        .route("/session-views/create", post(manage))
        .route("/session-views/create-paired", post(manage))
        .route("/session-views/prepare", post(manage))
        .route("/session-views/admit", post(manage))
        .route("/session-views/forget", post(manage))
        .route("/session-views/revoke", post(manage))
        .layer(DefaultBodyLimit::max(8192))
        .merge(fuel::management())
        // spec[impl grant.acting-session]
        .merge(fuel_field::routes())
        .route_layer(middleware::from_fn_with_state(state, person))
}

async fn person(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    req: Request,
    next: Next,
) -> Response {
    let mut r = if let Some(refusal) =
        crate::http::local_person_refusal(&state, &guard, req.headers(), peer.map(|p| p.0.0))
    {
        refusal
    } else {
        next.run(req).await
    };
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    r
}
async fn store<T: Send + 'static>(
    state: DaemonState,
    work: impl FnOnce(&DaemonState, &VaporStore) -> Result<T, String> + Send + 'static,
) -> Result<T, Error> {
    crate::blocking::run(move || {
        let db = state
            .vapor_store()
            .map_err(|_| "session store unavailable".to_string())?;
        work(&state, &db)
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}
// Person operations share the bounded JSON extractor, blocking job and HTTP
// handler. Keep the original JSON bytes so typed decoding still rejects duplicate fields.
async fn manage(
    State(state): State<DaemonState>,
    uri: Uri,
    Json(body): Json<Box<RawValue>>,
) -> Result<Response, Error> {
    if let Some((_, verb)) = uri.path().rsplit_once("/paired-notifications/") {
        use crate::relay::paired::notifications;
        return match verb {
            "prepare" => notifications::prepare(state, decode(&body)?).await,
            "approve" => notifications::approve(state, decode(&body)?).await,
            "grants" => notifications::grants(state, decode(&body)?).await,
            "revoke" => notifications::revoke(state, decode(&body)?).await,
            _ => Err(StatusCode::NOT_FOUND),
        };
    }
    if uri.path().ends_with("/create-paired") {
        let (request, lifetime) = paired_creation(&body)?;
        return crate::relay::paired::create(state, request, lifetime)
            .await
            .map(|locator| Json(locator).into_response());
    }
    crate::blocking::run(move || {
        let database = |host: &str| {
            if host != state.host_id().0 {
                return Err(StatusCode::NOT_FOUND);
            }
            state
                .vapor_store()
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
        };
        match uri.path().rsplit('/').next() {
            Some("create") => {
                let d: CreateSessionView = decode(&body)?;
                let value = database(&d.host_id)?.create_session_view(&d);
                reply(value, StatusCode::BAD_REQUEST)
            }
            Some("prepare") => {
                let d: PrepareSessionView = decode(&body)?;
                let db = database(&d.host_id)?;
                let value =
                    state.with_forum_quote_check(|check| db.prepare_session_view(&d, check));
                reply(value, StatusCode::NOT_FOUND)
            }
            Some("admit") => {
                let d: AdmitSessionView = decode(&body)?;
                let db = database(&d.host_id)?;
                let applied = state
                    .with_forum_quote_check(|check| db.admit_session_view(&d, check))
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                if !applied {
                    return Err(StatusCode::CONFLICT);
                }
                Ok(Json(SessionViewApplied { applied }).into_response())
            }
            Some("forget") => {
                let d: ForgetSessionViewRow = decode(&body)?;
                let applied = database(&d.host_id)?
                    .forget_session_view_row(&d)
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                Ok(Json(SessionViewApplied { applied }).into_response())
            }
            Some("revoke") => {
                let d: RevokeSessionView = decode(&body)?;
                let applied = database(&d.host_id)?
                    .revoke_session_view(&d)
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                Ok(Json(SessionViewApplied { applied }).into_response())
            }
            _ => Err(StatusCode::NOT_FOUND),
        }
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
}

fn decode<T: DeserializeOwned>(body: &RawValue) -> Result<T, Error> {
    // Share the CLI's typed slice decoder in the combined runtime. Keep
    // the original bytes so duplicate fields reach the requested type.
    serde_json::from_slice(body.get().as_bytes()).map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)
}

fn reply<T: Serialize>(
    value: Result<Option<T>, String>,
    missing: Error,
) -> Result<Response, Error> {
    let value = value
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(missing)?;
    Ok(Json(value).into_response())
}

pub(crate) fn readers(rule: HostRule) -> Router<DaemonState> {
    Router::new()
        .route("/v2/queries/read", post(read))
        .route("/v2/subscriptions", get(upgrade))
        .layer(DefaultBodyLimit::max(4096))
        .route_layer(middleware::from_fn_with_state(rule, reader_transport))
}
// spec[impl ui.local.origin-check+2]
async fn reader_transport(State(rule): State<HostRule>, req: Request, next: Next) -> Response {
    let mut result = if let Err((status, _)) =
        crate::events_v2::check_page_headers(rule, req.method(), req.headers())
    {
        status.into_response()
    } else if req.uri().query().is_some() {
        StatusCode::BAD_REQUEST.into_response()
    } else if credential(req.headers()).is_none() {
        StatusCode::UNAUTHORIZED.into_response()
    } else {
        next.run(req).await
    };
    result.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    result
}
fn credential(headers: &HeaderMap) -> Option<&str> {
    let mut auth = headers.get_all(header::AUTHORIZATION).iter();
    let value = auth.next()?.to_str().ok()?.strip_prefix("Bearer ")?;
    (auth.next().is_none()
        && (reader_credential(value) || vapor_proto::fuel_views::fuel_credential(value)))
    .then_some(value)
}
async fn current(
    state: &DaemonState,
    token: &Arc<str>,
    request: SessionViewRequest,
    confirm_cursor: bool,
) -> Result<SessionViewResult, Error> {
    if request.host_id != state.host_id().0 {
        return Ok(SessionViewResult::Unavailable);
    }
    let token = token.clone();
    store(state.clone(), move |state, db| {
        state.with_forum_quote_check(|check| {
            let page = db.read_session_view(&request, &token, check)?;
            if confirm_cursor
                && let SessionViewResult::Snapshot { cursor, .. } = &page
                && !db.session_view_cursor_current(&request, &token, cursor)?
            {
                return Err("view changed before delivery".into());
            }
            Ok(page)
        })
    })
    .await
}
/// A completed store read may have been delayed on the blocking executor. Re-read the
/// whole bounded set under current label policy before the final cursor/authority check.
async fn confirm(
    state: &DaemonState,
    token: &Arc<str>,
    request: &SessionViewRequest,
    candidate: SessionViewResult,
) -> Result<SessionViewResult, Error> {
    if candidate == SessionViewResult::Unavailable {
        return Ok(candidate);
    }
    current(state, token, request.clone(), true).await
}
async fn read(
    State(state): State<DaemonState>,
    headers: HeaderMap,
    Json(body): Json<Box<RawValue>>,
) -> Result<Response, Error> {
    let token = credential(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    if vapor_proto::fuel_views::fuel_credential(token) {
        return fuel::read(state, token.to_owned(), decode(&body)?).await;
    }
    let request: SessionViewRequest = decode(&body)?;
    if !request.valid() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let _slot = READS
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let token = Arc::from(token);
    let result = current(&state, &token, request.clone(), false).await?;
    Ok(Json(confirm(&state, &token, &request, result).await?).into_response())
}
async fn upgrade(
    ws: WebSocketUpgrade,
    State(state): State<DaemonState>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    let token: Arc<str> = Arc::from(credential(&headers).ok_or(StatusCode::UNAUTHORIZED)?);
    let auth = token.clone();
    if !store(state.clone(), move |s, db| {
        db.session_view_reader(&s.host_id().0, &auth)
    })
    .await?
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let slot = CONNECTIONS
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    Ok(ws
        .max_frame_size(4096)
        .max_message_size(4096)
        .on_upgrade(move |socket| async move {
            let _slot = slot;
            stream(socket, state, token).await;
        }))
}
struct Subscription {
    id: String,
    request: SessionViewRequest,
    delivered: Option<String>,
}
async fn deliver(
    socket: &mut WebSocket,
    state: &DaemonState,
    token: &Arc<str>,
    sub: &mut Subscription,
) -> Result<bool, ()> {
    // Flush the previous frame before capturing the next authorized page. There is no
    // queue of computed snapshots waiting for a slow peer or a retired subscription.
    tokio::time::timeout(Duration::from_secs(2), socket.flush())
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
    let candidate = current(state, token, sub.request.clone(), false)
        .await
        .map_err(|_| ())?;
    if matches!(&candidate,SessionViewResult::Snapshot{cursor,..} if sub.delivered.as_ref()==Some(cursor))
    {
        return Ok(true);
    }
    let mut result = confirm(state, token, &sub.request, candidate)
        .await
        .map_err(|_| ())?;
    let alive = if let SessionViewResult::Snapshot {
        cursor,
        previous,
        offset,
        ..
    } = &mut result
    {
        if sub.delivered.as_ref() == Some(cursor) {
            return Ok(true);
        }
        *previous = sub.delivered.replace(cursor.clone());
        if sub.request.locate.is_none() {
            sub.request.cursor = Some(cursor.clone());
            sub.request.offset = *offset;
        }
        true
    } else {
        false
    };
    let json = serde_json::to_string(&SessionViewFrame {
        subscription: sub.id.clone(),
        result,
    })
    .map_err(|_| ())?;
    tokio::time::timeout(
        Duration::from_secs(2),
        socket.send(Message::Text(json.into())),
    )
    .await
    .map_err(|_| ())?
    .map_err(|_| ())?;
    Ok(alive)
}
async fn stream(mut ws: WebSocket, state: DaemonState, token: Arc<str>) {
    let mut subscribed = Vec::<Subscription>::new();
    let mut tick = tokio::time::interval(READ_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_interest = tokio::time::Instant::now();
    let mut commands = 0;
    let mut window = tokio::time::Instant::now();
    loop {
        tokio::select! {
            message = ws.next() => {
                let Some(Ok(message)) = message else { break };
                if window.elapsed() >= READ_INTERVAL {
                    window = tokio::time::Instant::now();
                    commands = 0;
                }
                commands += 1;
                if commands > 16 { break; }
                let text = match message {
                    Message::Text(text) => text,
                    Message::Ping(_) | Message::Pong(_) => continue,
                    _ => break,
                };
                match serde_json::from_str::<SessionViewCommand>(&text) {
                    Ok(SessionViewCommand::Subscribe { subscription, request })
                        if identifier(&subscription) && request.valid()
                            && subscribed.len() < MAX_SUBSCRIPTIONS
                            && !subscribed.iter().any(|s| s.id == subscription) => {
                        let mut item = Subscription { id: subscription, request, delivered: None };
                        match deliver(&mut ws, &state, &token, &mut item).await {
                            Ok(true) => { subscribed.push(item); }
                            Ok(false) => {}
                            Err(()) => break,
                        }
                    }
                    Ok(SessionViewCommand::Unsubscribe { subscription }) if identifier(&subscription) => {
                        subscribed.retain(|s| s.id != subscription);
                    }
                    _ => break,
                }
            }
            _ = tick.tick() => {
                if subscribed.is_empty() && last_interest.elapsed() >= Duration::from_secs(10) { break; }
                if !subscribed.is_empty() { last_interest = tokio::time::Instant::now(); }
                let mut index = 0;
                while let Some(sub) = subscribed.get_mut(index) {
                    match deliver(&mut ws, &state, &token, sub).await {
                        Ok(true) => index += 1,
                        Ok(false) => { subscribed.remove(index); }
                        Err(()) => return,
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request as HttpRequest,
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use vapor_proto::{HostId, TaskRecord};

    async fn call(
        app: Router,
        path: &str,
        token: &str,
        payload: Value,
        page: bool,
    ) -> (StatusCode, Value) {
        let mut request = HttpRequest::post(path)
            .header("host", "localhost")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json");
        if page {
            request = request.header("origin", "http://localhost")
        }
        let response = app
            .oneshot(request.body(Body::from(payload.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 16384).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    #[tokio::test]
    async fn fuel_display_credentials_are_confined_to_the_fixed_named_read() {
        let person = "fixture-person";
        let token = format!("vapor-fuel-{}", "a".repeat(64));
        let sessions = format!("vapor-view-{}", "b".repeat(64));
        let state =
            DaemonState::new(Default::default(), None, None).with_host_id(HostId("host".into()));
        let app = crate::http::router_with_auth(state, Some(person.into()));
        let fuel =
            json!({"query":"fuel.window","host_id":"host","grant_id":format!("f-{:032x}",1)});
        for (path, credential, request, status) in [
            (
                "/v2/queries/read",
                person,
                fuel.clone(),
                StatusCode::UNAUTHORIZED,
            ),
            (
                "/v2/queries/read",
                &sessions,
                fuel.clone(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "/v2/queries/read",
                &token,
                fuel.clone(),
                StatusCode::NOT_FOUND,
            ),
            (
                "/v2/queries/read",
                &token,
                json!({"query":"sessions.list","host_id":"host","grant_id":format!("g-{:032x}",1)}),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "/v2/queries/read",
                &token,
                json!({"query":"fuel.window","host_id":"host","grant_id":fuel["grant_id"],"window":{"start_secs":9}}),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "/v2/fuel-views/revoke",
                &token,
                json!({"host_id":"host","grant_id":fuel["grant_id"]}),
                StatusCode::UNAUTHORIZED,
            ),
        ] {
            assert_eq!(
                call(app.clone(), path, credential, request, false).await.0,
                status,
                "{path}"
            );
        }
    }

    // spec[verify grant.acting-session]
    #[tokio::test]
    async fn field_fuel_receipts_require_an_independent_local_person_operation() {
        let person = "fixture-person";
        let state =
            DaemonState::new(Default::default(), None, None).with_host_id(HostId("host".into()));
        let (wrapper, session) = state.tokens().issue("reader", "fixture").unwrap().unwrap();
        // Use ordinary session authentication as well as a host-wide bearer. The
        // latter refuses the request before it reaches the person-only route.
        state.set_local_token(person.into());
        let local = crate::http::router(state.clone());
        let app = crate::http::router_with_auth(state, Some(person.into()));
        let key = json!({"host_id":"host","request_id":format!("{:032x}",1)});
        let token = format!("vapor-fuel-{}", "a".repeat(64));
        for op in ["prepare", "save", "status", "search", "forget"] {
            let path = format!("/v2/field/fuel-marks/{op}");
            for actor in [&wrapper, &session] {
                assert_eq!(
                    call(app.clone(), &path, actor, key.clone(), false).await.0,
                    StatusCode::UNAUTHORIZED
                );
                assert_eq!(
                    call(local.clone(), &path, actor, key.clone(), false)
                        .await
                        .0,
                    StatusCode::FORBIDDEN
                );
            }
            assert_eq!(
                call(app.clone(), &path, &token, key.clone(), false).await.0,
                StatusCode::UNAUTHORIZED
            );
            assert_eq!(
                call(app.clone(), &path, person, key.clone(), true).await.0,
                StatusCode::FORBIDDEN
            );
        }
        let (status, reply) = call(
            app.clone(),
            "/v2/field/fuel-marks/status",
            person,
            key.clone(),
            false,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(reply, json!({"state":"unavailable"}));
        let mut wrong = key;
        wrong["host_id"] = json!("elsewhere");
        assert_eq!(
            call(app, "/v2/field/fuel-marks/status", person, wrong, false)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn while_shared_requires_an_explicit_creation_envelope() {
        let ordinary = r#"{"host_id":"isolated-host","project":"p","instance_id":"sessions","device_id":"phone"}"#;
        let request = |body: &str| paired_creation(serde_json::from_str(body).unwrap());
        assert!(matches!(
            request(ordinary),
            Ok((_, PairedViewLifetime::Reusable))
        ));
        let dedicated = format!(r#"{{"while_shared":{ordinary}}}"#);
        // This is the old host's decoder. It must refuse the opt-in rather than
        // silently issue a reusable grant to a newer application.
        assert!(serde_json::from_str::<paired::CreatePairedSessionView>(&dedicated).is_err());
        assert_eq!(
            matches!(
                request(&dedicated),
                Ok((_, PairedViewLifetime::WhileShared))
            ),
            cfg!(feature = "paired-session-input")
        );
        let positionals = r#"["isolated-host","p","sessions","phone"]"#;
        for invalid in [
            format!("[{ordinary}]"),
            format!("[{positionals}]"),
            format!(r#"{{"while_shared":{positionals}}}"#),
            format!(r#"{{"while_shared":{ordinary},"while_shared":{ordinary}}}"#),
            format!(r#"{{"while_shared":{ordinary},"grant_id":"other"}}"#),
            dedicated.replace(
                r#""device_id":"phone""#,
                r#""device_id":"phone","device_id":"other""#,
            ),
            ordinary.replace(r#""device_id""#, r#""while_shared":true,"device_id""#),
            r#"{"while_shared":null}"#.into(),
        ] {
            assert!(matches!(
                request(&invalid),
                Err(StatusCode::UNPROCESSABLE_ENTITY)
            ));
        }
    }

    #[tokio::test]
    async fn management_preserves_the_typed_json_envelope_before_applying_an_operation() {
        let person = "fixture-person";
        let home = tempfile::tempdir().unwrap();
        let state = DaemonState::new(Default::default(), None, None)
            .with_home_dir(home.path().to_path_buf())
            .with_host_id(HostId("isolated-host".into()));
        let app = crate::http::router_with_auth(state, Some(person.into()));
        let create = r#"{"host_id":"isolated-host","project":"p","instance_id":"panel"}"#;
        let oversized = format!(r#"{{"host_id":"{}"}}"#, "a".repeat(8192));
        for (path, content_type, body, expected) in [
            (
                "create-paired",
                "application/json",
                create,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "create-paired",
                "application/json",
                r#"{"host_id":"isolated-host","project":"p","instance_id":"panel","device_id":"phone","device_id":"peer"}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "create-paired",
                "application/json",
                r#"{"host_id":"isolated-host","project":"p","instance_id":"panel","device_id":"phone"}"#,
                StatusCode::FORBIDDEN,
            ),
            (
                "create-paired",
                "application/json",
                r#"{"while_shared":{"host_id":"isolated-host","project":"p","instance_id":"sessions","device_id":"phone"}}"#,
                if cfg!(feature = "paired-session-input") {
                    StatusCode::FORBIDDEN
                } else {
                    StatusCode::UNPROCESSABLE_ENTITY
                },
            ),
            (
                "create",
                "application/json; charset=utf-8",
                create,
                StatusCode::OK,
            ),
            ("create", "text/plain", create, StatusCode::FORBIDDEN),
            ("create", "application/json", "{", StatusCode::BAD_REQUEST),
            (
                "create",
                "application/json",
                oversized.as_str(),
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
            (
                "create",
                "application/json",
                r#"{"host_id":"x","host_id":"isolated-host","project":"p","instance_id":"panel"}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "create",
                "application/json",
                r#"{"host_id":"isolated-host","project":"p","pr\u006fject":"q","instance_id":"panel"}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "create",
                "application/json",
                r#"{"host_id":"isolated-host","project":"\ud800","instance_id":"panel"}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "create",
                "application/json",
                r#"{"host_id":"foreign","project":"p","instance_id":"panel"}"#,
                StatusCode::NOT_FOUND,
            ),
            (
                "prepare",
                "application/json",
                create,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "admit",
                "application/json",
                create,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "forget",
                "application/json",
                create,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "revoke",
                "application/json",
                create,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
        ] {
            let request = HttpRequest::post(format!("/v2/session-views/{path}"))
                .header("host", "localhost")
                .header("authorization", format!("Bearer {person}"))
                .header("content-type", content_type)
                .body(Body::from(body.to_owned()))
                .unwrap();
            assert_eq!(
                app.clone().oneshot(request).await.unwrap().status(),
                expected,
                "{path}"
            );
        }
    }

    // spec[verify ui.local.origin-check+2]
    #[tokio::test]
    async fn paired_grant_ids_are_recoverable_only_by_the_local_person() {
        let state = DaemonState::new(Default::default(), None, None)
            .with_host_id(HostId("test-host".into()));
        let person = "fixture-person";
        let app = crate::http::router_with_auth(state.clone(), Some(person.into()));
        let path = "/v2/paired-notifications/grants";
        let body = json!({"host_id":"test-host"});
        let (code, page) = call(app.clone(), path, person, body.clone(), false).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(page, json!({"host_id":"test-host","grants":[]}));
        for invalid in [
            json!({"host_id":"elsewhere"}),
            json!({"host_id":"test-host","after":"bad"}),
        ] {
            assert_eq!(
                call(app.clone(), path, person, invalid, false).await.0,
                StatusCode::BAD_REQUEST
            );
        }
        assert_eq!(
            call(
                app.clone(),
                path,
                person,
                json!({"host_id":"test-host","answer":"extra"}),
                false
            )
            .await
            .0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            call(app.clone(), path, "invalid", body.clone(), false)
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            call(app, path, person, body.clone(), true).await.0,
            StatusCode::FORBIDDEN
        );
        assert_ne!(
            call(crate::http::relay_router(state), path, person, body, false)
                .await
                .0,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn configured_host_accepts_only_scoped_credentials_on_restricted_reader() {
        let state = DaemonState::new(Default::default(), None, None)
            .with_host_id(HostId("test-host".into()));
        state.set_local_token("local-person-fixture".into());
        let db = state.vapor_store().unwrap();
        let t:TaskRecord=serde_json::from_value(json!({"id":"test-task","title":"private title","prompt":"private prompt","cwd":"/tmp/synthetic",
            "project":"p","rex_session":"label","state":"launching","headline":"private headline","provider":"codex","created_at_secs":1,
            "updated_at_secs":1,"host_id":"test-host"})).unwrap();
        db.create_local_session_task("test-host", &t).unwrap();
        let person = "configured-host-fixture";
        let app = crate::http::router_with_auth(state.clone(), Some(person.into()));
        let (code, g) = call(
            app.clone(),
            "/v2/session-views/create",
            person,
            json!({"host_id":"test-host","project":"p","instance_id":"panel"}),
            false,
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        let token = g["credential"].as_str().unwrap();
        let prepare = json!({"host_id":"test-host","grant_id":g["grant_id"],"task_id":"test-task","mode":"live","name":"My session"});
        let (_, p) = call(
            app.clone(),
            "/v2/session-views/prepare",
            person,
            prepare.clone(),
            false,
        )
        .await;
        assert_eq!(p["row"]["name"], "My session");
        let admit = json!({"host_id":"test-host","grant_id":g["grant_id"],"receipt":p["receipt"]});
        assert_eq!(
            call(app.clone(), "/v2/session-views/admit", person, admit, false)
                .await
                .0,
            StatusCode::OK
        );
        let ask = json!({"query":"sessions.list","host_id":"test-host","grant_id":g["grant_id"]});
        let (code, s) = call(app.clone(), "/v2/queries/read", token, ask.clone(), false).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(s["rows"][0], p["row"]);
        assert_eq!(s["total"], 1);
        assert!(!s.to_string().contains("private"));
        assert_eq!(
            call(app.clone(), "/v2/queries/read", person, ask.clone(), false)
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            call(app.clone(), "/v2/queries/read", token, ask.clone(), true)
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call(
                app.clone(),
                "/v2/queries/read?token=anything",
                token,
                ask.clone(),
                false
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call(
                app.clone(),
                "/v2/session-views/prepare",
                token,
                prepare,
                false
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
        assert!(
            call(
                crate::http::relay_router(state),
                "/v2/queries/read",
                token,
                ask.clone(),
                false
            )
            .await
            .0 != StatusCode::OK
        );
        assert_eq!(
            call(
                app.clone(),
                "/v2/session-views/revoke",
                person,
                json!({"host_id":"test-host","grant_id":g["grant_id"]}),
                false
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            call(app, "/v2/queries/read", token, ask, false).await.1,
            json!({"kind":"unavailable"})
        );
    }

    // spec[verify ui.local.origin-check+2]
    #[tokio::test]
    async fn reader_and_subscription_routes_enforce_origin_fetch_site_and_transport_host() {
        let state = DaemonState::new(Default::default(), None, None)
            .with_host_id(HostId("origin-host".into()));
        let token = format!("vapor-view-{}", "c".repeat(64));
        let send = |rule: HostRule, method: &str, path: &str, headers: &[(&str, &str)]| {
            let app = readers(rule).with_state(state.clone());
            let mut builder = HttpRequest::builder()
                .method(method)
                .uri(path)
                .header("authorization", format!("Bearer {token}"));
            if method == "POST" {
                builder = builder.header("content-type", "application/json");
            }
            for (k, v) in headers {
                builder = builder.header(*k, *v);
            }
            let body = if method == "POST" {
                Body::from(
                    json!({"query":"sessions.list","host_id":"origin-host","grant_id":format!("g-{:032x}",1)})
                        .to_string(),
                )
            } else {
                Body::empty()
            };
            async move {
                app.oneshot(builder.body(body).unwrap())
                    .await
                    .unwrap()
                    .status()
            }
        };

        // Any Origin header or Sec-Fetch-Site other than "none" is rejected across transports.
        for (rule, valid_host) in [
            (HostRule::Loopback(7845), Some(("host", "127.0.0.1:7845"))),
            (HostRule::Socket, None),
            (HostRule::Relay, None),
        ] {
            let base: Vec<(&str, &str)> = valid_host.into_iter().collect();
            for (method, path) in [("POST", "/v2/queries/read"), ("GET", "/v2/subscriptions")] {
                let mut with_origin = base.clone();
                with_origin.push(("origin", "http://127.0.0.1:7845"));
                assert_eq!(
                    send(rule, method, path, &with_origin).await,
                    StatusCode::FORBIDDEN
                );
                for bad_site in ["cross-site", "same-origin", "same-site"] {
                    let mut with_site = base.clone();
                    with_site.push(("sec-fetch-site", bad_site));
                    assert_eq!(
                        send(rule, method, path, &with_site).await,
                        StatusCode::FORBIDDEN
                    );
                }
                let mut none_site = base.clone();
                none_site.push(("sec-fetch-site", "none"));
                assert_ne!(
                    send(rule, method, path, &none_site).await,
                    StatusCode::FORBIDDEN
                );
            }
        }

        // Loopback TCP requires the bound loopback host and port; Socket allows absent or
        // loopback Host; Relay forbids unauthenticated/raw Host headers.
        assert_eq!(
            send(HostRule::Loopback(7845), "GET", "/v2/subscriptions", &[]).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            send(
                HostRule::Loopback(7845),
                "GET",
                "/v2/subscriptions",
                &[("host", "127.0.0.1:9999")]
            )
            .await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            send(
                HostRule::Loopback(7845),
                "GET",
                "/v2/subscriptions",
                &[("host", "evil.example:7845")]
            )
            .await,
            StatusCode::FORBIDDEN
        );
        assert_ne!(
            send(
                HostRule::Socket,
                "GET",
                "/v2/subscriptions",
                &[("host", "localhost")]
            )
            .await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            send(
                HostRule::Socket,
                "GET",
                "/v2/subscriptions",
                &[("host", "evil.example")]
            )
            .await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            send(
                HostRule::Relay,
                "GET",
                "/v2/subscriptions",
                &[("host", "127.0.0.1:7845")]
            )
            .await,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn socket_replaces_the_exact_previous_window_and_withdraws_it() {
        use tokio_tungstenite::tungstenite::{Message as ClientMessage, client::IntoClientRequest};
        let state = DaemonState::new(Default::default(), None, None)
            .with_host_id(HostId("socket-host".into()));
        let db = state.vapor_store().unwrap();
        let g = db
            .create_session_view(&CreateSessionView {
                host_id: "socket-host".into(),
                project: "p".into(),
                instance_id: "panel".into(),
            })
            .unwrap()
            .unwrap();
        let mut t:TaskRecord=serde_json::from_value(json!({"id":"socket-task","title":"private title","prompt":"private prompt","cwd":"/fixture",
          "project":"p","rex_session":"fixture","state":"launching","headline":"private","provider":"codex","created_at_secs":1,"updated_at_secs":1,"host_id":"socket-host"})).unwrap();
        db.create_local_session_task("socket-host", &t).unwrap();
        let p = db
            .prepare_session_view(
                &PrepareSessionView {
                    host_id: g.host_id.clone(),
                    grant_id: g.grant_id.clone(),
                    task_id: t.id.clone(),
                    mode: SessionViewMode::Live,
                    name: None,
                    project_label: None,
                },
                &|_| Ok(true),
            )
            .unwrap()
            .unwrap();
        assert!(
            db.admit_session_view(
                &AdmitSessionView {
                    host_id: g.host_id.clone(),
                    grant_id: g.grant_id.clone(),
                    receipt: p.receipt
                },
                &|_| Ok(true)
            )
            .unwrap()
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/v2/subscriptions", listener.local_addr().unwrap());
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(crate::http::serve_tcp_with_auth_and_shutdown(
            listener,
            state,
            Some("synthetic-host-auth".into()),
            async {
                let _ = stopped.await;
            },
        ));
        let mut req = url.into_client_request().unwrap();
        req.headers_mut().insert(
            "authorization",
            format!("Bearer {}", g.credential).parse().unwrap(),
        );
        let (mut conn, _) = tokio_tungstenite::connect_async(req).await.unwrap();
        let request = SessionViewRequest {
            locate: None,
            query: SessionViewQuery::SessionsList,
            host_id: g.host_id.clone(),
            grant_id: g.grant_id.clone(),
            offset: 0,
            cursor: None,
        };
        conn.send(ClientMessage::Text(
            serde_json::to_string(&SessionViewCommand::Subscribe {
                subscription: "panel-a".into(),
                request,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
        let start: SessionViewFrame =
            serde_json::from_str(conn.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        let SessionViewResult::Snapshot {
            cursor: old,
            previous: None,
            rows,
            ..
        } = start.result
        else {
            panic!("initial window")
        };
        assert_eq!(rows.as_slice(), std::slice::from_ref(&p.row));
        tokio::time::pause();
        t.state = vapor_proto::TaskState::Working;
        db.upsert_task(&t).unwrap();
        tokio::time::advance(Duration::from_secs(1)).await;
        let updated: SessionViewFrame =
            serde_json::from_str(conn.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        let SessionViewResult::Snapshot {
            cursor,
            previous,
            rows,
            ..
        } = updated.result
        else {
            panic!("replacement")
        };
        assert_eq!(previous, Some(old.clone()));
        assert_ne!(cursor, old);
        assert_eq!(rows[0].id, p.row.id);
        assert_ne!(rows[0].revision, p.row.revision);
        assert!(
            db.revoke_session_view(&RevokeSessionView {
                host_id: g.host_id,
                grant_id: g.grant_id
            })
            .unwrap()
        );
        tokio::time::advance(Duration::from_secs(1)).await;
        let withdrawn: SessionViewFrame =
            serde_json::from_str(conn.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(
            withdrawn,
            SessionViewFrame {
                subscription: "panel-a".into(),
                result: SessionViewResult::Unavailable
            }
        );
        conn.close(None).await.unwrap();
        drop(conn);
        stop.send(()).unwrap();
        server.await.unwrap().unwrap();
    }
}
