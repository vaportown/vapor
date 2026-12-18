// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Whole-file ingress and streamed reads on the two local transports.
use crate::{
    DaemonState,
    events_v2::{Guard, HostRule},
    http::Peer,
    tokens::Writer,
};
use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{ConnectInfo, Path, Query, Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{io, sync::Arc};
use vapor_files::{
    FileId, FileKind, Way,
    library::{Admission, Library},
    manifest,
};
pub(crate) const PREVIEW_FEATURE: &str = "files-preview-person-v1";
pub(crate) mod capture;
mod journal;
mod nearby;
#[cfg(feature = "paired-file-preview")]
pub mod paired_preview;
mod service;
mod size;
mod stream;
use service::Service;
#[cfg(test)]
mod tests;

type HttpError = (StatusCode, Json<Value>);
fn error(code: StatusCode, reason: &str) -> HttpError {
    (code, Json(json!({"error":reason})))
}
fn failure(e: io::Error) -> HttpError {
    use io::ErrorKind::*;
    if let Some(size) = e
        .get_ref()
        .and_then(|source| source.downcast_ref::<size::TooLarge>())
    {
        return size.response();
    }
    if e.get_ref()
        .and_then(|inner| inner.downcast_ref::<manifest::AdmissionLimit>())
        .is_some()
    {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "daily file allowance reached",
        );
    }
    match e.kind() {
        InvalidInput => error(StatusCode::UNPROCESSABLE_ENTITY, "invalid file input"),
        AlreadyExists => error(
            StatusCode::CONFLICT,
            "file conflict or protected by a live reference",
        ),
        NotFound => error(StatusCode::NOT_FOUND, "file not found"),
        PermissionDenied => error(StatusCode::FORBIDDEN, "file action is not permitted"),
        Unsupported => error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "file operation unavailable here",
        ),
        FileTooLarge => error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "file exceeds the import limit",
        ),
        UnexpectedEof => error(
            StatusCode::BAD_REQUEST,
            "file body did not match its declared length",
        ),
        TimedOut => error(StatusCode::REQUEST_TIMEOUT, "file stream timed out"),
        _ => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "local file storage is unavailable",
        ),
    }
}

#[derive(Clone)]
struct Access {
    guard: Arc<Guard>,
    rule: HostRule,
}
#[derive(Clone)]
enum Caller {
    Person,
    Session { record: String, wrapper: String },
}

impl Caller {
    fn live_record(state: &DaemonState, wrapper: &str) -> Option<String> {
        state
            .task_id_for_session(wrapper)
            .and_then(|id| state.get_task(&id))
            .filter(|task| {
                task.host_id.as_ref() == Some(state.host_id())
                    && task.session_id.as_ref().is_some_and(|id| id.0 == wrapper)
                    && !matches!(
                        task.state,
                        vapor_proto::TaskState::Exited | vapor_proto::TaskState::Failed
                    )
            })
            .map(|task| task.id)
    }

    fn actor(&self) -> String {
        match self {
            Self::Person => "person".into(),
            Self::Session { record, .. } => format!("session/{record}"),
        }
    }

    // After streaming, recheck the persisted binding under the admission transaction.
    // This avoids acquiring the task cache lock in reverse order while SQLite is held.
    fn confirm(&self, db: &vapor_os::rusqlite::Connection, host: &str) -> io::Result<()> {
        let Self::Session { record, wrapper } = self else {
            return Ok(());
        };
        let owned: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM core_tasks WHERE id=?1 AND deleted=0
              AND json_extract(record_json,'$.host_id')=?2
              AND json_extract(record_json,'$.session_id')=?3
              AND json_extract(record_json,'$.state') IN ('launching','working','waiting','idle'))",
                vapor_os::rusqlite::params![record, host, wrapper],
                |r| r.get(0),
            )
            .map_err(service::sql)?;
        if !owned {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "session no longer owns this local record",
            ));
        }
        Ok(())
    }
}

pub(crate) fn routes(guard: Arc<Guard>, rule: HostRule) -> Router<DaemonState> {
    let access = Access { guard, rule };
    Router::new()
        .route("/files", get(list).post(upload))
        .route("/files/status", get(status))
        .route("/files/preview/visit", get(visit))
        .route(
            "/files/preview",
            post(nearby::read).layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route("/files/purge/confirm", post(confirm))
        .route("/files/{id}", get(read).delete(trash))
        .route("/files/{id}/meta", get(meta))
        .route("/files/{id}/pin", post(pin))
        .route("/files/{id}/unpin", post(unpin))
        .route("/files/{id}/restore", post(restore))
        .layer(middleware::from_fn_with_state(access, authorize))
}

/// Confirm the current caller for a short-lived folder reader. The invoking
/// client owns the chooser and all descriptors. No path or grant reaches us.
// spec[impl files.preview.directory]
async fn visit(
    State(state): State<DaemonState>,
    Extension(caller): Extension<Caller>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    request: Request,
) -> Result<Response, HttpError> {
    if !vapor_os::import_file::directory::SUPPORTED
        || !matches!(caller, Caller::Person)
        || request.uri().query().is_some()
        || !peer.is_some_and(|p| match p.0.0 {
            Peer::Process(pid) => pid != 0,
            Peer::Tcp { server, client } => server.ip().is_loopback() && client.ip().is_loopback(),
            Peer::Unknown => false,
        })
    {
        return Err(error(
            StatusCode::FORBIDDEN,
            "directory preview unavailable",
        ));
    }
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(json!({"host":state.host_id().0,"feature":vapor_files::preview::DIRECTORY_FEATURE})),
    )
        .into_response())
}

async fn authorize(State(access): State<Access>, mut req: Request, next: Next) -> Response {
    let headers = req.headers();
    if !matches!(access.rule, HostRule::Socket | HostRule::Loopback(_)) {
        return error(StatusCode::NOT_FOUND, "unknown route").into_response();
    }
    // The original URI includes /v2 when nested, whereas uri() can be stripped.
    let is_ingest =
        req.method() == Method::POST && req.uri().path().trim_end_matches('/') == "/files";
    if is_ingest {
        if let Err((s, m)) = crate::events_v2::check_transport_headers(access.rule, headers) {
            return error(s, m).into_response();
        }
        let mut ct = headers.get_all(header::CONTENT_TYPE).iter();
        if !ct.next().is_some_and(|v| {
            v.as_bytes()
                .eq_ignore_ascii_case(b"application/octet-stream")
        }) || ct.next().is_some()
        {
            return error(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "send application/octet-stream",
            )
            .into_response();
        }
    } else if let Err((s, m)) =
        crate::events_v2::check_page_headers(access.rule, req.method(), headers)
    {
        return error(s, m).into_response();
    }
    if headers.get_all(header::AUTHORIZATION).iter().count() != 1
        || headers.contains_key("vapor-acting-session")
    {
        return error(
            StatusCode::UNAUTHORIZED,
            "send one bearer for the acting principal",
        )
        .into_response();
    }
    let writer = match access.guard.authenticated_writer(headers) {
        Ok(w) => w,
        Err((s, m)) => return error(s, m).into_response(),
    };
    let state = access.guard.daemon_state().clone();
    let caller = match writer {
        Writer::Person => {
            let peer = req.extensions().get::<ConnectInfo<Peer>>().map(|x| x.0);
            match crate::blocking::run(move || crate::connections::not_from_a_session(&state, peer))
                .await
            {
                Ok(Ok(())) => Caller::Person,
                Ok(Err(_)) => {
                    return error(StatusCode::FORBIDDEN, "use this session's issued token")
                        .into_response();
                }
                Err(_) => {
                    return error(StatusCode::SERVICE_UNAVAILABLE, "caller unavailable")
                        .into_response();
                }
            }
        }
        Writer::Session { session } => {
            let Some(record) = Caller::live_record(&state, &session) else {
                return error(StatusCode::FORBIDDEN, "unknown local session").into_response();
            };
            Caller::Session {
                record,
                wrapper: session,
            }
        }
        Writer::Wrapper { .. } => {
            return error(StatusCode::FORBIDDEN, "use a file writer credential").into_response();
        }
    };
    req.extensions_mut().insert(caller);
    next.run(req).await
}

async fn run<T: Send + 'static>(
    state: DaemonState,
    work: impl FnOnce(&mut Service, &DaemonState) -> io::Result<T> + Send + 'static,
) -> Result<T, HttpError> {
    crate::blocking::run(move || {
        let mut s = Service::open(&state)?;
        work(&mut s, &state)
    })
    .await
    .map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE, "file worker unavailable"))?
    .map_err(failure)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    kind: FileKind,
    name: String,
    way: Way,
    holder: Option<String>,
    mime: Option<String>,
}

async fn upload(
    State(state): State<DaemonState>,
    Extension(caller): Extension<Caller>,
    Query(q): Query<Create>,
    headers: HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<Value>), HttpError> {
    if headers.contains_key(header::CONTENT_ENCODING) {
        return Err(error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "send original file bytes",
        ));
    }
    let mut lengths = headers.get_all(header::CONTENT_LENGTH).iter();
    let declared = lengths
        .next()
        .map(|v| {
            v.to_str()
                .ok()
                .and_then(|s| {
                    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                        .then(|| s.parse::<u64>().ok())
                        .flatten()
                })
                .ok_or_else(|| error(StatusCode::BAD_REQUEST, "invalid content length"))
        })
        .transpose()?;
    if lengths.next().is_some() {
        return Err(error(StatusCode::BAD_REQUEST, "send one content length"));
    }
    let policy_state = state.clone();
    let policy = crate::blocking::run(move || size::Policy::load(&policy_state.vapor_store()?))
        .await
        .map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE, "file settings unavailable"))?
        .map_err(failure)?;
    if let Some(length) = declared.filter(|n| *n > policy.cap) {
        return Err(size::TooLarge {
            size: length,
            cap: policy.cap,
            lower_bound: false,
        }
        .response());
    }
    let permit = state.file_upload_slots().try_acquire_owned().map_err(|_| {
        error(
            StatusCode::TOO_MANY_REQUESTS,
            "all local file writers are busy",
        )
    })?;
    let result = run(state, move |s, state| {
        let _permit = permit;
        let reader = stream::Upload::new(body, declared, policy.cap);
        q.admit(s, state, &caller, reader, &policy, || {
            DaemonState::now_secs() as i64
        })
    })
    .await?;
    Ok((StatusCode::CREATED, Json(result)))
}

impl Create {
    fn admit(
        &self,
        s: &mut Service,
        state: &DaemonState,
        caller: &Caller,
        reader: impl io::Read,
        policy: &size::Policy,
        clock: impl Fn() -> i64,
    ) -> io::Result<Value> {
        let host = state.host_id().0.as_str();
        let actor = caller.actor();
        let staged = s.library.stage(reader, policy.cap)?;
        caller.confirm(&s.db, host)?;
        policy.confirm(&s.db)?;
        let now = clock();
        let entry = Admission {
            kind: self.kind,
            way: self.way,
            mime: self.mime.as_deref().unwrap_or("application/octet-stream"),
            name: &self.name,
            actor: &actor,
            host,
            now,
            holder: self.holder.as_deref(),
            // This local API cannot certify that fetched HTML was stripped at its source.
            signed_in_page: self.kind == FileKind::Page && self.way == Way::Fetched,
        };
        match s
            .library
            .admit_with(&mut s.db, staged, entry, |db, row, change, hold| {
                // If publication waited across midnight, retry against the new day's allowance.
                if clock() / 86_400 != now / 86_400 {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "file admission day changed",
                    ));
                }
                caller.confirm(db, host)?;
                policy.confirm(db)?;
                journal::admitted(db, row, change, hold)
            }) {
            Ok((file, _)) => {
                s.deliver(state)?;
                Ok(serde_json::to_value(file)?)
            }
            Err(e) => {
                if let Some(limit) = e
                    .get_ref()
                    .and_then(|inner| inner.downcast_ref::<manifest::AdmissionLimit>())
                {
                    journal::quota(&mut s.db, *limit, &actor, host, now)?;
                    s.deliver(state)?;
                }
                Err(e)
            }
        }
    }
}

fn session_may_see(
    db: &vapor_os::rusqlite::Connection,
    row: &manifest::FileMeta,
    record: &str,
) -> io::Result<bool> {
    let actor = format!("session/{record}");
    if row.made_by == actor || row.held.iter().any(|h| h == &actor) {
        return Ok(true);
    }
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM local_file_grant WHERE file_id=?1 AND session=?2)",
        vapor_os::rusqlite::params![row.id.as_str(), record],
        |r| r.get(0),
    )
    .map_err(service::sql)
}

fn has_uncleared_hold(db: &vapor_os::rusqlite::Connection, id: &FileId) -> io::Result<bool> {
    db.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM notifications
             WHERE key='files.screen/'||?1 AND state<>'resolved'
         ) OR EXISTS(
             SELECT 1 FROM local_file_intent
             WHERE kind='screen-notice' AND file_id=?1
               AND (
                   delivered=0
                   OR NOT EXISTS(
                       SELECT 1 FROM notifications
                       WHERE key='files.screen/'||?1
                   )
               )
         )",
        [id.as_str()],
        |r| r.get(0),
    )
    .map_err(service::sql)
}

fn list_for_session(
    db: &vapor_os::rusqlite::Connection,
    record: &str,
    query: &manifest::ListQuery<'_>,
    all: bool,
) -> io::Result<Vec<manifest::FileMeta>> {
    if !(1..=200).contains(&query.limit) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "file page limit must be between 1 and 200",
        ));
    }
    if let Some(holder) = query.held_by
        && (holder.trim().is_empty() || holder.len() > 1024 || holder.chars().any(char::is_control))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a nonempty reference or label of at most 1024 bytes",
        ));
    }
    let kind = query
        .kind
        .map(|k| {
            serde_json::to_value(k)?
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid file enum"))
        })
        .transpose()?;
    let trash: Option<bool> = (!all).then_some(query.trash);
    let actor = format!("session/{record}");
    let mut stmt = db
        .prepare(
            "SELECT id FROM file_manifest f
             WHERE purged_at IS NULL
               AND (?1 IS NULL OR (trash_cycle IS NOT NULL)=?1)
               AND id>?2
               AND (?3 IS NULL OR kind=?3)
               AND (?4 IS NULL OR EXISTS(
                   SELECT 1 FROM file_holder h
                   WHERE h.file_id=f.id AND h.holder=?4 AND h.active=1
               ))
               AND (
                   json_extract(f.metadata,'$.made_by')=?5
                   OR EXISTS(
                       SELECT 1 FROM file_holder sh
                       WHERE sh.file_id=f.id AND sh.holder=?5 AND sh.active=1
                   )
                   OR EXISTS(
                       SELECT 1 FROM local_file_grant g
                       WHERE g.file_id=f.id AND g.session=?6
                   )
               )
             ORDER BY id LIMIT ?7",
        )
        .map_err(service::sql)?;
    let ids = stmt
        .query_map(
            vapor_os::rusqlite::params![
                trash,
                query.after.unwrap_or(""),
                kind,
                query.held_by,
                actor,
                record,
                query.limit as i64,
            ],
            |r| r.get::<_, String>(0),
        )
        .map_err(service::sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(service::sql)?;
    let mut out = Vec::with_capacity(ids.len());
    for raw in ids {
        let id = FileId::try_from(raw)?;
        let row = manifest::get(db, &id)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "file not found"))?;
        out.push(row);
    }
    Ok(out)
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Listing {
    kind: Option<FileKind>,
    held_by: Option<String>,
    trash: bool,
    all: bool,
    revision: Option<u64>,
    after: Option<String>,
    limit: Option<usize>,
}
async fn list(
    State(state): State<DaemonState>,
    Extension(caller): Extension<Caller>,
    Query(q): Query<Listing>,
) -> Result<Json<Value>, HttpError> {
    run(state, move |s, state| {
        let n = q.limit.unwrap_or(50);
        let tx = s.db.unchecked_transaction().map_err(service::sql)?;
        caller.confirm(&tx, state.host_id().0.as_str())?;
        let revision: i64 = tx
            .query_row(
                "SELECT revision FROM local_file_version WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .map_err(service::sql)?;
        if q.revision
            .is_some_and(|n| i64::try_from(n).ok() != Some(revision))
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "file listing changed",
            ));
        }
        if q.all && q.trash {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "choose all files or trash",
            ));
        }
        let query = manifest::ListQuery {
            kind: q.kind,
            held_by: q.held_by.as_deref(),
            trash: q.trash,
            after: q.after.as_deref(),
            limit: n,
        };
        let rows = match &caller {
            Caller::Person => {
                if q.all {
                    manifest::list_including_trash(&tx, &query)?
                } else {
                    manifest::list(&tx, &query)?
                }
            }
            Caller::Session { record, .. } => list_for_session(&tx, record, &query, q.all)?,
        };
        let mut next = None;
        if let Some(last) = rows.last().filter(|_| rows.len() == n) {
            let lookahead = manifest::ListQuery {
                after: Some(last.id.as_str()),
                limit: 1,
                ..query
            };
            let rest = match &caller {
                Caller::Person => {
                    if q.all {
                        manifest::list_including_trash(&tx, &lookahead)?
                    } else {
                        manifest::list(&tx, &lookahead)?
                    }
                }
                Caller::Session { record, .. } => list_for_session(&tx, record, &lookahead, q.all)?,
            };
            if !rest.is_empty() {
                next = Some(last.id.as_str());
            }
        }
        tx.commit().map_err(service::sql)?;
        Ok(Json(
            json!({"files":rows,"next_cursor":next,"revision":revision}),
        ))
    })
    .await
}

async fn status(
    State(state): State<DaemonState>,
    Extension(caller): Extension<Caller>,
) -> Result<Json<Value>, HttpError> {
    run(state, move |s, state| {
        use vapor_os::rusqlite::{OptionalExtension, params};
        let day = DaemonState::now_secs() as i64 / 86400;
        let (device_bytes, actor_bytes): (i64, i64) =
            s.db.query_row(
                "SELECT COALESCE(SUM(CASE WHEN host=?2 THEN bytes ELSE 0 END),0),
                    COALESCE(SUM(CASE WHEN actor=?3 THEN bytes ELSE 0 END),0)
             FROM file_admission WHERE day=?1",
                params![day, state.host_id().0, caller.actor()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(service::sql)?;
        let audit:Option<Value>=s.db.query_row(
            "SELECT scanned_at,unknown_entries FROM local_file_audit WHERE singleton=1",[],
            |r|Ok(json!({"scanned_at":r.get::<_,i64>(0)?,"unknown_entries":r.get::<_,i64>(1)?})),
        ).optional().map_err(service::sql)?;
        let mut result = serde_json::to_value(manifest::status(&s.db)?)?;
        result["quota"] = json!({
            "utc_day":day,"device_bytes":device_bytes,"device_limit_bytes":2u64<<30,
            "actor_bytes":actor_bytes,"actor_limit_bytes":(!matches!(caller,Caller::Person)).then_some(500u64<<20)
        });
        result["last_audit"] = json!(audit);
        Ok(Json(result))
    })
    .await
}
fn named(db: &vapor_os::rusqlite::Connection, id: &FileId) -> io::Result<manifest::FileMeta> {
    manifest::get(db, id)?.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "file not found"))
}
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Meta {
    path: bool,
}
async fn meta(
    State(state): State<DaemonState>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<FileId>,
    Query(q): Query<Meta>,
) -> Result<Json<Value>, HttpError> {
    run(state, move |s, state| {
        let tx = s.db.unchecked_transaction().map_err(service::sql)?;
        caller.confirm(&tx, state.host_id().0.as_str())?;
        if matches!(caller, Caller::Session { .. }) && q.path {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "file action is not permitted",
            ));
        }
        let row = named(&tx, &id)?;
        if let Caller::Session { record, .. } = &caller
            && !session_may_see(&tx, &row, record)?
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "file action is not permitted",
            ));
        }
        tx.commit().map_err(service::sql)?;
        let mut object = serde_json::to_value(&row)?;
        if q.path {
            object["path"] = serde_json::to_value(s.library.read(&row)?.1)?;
        }
        Ok(Json(object))
    })
    .await
}

async fn read(
    State(state): State<DaemonState>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<FileId>,
    headers: HeaderMap,
) -> Result<Response, HttpError> {
    let mut values = headers.get_all(header::RANGE).iter();
    let range = values
        .next()
        .map(|v| v.to_str().map(str::to_owned))
        .transpose()
        .map_err(|_| error(StatusCode::RANGE_NOT_SATISFIABLE, "invalid range"))?;
    if values.next().is_some() {
        return Err(error(StatusCode::RANGE_NOT_SATISFIABLE, "send one range"));
    }
    let (row, verified) = run(state, move |s, state| {
        let tx = s.db.unchecked_transaction().map_err(service::sql)?;
        caller.confirm(&tx, state.host_id().0.as_str())?;
        let row = named(&tx, &id)?;
        if let Caller::Session { record, .. } = &caller
            && (!session_may_see(&tx, &row, record)? || has_uncleared_hold(&tx, &id)?)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "file action is not permitted",
            ));
        }
        tx.commit().map_err(service::sql)?;
        let (file, _) = s.library.read(&row)?;
        Ok((row, file))
    })
    .await?;
    let Some((start, len)) = stream::slice(range.as_deref(), row.bytes) else {
        return Ok((
            StatusCode::RANGE_NOT_SATISFIABLE,
            [(header::CONTENT_RANGE, format!("bytes */{}", row.bytes))],
        )
            .into_response());
    };
    let mut builder = Response::builder()
        .header(header::CONTENT_TYPE, &row.mime)
        .header(header::CONTENT_LENGTH, len)
        .header(header::ACCEPT_RANGES, "bytes")
        .header("x-vapor-source", "local")
        .header("x-content-type-options", "nosniff")
        .header("content-security-policy", "sandbox; default-src 'none'")
        .header(header::CACHE_CONTROL, "private, no-store");
    if range.is_some() {
        builder = builder.status(StatusCode::PARTIAL_CONTENT).header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{}/{}", start + len - 1, row.bytes),
        );
    }
    let body = stream::body(verified, start, len).map_err(failure)?;
    builder
        .body(body)
        .map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE, "file response unavailable"))
}

enum Change {
    Pin(bool),
    Trash,
    Restore,
}
async fn change(
    state: DaemonState,
    c: Caller,
    id: FileId,
    op: Change,
) -> Result<Json<Value>, HttpError> {
    if !matches!(c, Caller::Person) && !matches!(op, Change::Trash) {
        return Err(error(
            StatusCode::FORBIDDEN,
            "a local person must change file retention",
        ));
    }
    run(state, move |s, state| {
        let host = state.host_id().0.as_str();
        match op {
            Change::Pin(pin) => manifest::set_pin(&mut s.db, &id, host, pin)?,
            Change::Trash => {
                manifest::trash_with(
                    &mut s.db,
                    &id,
                    manifest::TrashBy::Person {
                        actor: &c.actor(),
                        host,
                    },
                    DaemonState::now_secs() as i64,
                    |db| {
                        c.confirm(db, host)?;
                        if matches!(c, Caller::Session { .. }) {
                            let row = manifest::get(db, &id)?.ok_or_else(|| {
                                io::Error::new(io::ErrorKind::NotFound, "file not found")
                            })?;
                            if row.made_by != c.actor() {
                                return Err(io::Error::new(
                                    io::ErrorKind::PermissionDenied,
                                    "file action is not permitted",
                                ));
                            }
                        }
                        Ok(())
                    },
                )?;
            }
            Change::Restore => manifest::restore(&mut s.db, &id)?,
        }
        s.deliver(state)?;
        Ok(Json(json!({"id":id})))
    })
    .await
}

async fn pin(
    State(s): State<DaemonState>,
    Extension(c): Extension<Caller>,
    Path(id): Path<FileId>,
) -> Result<Json<Value>, HttpError> {
    change(s, c, id, Change::Pin(true)).await
}
async fn unpin(
    State(s): State<DaemonState>,
    Extension(c): Extension<Caller>,
    Path(id): Path<FileId>,
) -> Result<Json<Value>, HttpError> {
    change(s, c, id, Change::Pin(false)).await
}
async fn trash(
    State(s): State<DaemonState>,
    Extension(c): Extension<Caller>,
    Path(id): Path<FileId>,
) -> Result<Json<Value>, HttpError> {
    change(s, c, id, Change::Trash).await
}
async fn restore(
    State(s): State<DaemonState>,
    Extension(c): Extension<Caller>,
    Path(id): Path<FileId>,
) -> Result<Json<Value>, HttpError> {
    change(s, c, id, Change::Restore).await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirm {
    through_cycle: i64,
}
async fn confirm(
    State(state): State<DaemonState>,
    Extension(c): Extension<Caller>,
    Json(q): Json<Confirm>,
) -> Result<Json<Value>, HttpError> {
    if !matches!(c, Caller::Person) {
        return Err(error(
            StatusCode::FORBIDDEN,
            "a local person must confirm the trash",
        ));
    }
    run(state, move |s, _| {
        if !manifest::confirm_pause(&mut s.db, q.through_cycle)? {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "stale purge confirmation",
            ));
        }
        Ok(Json(json!({"through_cycle":q.through_cycle})))
    })
    .await
}

pub(crate) use journal::maintenance;
