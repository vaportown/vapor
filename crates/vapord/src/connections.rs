// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Connections: credentials the person registers with this daemon, kept in the
//! platform's secret store, so that a later version can use them on a session's
//! behalf without the session holding them. This version stores them; nothing is
//! delivered to sessions.
//!
//! Behind the `connections` switch, off unless `VAPOR_CONNECTIONS` turns it on at
//! start. Off, every route here answers that connections are not available, and the
//! secret store is never opened, the display copy's table is never created, and
//! nothing is read or written.
//!
//! On:
//! - Each connection is one protected item in the secret store ([`item`]): its value
//!   and everything that decides where the value may be sent. Its id (`cn_` and a
//!   ULID) is minted here when the person adds it, and never reused.
//! - `vapor.db` holds a display copy for lists. It is compared with the items at start
//!   and before each list or show, and rewritten when they differ.
//! - Only the person changes a connection, with the local token, through a request
//!   made on this host: a session's or wrapper's token, Cloud Relay, and a listener on
//!   another interface are refused. Changing where a value may go asks for the value
//!   again and checks it.
//! - The value arrives once, base64 in the JSON body of an add, edit, or rotate. It is
//!   decoded into a zeroing buffer, the request's own buffer is zeroed when nothing
//!   else holds it, and no answer, log line, event, or error carries it.
//! - Rotating or removing keeps the old value as a retired item for 90 days; `forget`
//!   drops a removed connection's retired values at once.

mod item;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use axum::body::Bytes;
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use vapor_os::secrets::{SecretBytes, SecretStore};

use crate::events_v2::HostRule;
use crate::state::DaemonState;
use crate::tokens::Writer;
use item::{Auth, Connection, LIVE_PREFIX, RETIRED_KEEP_SECS, RETIRED_PREFIX, Retired, Settings};

/// The environment variable that turns the switch on at start: `1`, `on`, `true`, or
/// `yes`. Anything else, or nothing, leaves it off.
pub const CONNECTIONS_ENV: &str = "VAPOR_CONNECTIONS";

/// The switch's name, listed in `GET /v2/meta` while it is on.
pub const CONNECTIONS_FEATURE: &str = "connections";

const NOT_AVAILABLE: &str = "connections are not available on this daemon";

/// The largest request body a connection route reads.
const MAX_BODY: usize = 64 * 1024;

/// The switch, the store once opened, and the lock every change holds.
pub(crate) struct ConnectionNotes {
    on: AtomicBool,
    store: OnceLock<Result<Arc<dyn SecretStore>, String>>,
    /// How many times a store was opened: at most once per daemon.
    opened: AtomicU64,
    /// Held while a change reads and writes items, so names stay unique.
    writes: StdMutex<()>,
}

impl ConnectionNotes {
    pub(crate) fn from_env() -> Self {
        Self::new(crate::scoped_settings::enabled(
            std::env::var(CONNECTIONS_ENV).ok().as_deref(),
        ))
    }

    fn new(on: bool) -> Self {
        Self {
            on: AtomicBool::new(on),
            store: OnceLock::new(),
            opened: AtomicU64::new(0),
            writes: StdMutex::new(()),
        }
    }
}

impl DaemonState {
    fn connection_notes(&self) -> &ConnectionNotes {
        self.runtime_connections()
    }

    /// Whether the `connections` switch is on.
    pub fn connections_on(&self) -> bool {
        self.connection_notes().on.load(Ordering::Relaxed)
    }

    /// Turns the `connections` switch on or off for this daemon. It starts as
    /// `VAPOR_CONNECTIONS` sets it.
    pub fn set_connections(&self, on: bool) {
        self.connection_notes().on.store(on, Ordering::Relaxed);
    }

    /// How many times this daemon opened its secret store.
    pub fn connection_store_opened(&self) -> u64 {
        self.connection_notes().opened.load(Ordering::Relaxed)
    }

    /// The secret store, opened on first use while the switch is on. With the switch
    /// off this opens nothing.
    fn connection_store(&self) -> Result<Arc<dyn SecretStore>, String> {
        if !self.connections_on() {
            return Err(NOT_AVAILABLE.into());
        }
        let notes = self.connection_notes();
        notes
            .store
            .get_or_init(|| {
                notes.opened.fetch_add(1, Ordering::Relaxed);
                let folder = self
                    .database_path()
                    .and_then(|db| db.parent().map(std::path::Path::to_path_buf));
                vapor_os::secrets::open_for_daemon(folder.as_deref()).map_err(|err| {
                    format!("{NOT_AVAILABLE}: the secret store could not be opened: {err}")
                })
            })
            .clone()
    }
}

/// At daemon start, with the switch on: opens the store and repairs the display copy.
pub(crate) fn start(state: &DaemonState) {
    if !state.connections_on() {
        return;
    }
    let state = state.clone();
    crate::spawn_background(async move {
        let result = crate::blocking::run(move || {
            let store = state.connection_store()?;
            let db = state.vapor_store().map_err(|e| e.to_string())?;
            load(&*store, &db, now_secs()).map(|loaded| loaded.repaired)
        })
        .await;
        match result {
            Ok(Ok(repaired)) if !repaired.is_empty() => eprintln!(
                "vapord: connections: repaired the display copy of {}",
                repaired.join(", ")
            ),
            Ok(Ok(_)) => {}
            Ok(Err(err)) => eprintln!("vapord: connections: {err}"),
            Err(err) => eprintln!("vapord: connections: the start check stopped: {err}"),
        }
    });
}

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/connections/status", get(status))
        .route("/connections/list", post(list))
        .route("/connections/show", post(show))
        .route("/connections/add", post(add))
        .route("/connections/edit", post(edit))
        .route("/connections/rotate", post(rotate))
        .route("/connections/remove", post(remove))
        .route("/connections/forget", post(forget))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY))
}

/// A refused request: its status and message. Messages never carry a value.
struct Refused(StatusCode, String);

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

fn refuse(status: StatusCode, message: impl Into<String>) -> Refused {
    Refused(status, message.into())
}

fn bad(message: impl Into<String>) -> Refused {
    refuse(StatusCode::BAD_REQUEST, message)
}

fn internal(message: impl Into<String>) -> Refused {
    refuse(StatusCode::INTERNAL_SERVER_ERROR, message)
}

fn now_secs() -> u64 {
    DaemonState::now_secs()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Only the person, through a request made on this host.
fn the_person_here(writer: Option<&Writer>, rule: HostRule) -> Result<(), Refused> {
    if matches!(rule, HostRule::Remote | HostRule::Relay) {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "connections are read and changed only through a request made on this computer",
        ));
    }
    match writer {
        Some(Writer::Person) => Ok(()),
        Some(Writer::Session { .. } | Writer::Wrapper { .. }) => Err(refuse(
            StatusCode::FORBIDDEN,
            "connections are read and changed by the person at this computer, not from inside a session",
        )),
        None => Err(refuse(
            StatusCode::UNAUTHORIZED,
            "send the local token from the daemon's local-token file",
        )),
    }
}

/// Runs one connection request: checks the switch first, so with it off nothing else
/// runs, then the caller, then `work` on the blocking pool with the store, the
/// database, and the change lock held.
async fn handle(
    state: DaemonState,
    writer: Option<Writer>,
    rule: HostRule,
    bytes: Bytes,
    work: impl FnOnce(&dyn SecretStore, &vapor_store::VaporStore, &[u8]) -> Result<Value, Refused>
    + Send
    + 'static,
) -> Response {
    if !state.connections_on() {
        wipe(bytes);
        return refuse(StatusCode::NOT_FOUND, NOT_AVAILABLE).into_response();
    }
    if let Err(refused) = the_person_here(writer.as_ref(), rule) {
        wipe(bytes);
        return refused.into_response();
    }
    let joined = crate::blocking::run(move || {
        let result = (|| {
            let store = state
                .connection_store()
                .map_err(|e| refuse(StatusCode::SERVICE_UNAVAILABLE, e))?;
            let db = state.vapor_store().map_err(|e| internal(e.to_string()))?;
            db.connections_ensure().map_err(internal)?;
            let _held = state
                .connection_notes()
                .writes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            work(&*store, &db, &bytes)
        })();
        wipe(bytes);
        result
    })
    .await;
    match joined {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(refused)) => refused.into_response(),
        Err(_) => internal("the request stopped").into_response(),
    }
}

/// Zeroes a request body when this is its only holder. The body may carry a value.
fn wipe(bytes: Bytes) {
    if let Ok(mut owned) = bytes.try_into_mut() {
        use vapor_os::secrets::Zeroize as _;
        owned[..].zeroize();
    }
}

/// Parses a request body. The refusal is generic: a parser's message can quote the
/// text it failed on, and that text may be a value.
fn body<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, Refused> {
    serde_json::from_slice(bytes).map_err(|_| {
        bad("the request body is not a valid connection request; values travel as standard base64")
    })
}

fn decode_value(text: &str) -> Result<SecretBytes, Refused> {
    let value =
        SecretBytes::from_base64(text).ok_or_else(|| bad("the value is not standard base64"))?;
    item::check_value(&value).map_err(bad)?;
    Ok(value)
}

/// What the store holds, read and checked, with the display copy made to match.
struct Loaded {
    live: Vec<Connection>,
    retired: Vec<(String, Retired)>,
    /// Names whose display copy was added, changed, or removed.
    repaired: Vec<String>,
}

/// Reads every item, drops retired values past their keep time, and repairs the
/// display copy.
fn load(store: &dyn SecretStore, db: &vapor_store::VaporStore, now: u64) -> Result<Loaded, String> {
    db.connections_ensure()?;
    let mut live = Vec::new();
    let mut retired = Vec::new();
    for key in store
        .keys()
        .map_err(|e| format!("the secret store could not be listed: {e}"))?
    {
        let Some(item) = store
            .get(&key)
            .map_err(|e| format!("the secret store could not be read: {e}"))?
        else {
            continue;
        };
        if key.starts_with(LIVE_PREFIX) {
            let conn = Connection::from_item(&item)?;
            if conn.id != key {
                return Err("a protected item is filed under another id".into());
            }
            live.push(conn);
        } else if key.starts_with(RETIRED_PREFIX) {
            let old = Retired::from_item(&item)?;
            if old.retired_at.saturating_add(RETIRED_KEEP_SECS) < now {
                store
                    .delete(&key)
                    .map_err(|e| format!("the secret store could not be changed: {e}"))?;
            } else {
                retired.push((key, old));
            }
        }
    }
    live.sort_by(|a, b| a.name.cmp(&b.name));
    let rows: Vec<_> = live.iter().map(Connection::row).collect();
    let repaired = db.connection_rows_replace(&rows)?;
    Ok(Loaded {
        live,
        retired,
        repaired,
    })
}

fn load_for(store: &dyn SecretStore, db: &vapor_store::VaporStore) -> Result<Loaded, Refused> {
    let loaded = load(store, db, now_secs()).map_err(internal)?;
    if !loaded.repaired.is_empty() {
        eprintln!(
            "vapord: connections: repaired the display copy of {}",
            loaded.repaired.join(", ")
        );
    }
    Ok(loaded)
}

fn named<'a>(loaded: &'a Loaded, name: &str) -> Result<&'a Connection, Refused> {
    loaded.live.iter().find(|c| c.name == name).ok_or_else(|| {
        refuse(
            StatusCode::NOT_FOUND,
            "no connection by that name on this computer",
        )
    })
}

fn put(store: &dyn SecretStore, key: &str, item: &SecretBytes) -> Result<(), Refused> {
    store
        .put(key, item)
        .map_err(|e| internal(format!("the secret store could not be written: {e}")))
}

/// What `show` and the answers to changes print: the display copy, and the item's
/// other settings. Never a value or the fingerprint key.
fn describe(conn: &Connection, db: &vapor_store::VaporStore) -> Value {
    let last_used = db
        .connection_rows()
        .ok()
        .and_then(|rows| rows.into_iter().find(|r| r.id == conn.id))
        .and_then(|r| r.last_used_at);
    let s = &conn.settings;
    json!({
        "id": conn.id,
        "name": conn.name,
        "about": s.about,
        "kind": s.auth.kind(),
        "auth": s.auth,
        "hosts": s.hosts,
        "port": s.port,
        "extra_headers": s.extra_headers,
        "idempotency_header": s.idempotency_header,
        "via": s.via,
        "sensitive": s.sensitive,
        "private": s.private,
        "exposed_env": s.exposed_env,
        "daily_cap": s.daily_cap,
        "unsafe_get": s.unsafe_get,
        "fingerprint": conn.fingerprint(),
        "created_at": conn.created_at,
        "rotated_at": conn.rotated_at,
        "last_used_at": last_used,
    })
}

/// `GET /v2/connections/status`: whether connections are available and which store
/// holds them. Off, it opens nothing.
async fn status(State(state): State<DaemonState>) -> Response {
    if !state.connections_on() {
        return refuse(StatusCode::NOT_FOUND, NOT_AVAILABLE).into_response();
    }
    let joined = crate::blocking::run(move || state.connection_store()).await;
    match joined {
        Ok(Ok(store)) => Json(json!({
            "available": true,
            "backend": store.backend().as_str(),
            "test_build": vapor_os::secrets::TEST_BUILD,
        }))
        .into_response(),
        Ok(Err(err)) => refuse(StatusCode::SERVICE_UNAVAILABLE, err).into_response(),
        Err(_) => internal("the request stopped").into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NameBody {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyBody {}

async fn list(
    State(state): State<DaemonState>,
    writer: Option<Extension<Writer>>,
    Extension(rule): Extension<HostRule>,
    bytes: Bytes,
) -> Response {
    handle(
        state,
        writer.map(|w| w.0),
        rule,
        bytes,
        |store, db, bytes| {
            if !bytes.is_empty() {
                let _: EmptyBody = body(bytes)?;
            }
            let loaded = load_for(store, db)?;
            let rows = db.connection_rows().map_err(internal)?;
            Ok(json!({
                "connections": rows,
                "repaired": loaded.repaired,
                "retired_values": loaded.retired.len(),
            }))
        },
    )
    .await
}

async fn show(
    State(state): State<DaemonState>,
    writer: Option<Extension<Writer>>,
    Extension(rule): Extension<HostRule>,
    bytes: Bytes,
) -> Response {
    handle(
        state,
        writer.map(|w| w.0),
        rule,
        bytes,
        |store, db, bytes| {
            let b: NameBody = body(bytes)?;
            let loaded = load_for(store, db)?;
            let conn = named(&loaded, &b.name)?;
            let mut out = describe(conn, db);
            out["retired_values"] = json!(
                loaded
                    .retired
                    .iter()
                    .filter(|(_, r)| r.connection == conn.id)
                    .count()
            );
            out["repaired"] = json!(loaded.repaired);
            Ok(out)
        },
    )
    .await
}

/// The body of an add or an edit. In an edit each field present replaces the stored
/// one, and `kind` stays as it was.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangeBody<'a> {
    name: String,
    /// For an add: bearer, header, basic, or query.
    kind: Option<String>,
    /// For an add, the value. For an edit, the stored value typed again: changing a
    /// connection needs it.
    #[serde(borrow)]
    value_b64: &'a str,
    #[serde(default)]
    about: Option<String>,
    #[serde(default)]
    hosts: Option<Vec<String>>,
    #[serde(default)]
    port: Option<u16>,
    /// For `header`: the header's name, and an optional prefix before the value.
    #[serde(default)]
    header: Option<String>,
    #[serde(default)]
    prefix: Option<String>,
    /// For `basic`.
    #[serde(default)]
    user: Option<String>,
    /// For `query`.
    #[serde(default)]
    param: Option<String>,
    #[serde(default)]
    extra_headers: Option<Vec<String>>,
    /// An empty string removes it.
    #[serde(default)]
    idempotency_header: Option<String>,
    #[serde(default)]
    via: Option<Vec<String>>,
    #[serde(default)]
    sensitive: Option<bool>,
    #[serde(default)]
    private: Option<bool>,
    /// An empty string removes it.
    #[serde(default)]
    exposed_env: Option<String>,
    #[serde(default)]
    confirm_exposed: bool,
    /// Zero removes it.
    #[serde(default)]
    daily_cap: Option<u32>,
    #[serde(default)]
    unsafe_get: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RotateBody<'a> {
    name: String,
    /// The new value.
    #[serde(borrow)]
    value_b64: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForgetBody {
    name: String,
    #[serde(default)]
    now: bool,
}

fn non_empty(text: Option<String>) -> Option<String> {
    text.filter(|t| !t.is_empty())
}

/// Applies `fields` over `settings`. `kind` names the auth scheme; its fields come
/// from `fields`, or stay as they were when `fields` leaves them out.
fn apply(settings: &mut Settings, kind: &str, f: ChangeBody<'_>) -> Result<bool, Refused> {
    if kind != "header" && (f.header.is_some() || f.prefix.is_some()) {
        return Err(bad("--header and --prefix go with a header connection"));
    }
    if kind != "basic" && f.user.is_some() {
        return Err(bad("--user goes with a basic connection"));
    }
    if kind != "query" && f.param.is_some() {
        return Err(bad("--param goes with a query connection"));
    }
    let auth = match (kind, &settings.auth) {
        ("bearer", _) => Auth::Bearer,
        ("header", old) => {
            let (old_name, old_prefix) = match old {
                Auth::Header { name, prefix } => (Some(name.clone()), prefix.clone()),
                _ => (None, None),
            };
            let name = f
                .header
                .or(old_name)
                .ok_or_else(|| bad("a header connection needs --header"))?;
            let prefix = match f.prefix {
                Some(p) => non_empty(Some(p)),
                None => old_prefix,
            };
            Auth::Header { name, prefix }
        }
        ("basic", old) => {
            let user = f
                .user
                .or(match old {
                    Auth::Basic { user } => Some(user.clone()),
                    _ => None,
                })
                .ok_or_else(|| bad("a basic connection needs --user"))?;
            Auth::Basic { user }
        }
        ("query", old) => {
            let param = f
                .param
                .or(match old {
                    Auth::Query { param } => Some(param.clone()),
                    _ => None,
                })
                .ok_or_else(|| bad("a query connection needs --param"))?;
            Auth::Query { param }
        }
        _ => return Err(bad("the kind is bearer, header, basic, or query")),
    };
    settings.auth = auth;
    if let Some(about) = f.about {
        settings.about = about;
    }
    if let Some(hosts) = f.hosts {
        settings.hosts = hosts;
    }
    if let Some(port) = f.port {
        settings.port = port;
    }
    if let Some(headers) = f.extra_headers {
        settings.extra_headers = headers;
    }
    if let Some(header) = f.idempotency_header {
        settings.idempotency_header = non_empty(Some(header));
    }
    if let Some(via) = f.via {
        settings.via = via;
    }
    if let Some(sensitive) = f.sensitive {
        settings.sensitive = sensitive;
    }
    if let Some(private) = f.private {
        settings.private = private;
    }
    if let Some(env) = f.exposed_env {
        settings.exposed_env = non_empty(Some(env));
    }
    if let Some(cap) = f.daily_cap {
        settings.daily_cap = (cap != 0).then_some(cap);
    }
    if let Some(hosts) = f.unsafe_get {
        settings.unsafe_get = hosts;
    }
    Ok(f.confirm_exposed)
}

async fn add(
    State(state): State<DaemonState>,
    writer: Option<Extension<Writer>>,
    Extension(rule): Extension<HostRule>,
    bytes: Bytes,
) -> Response {
    handle(
        state,
        writer.map(|w| w.0),
        rule,
        bytes,
        |store, db, bytes| {
            let b: ChangeBody<'_> = body(bytes)?;
            let value = decode_value(b.value_b64)?;
            item::check_name(&b.name).map_err(bad)?;
            let name = b.name.clone();
            let kind = b
                .kind
                .clone()
                .ok_or_else(|| bad("an add names its kind: bearer, header, basic, or query"))?;
            let mut settings = Settings {
                about: String::new(),
                hosts: Vec::new(),
                port: 443,
                auth: Auth::Bearer,
                extra_headers: Vec::new(),
                idempotency_header: None,
                via: Vec::new(),
                sensitive: false,
                private: false,
                exposed_env: None,
                daily_cap: None,
                unsafe_get: Vec::new(),
            };
            let confirm = apply(&mut settings, &kind, b)?;
            item::check_settings(&mut settings, confirm).map_err(bad)?;
            let loaded = load_for(store, db)?;
            if loaded.live.iter().any(|c| c.name == name) {
                return Err(refuse(
                    StatusCode::CONFLICT,
                    "a connection by that name is already on this computer",
                ));
            }
            let now = now_secs();
            let conn = Connection {
                id: item::mint_id(LIVE_PREFIX, now_ms()).map_err(internal)?,
                name,
                settings,
                value,
                fp_key: Connection::new_fp_key().map_err(internal)?,
                created_at: now,
                rotated_at: None,
            };
            put(store, &conn.id, &conn.to_item().map_err(internal)?)?;
            load_for(store, db)?;
            Ok(describe(&conn, db))
        },
    )
    .await
}

async fn edit(
    State(state): State<DaemonState>,
    writer: Option<Extension<Writer>>,
    Extension(rule): Extension<HostRule>,
    bytes: Bytes,
) -> Response {
    handle(state, writer.map(|w| w.0), rule, bytes, |store, db, bytes| {
        let b: ChangeBody<'_> = body(bytes)?;
        if b.kind.is_some() {
            return Err(bad("an edit keeps the kind; remove the connection and add it again to change it"));
        }
        let typed = SecretBytes::from_base64(b.value_b64)
            .ok_or_else(|| bad("the value is not standard base64"))?;
        let loaded = load_for(store, db)?;
        let old = named(&loaded, &b.name)?;
        if !old.value.same_as(&typed) {
            return Err(refuse(
                StatusCode::FORBIDDEN,
                "the value typed is not this connection's value; changing a connection needs it",
            ));
        }
        let mut settings = old.settings.clone();
        let kind = old.settings.auth.kind();
        let confirm = apply(&mut settings, kind, b)?;
        item::check_settings(&mut settings, confirm).map_err(bad)?;
        let conn = Connection {
            id: old.id.clone(),
            name: old.name.clone(),
            settings,
            value: typed,
            fp_key: SecretBytes::copy_of(old.fp_key.expose()),
            created_at: old.created_at,
            rotated_at: old.rotated_at,
        };
        put(store, &conn.id, &conn.to_item().map_err(internal)?)?;
        load_for(store, db)?;
        Ok(describe(&conn, db))
    })
    .await
}

/// Files `value` as a retired value of `conn`.
fn retire(store: &dyn SecretStore, conn: &Connection, now: u64) -> Result<(), Refused> {
    let retired = Retired {
        connection: conn.id.clone(),
        name: conn.name.clone(),
        auth: conn.settings.auth.clone(),
        value: SecretBytes::copy_of(conn.value.expose()),
        retired_at: now,
    };
    let key = item::mint_id(RETIRED_PREFIX, now_ms()).map_err(internal)?;
    put(store, &key, &retired.to_item().map_err(internal)?)
}

async fn rotate(
    State(state): State<DaemonState>,
    writer: Option<Extension<Writer>>,
    Extension(rule): Extension<HostRule>,
    bytes: Bytes,
) -> Response {
    handle(
        state,
        writer.map(|w| w.0),
        rule,
        bytes,
        |store, db, bytes| {
            let b: RotateBody<'_> = body(bytes)?;
            let value = decode_value(b.value_b64)?;
            let loaded = load_for(store, db)?;
            let old = named(&loaded, &b.name)?;
            let now = now_secs();
            retire(store, old, now)?;
            let conn = Connection {
                id: old.id.clone(),
                name: old.name.clone(),
                settings: old.settings.clone(),
                value,
                fp_key: SecretBytes::copy_of(old.fp_key.expose()),
                created_at: old.created_at,
                rotated_at: Some(now),
            };
            put(store, &conn.id, &conn.to_item().map_err(internal)?)?;
            load_for(store, db)?;
            Ok(describe(&conn, db))
        },
    )
    .await
}

async fn remove(
    State(state): State<DaemonState>,
    writer: Option<Extension<Writer>>,
    Extension(rule): Extension<HostRule>,
    bytes: Bytes,
) -> Response {
    handle(
        state,
        writer.map(|w| w.0),
        rule,
        bytes,
        |store, db, bytes| {
            let b: NameBody = body(bytes)?;
            let loaded = load_for(store, db)?;
            let old = named(&loaded, &b.name)?;
            retire(store, old, now_secs())?;
            store
                .delete(&old.id)
                .map_err(|e| internal(format!("the secret store could not be changed: {e}")))?;
            load_for(store, db)?;
            Ok(json!({
                "removed": old.name,
                "id": old.id,
                "retired_for_days": RETIRED_KEEP_SECS / 86_400,
            }))
        },
    )
    .await
}

async fn forget(
    State(state): State<DaemonState>,
    writer: Option<Extension<Writer>>,
    Extension(rule): Extension<HostRule>,
    bytes: Bytes,
) -> Response {
    handle(
        state,
        writer.map(|w| w.0),
        rule,
        bytes,
        |store, db, bytes| {
            let b: ForgetBody = body(bytes)?;
            if !b.now {
                return Err(bad(
                    "forget drops retired values at once; say so with --now",
                ));
            }
            let loaded = load_for(store, db)?;
            if loaded.live.iter().any(|c| c.name == b.name) {
                return Err(refuse(
                    StatusCode::CONFLICT,
                    "that connection is still on this computer; remove it first",
                ));
            }
            let mut dropped = 0;
            for (key, old) in &loaded.retired {
                if old.name == b.name {
                    store.delete(key).map_err(|e| {
                        internal(format!("the secret store could not be changed: {e}"))
                    })?;
                    dropped += 1;
                }
            }
            Ok(json!({ "forgotten": b.name, "retired_values_dropped": dropped }))
        },
    )
    .await
}

#[cfg(test)]
mod tests;
