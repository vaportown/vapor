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
//! nothing is read or written. The switch is for rolling the feature out; nothing
//! relies on it for safety.
//!
//! On:
//! - Each connection is one protected item in the secret store ([`item`]): its value
//!   and everything that decides where the value may be sent. Its id (`cn_` and a
//!   ULID) is minted here when the person adds it, and never reused.
//! - `vapor.db` holds a display copy for lists. It is compared with the items at start
//!   and before each list or show, and rewritten when they differ. What `ls` and
//!   `show` answer is built from the items, not read back from the copy.
//! - Only the person changes a connection, with the local token, through a request
//!   made on this host: a session's or wrapper's token, Cloud Relay, and a listener on
//!   another interface are refused. While sessions run, a request from a process that
//!   descends from one of their wrappers is refused too. That is attribution, not
//!   proof that the person is at the keyboard: any process of the same user that can
//!   read the local token can still act as the person, so no version may deliver a
//!   value until a rule for the person's presence exists.
//! - Changing where a value may go asks for the value again. A wrong value is
//!   counted per connection in the secret store, so the count outlives a restart:
//!   after 5 wrong values in a row, checks of that connection wait 1 minute, then 2,
//!   4, and so on up to a day after each further wrong value, and a right value
//!   clears the count. The check compares keyed digests of fixed length in constant
//!   time.
//! - Rotating with the current value keeps the connection's id; rotating without it
//!   gives the connection a new id, so nothing that named the old id applies to the
//!   new value. Every rotation draws a new fingerprint key.
//! - The value arrives base64 in the JSON body of an add, edit, or rotate and is
//!   decoded into a zeroing buffer. The request's bytes are not zeroed: they live in
//!   the HTTP server's buffers (its connection read buffer, and the body that shares
//!   it), which are freed without zeroing. No answer, log line, event, or error
//!   carries a value.
//! - Rotating or removing keeps the old value as a retired item for 90 days, at most
//!   20 per connection; `forget --now` drops a connection's retired values at once.
//! - The local person or a session wrapper can submit a batch of text to
//!   `POST /v2/redact`. The reply contains the text with current and retained
//!   values replaced by their connection labels. If a batch cannot be checked,
//!   the caller must keep its input pending and retry before writing it.
//! - With the switch on, the daemon turns its core dumps off and refuses debuggers
//!   where the platform allows ([`vapor_os::secrets::protect_process`]).

mod item;
mod redaction;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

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
use crate::http::Peer;
use crate::state::DaemonState;
use crate::tokens::Writer;
use item::{
    Auth, Connection, LIVE_PREFIX, LOCK_PREFIX, Lockout, RETIRED_KEEP_SECS, RETIRED_PER_CONNECTION,
    RETIRED_PREFIX, Retired, Settings,
};

/// The environment variable that turns the switch on at start: `1`, `on`, `true`, or
/// `yes`. Anything else, or nothing, leaves it off.
pub const CONNECTIONS_ENV: &str = "VAPOR_CONNECTIONS";

/// The switch's name, listed in `GET /v2/meta` while it is on.
pub const CONNECTIONS_FEATURE: &str = "connections";

/// A durable ID-changing rotation. The key names the old connection and the item
/// contains the complete replacement, including its freshly minted ID.
const ROTATION_PREFIX: &str = "rotate_";

const NOT_AVAILABLE: &str = "connections are not available on this daemon";

/// The largest request body a connection route reads.
const MAX_BODY: usize = 64 * 1024;

/// Wrong values a connection takes before checks of it wait.
const FREE_FAILURES: u32 = 5;
/// The wait after the fifth wrong value; it doubles with each further one.
const FIRST_WAIT_SECS: u64 = 60;
/// The longest wait.
const MAX_WAIT_SECS: u64 = 24 * 60 * 60;

/// The switch, the store once opened, and the lock every change holds.
pub(crate) struct ConnectionNotes {
    on: AtomicBool,
    store: StdMutex<Option<Arc<dyn SecretStore>>>,
    /// How many times a store was opened: at most once per daemon.
    opened: AtomicU64,
    /// Held while a change reads and writes items, so names stay unique.
    writes: StdMutex<()>,
    redaction: StdMutex<redaction::Cache>,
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
            store: StdMutex::new(None),
            opened: AtomicU64::new(0),
            writes: StdMutex::new(()),
            redaction: StdMutex::new(redaction::Cache::default()),
        }
    }

    fn open_store(
        &self,
        open: impl FnOnce() -> std::io::Result<Arc<dyn SecretStore>>,
    ) -> Result<Arc<dyn SecretStore>, String> {
        let mut cached = self.store.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(store) = &*cached {
            return Ok(Arc::clone(store));
        }
        let store = open()
            .map_err(|e| format!("{NOT_AVAILABLE}: the secret store could not be opened: {e}"))?;
        *cached = Some(Arc::clone(&store));
        self.opened.fetch_add(1, Ordering::Relaxed);
        Ok(store)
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
        self.connection_notes().open_store(|| {
            let folder = self
                .database_path()
                .and_then(|db| db.parent().map(std::path::Path::to_path_buf));
            vapor_os::secrets::open_for_daemon(folder.as_deref())
        })
    }
}

/// At daemon start, with the switch on: keeps the process out of core dumps and away
/// from debuggers where the platform allows, opens the store, and repairs the display
/// copy under the change lock.
pub(crate) fn start(state: &DaemonState) {
    if !state.connections_on() {
        return;
    }
    let done = vapor_os::secrets::protect_process();
    eprintln!(
        "vapord: connections: core dumps {}, debuggers {}",
        if done.core_dumps_off {
            "off"
        } else {
            "unchanged"
        },
        if done.tracing_refused {
            "refused"
        } else {
            "unchanged"
        },
    );
    let state = state.clone();
    crate::spawn_background(async move {
        let result = crate::blocking::run(move || {
            let store = state.connection_store()?;
            let db = state.vapor_store().map_err(|e| e.to_string())?;
            let _held = state
                .connection_notes()
                .writes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            load(&*store, &db, now_secs()).map(|loaded| {
                log_repairs(&loaded);
            })
        })
        .await;
        match result {
            Ok(Ok(())) => {}
            Ok(Err(err)) => eprintln!("vapord: connections: {err}"),
            Err(err) => eprintln!("vapord: connections: the start check stopped: {err}"),
        }
    });
}

/// Writes what a load repaired or found to the daemon's log. Names come from rows any
/// process of the user can write, so only the characters a name may hold are printed.
fn log_repairs(loaded: &Loaded) {
    if !loaded.repaired.is_empty() {
        let names: Vec<String> = loaded.repaired.iter().map(|n| log_safe(n)).collect();
        eprintln!(
            "vapord: connections: repaired the display copy of {}",
            names.join(", ")
        );
    }
    for problem in &loaded.problems {
        eprintln!("vapord: connections: {}", log_safe(problem));
    }
}

fn log_safe(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(200)
        .collect()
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
        .route("/redact", post(redaction::redact))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY))
}

/// A refused request: its status and message. Messages never carry a value.
pub(crate) struct Refused(StatusCode, String);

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

/// The process ids of the session wrappers running on this host, as the daemon tracks
/// them.
fn wrapper_pids(state: &DaemonState) -> Vec<u32> {
    use vapor_proto::TaskState;
    state
        .list_tasks()
        .into_iter()
        .filter(|t| !matches!(t.state, TaskState::Exited | TaskState::Failed))
        .filter(|t| t.host_id.as_ref().is_none_or(|id| id == state.host_id()))
        .filter_map(|t| t.pid)
        .collect()
}

/// Refuses a request whose sending process descends from a running session's
/// wrapper. This attributes a request to a session; it does not prove the person sent
/// it.
pub(crate) fn not_from_a_session(state: &DaemonState, peer: Option<Peer>) -> Result<(), Refused> {
    // A request handed to the router in-process has no connection to look at.
    let Some(peer) = peer else { return Ok(()) };
    let wrappers = wrapper_pids(state);
    if wrappers.is_empty() {
        return Ok(());
    }
    let pid = match peer {
        Peer::Process(pid) => Some(pid),
        Peer::Tcp { server, client } => vapor_os::peer::loopback_client_pid(server, client),
        Peer::Unknown => None,
    };
    match pid.and_then(|pid| vapor_os::peer::descends_from(pid, &wrappers)) {
        Some(false) => Ok(()),
        Some(true) => Err(refuse(
            StatusCode::FORBIDDEN,
            "connections are read and changed by the person at this computer, not from inside a session",
        )),
        None => Err(refuse(
            StatusCode::FORBIDDEN,
            "sessions are running and the daemon could not tell which process sent this request",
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
    peer: Option<Peer>,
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
            not_from_a_session(&state, peer)?;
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
            // A store operation can partially complete and be repaired on the
            // next read. Discard the old matcher even if the operation fails.
            state
                .connection_notes()
                .redaction
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .invalidate();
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
/// For an ordinary request it is not the only holder: the body shares the HTTP
/// server's read buffer, and this does nothing. Nothing may rely on it.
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
    /// The live connections that passed the checks, by name.
    live: Vec<Connection>,
    retired: Vec<(String, Retired)>,
    /// Names whose display copy was added, changed, or removed.
    repaired: Vec<String>,
    /// Items the person must look at, by id: live items that failed the checks or
    /// share a name, and retired values that cannot be read.
    problems: Vec<String>,
    /// Whether a live item is among the problems: then nothing is shown or changed
    /// until one is removed by its id.
    blocked: bool,
}

/// Reads every item, drops retired values past their keep time or past the newest
/// [`RETIRED_PER_CONNECTION`] of their connection, drops counts of wrong values whose
/// connection is gone, and repairs the display copy.
fn load(store: &dyn SecretStore, db: &vapor_store::VaporStore, now: u64) -> Result<Loaded, String> {
    db.connections_ensure()?;
    let mut live: Vec<Connection> = Vec::new();
    let mut retired = Vec::new();
    let mut locks = Vec::new();
    let mut problems = Vec::new();
    let mut blocked = false;
    let mut held_ids = Vec::new();
    let changed = |e: std::io::Error| format!("the secret store could not be changed: {e}");
    for key in finish_rotations(store).map_err(|e| e.to_string())? {
        if key.starts_with(LOCK_PREFIX) {
            locks.push(key);
            continue;
        }
        let Some(item) = store
            .get(&key)
            .map_err(|e| format!("the secret store could not be read: {e}"))?
        else {
            continue;
        };
        if key.starts_with(LIVE_PREFIX) {
            held_ids.push(key.clone());
            let checked = Connection::from_item(&item).and_then(|conn| {
                if conn.id != key {
                    return Err("it is filed under another id".into());
                }
                conn.check_read()?;
                Ok(conn)
            });
            match checked {
                Ok(conn) => live.push(conn),
                Err(why) => {
                    problems.push(format!("the protected item {key} cannot be used: {why}"));
                    blocked = true;
                }
            }
        } else if key.starts_with(RETIRED_PREFIX) {
            match Retired::from_item(&item) {
                Ok(old) if old.retired_at.saturating_add(RETIRED_KEEP_SECS) < now => {
                    store.delete(&key).map_err(changed)?;
                }
                Ok(old) => retired.push((key, old)),
                Err(why) => problems.push(format!("the retired value {key} cannot be read: {why}")),
            }
        }
    }
    // Two live items with one name: neither is used.
    live.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    let mut unique: Vec<Connection> = Vec::with_capacity(live.len());
    let mut i = 0;
    while i < live.len() {
        let mut j = i + 1;
        while j < live.len() && live[j].name == live[i].name {
            j += 1;
        }
        if j - i > 1 {
            let ids: Vec<&str> = live[i..j].iter().map(|c| c.id.as_str()).collect();
            problems.push(format!(
                "the protected items {} carry one name",
                ids.join(" and ")
            ));
            blocked = true;
        }
        i = j;
    }
    for conn in live {
        let clash = problems.iter().any(|p| p.contains(&conn.id));
        if !clash {
            unique.push(conn);
        }
    }
    // The newest retired values of each connection are kept.
    retired.sort_by(|(ka, a), (kb, b)| {
        a.connection
            .cmp(&b.connection)
            .then(b.retired_at.cmp(&a.retired_at))
            .then(kb.cmp(ka))
    });
    let mut kept = Vec::with_capacity(retired.len());
    let mut run = 0;
    let mut last: Option<String> = None;
    for (key, old) in retired {
        if last.as_deref() == Some(old.connection.as_str()) {
            run += 1;
        } else {
            run = 1;
            last = Some(old.connection.clone());
        }
        if run > RETIRED_PER_CONNECTION {
            store.delete(&key).map_err(changed)?;
        } else {
            kept.push((key, old));
        }
    }
    for key in locks {
        let connection = &key[LOCK_PREFIX.len()..];
        if !held_ids.iter().any(|id| id == connection) {
            store.delete(&key).map_err(changed)?;
        }
    }
    let rows: Vec<_> = unique.iter().map(Connection::row).collect();
    let repaired = db.connection_rows_replace(&rows)?;
    Ok(Loaded {
        live: unique,
        retired: kept,
        repaired,
        problems,
        blocked,
    })
}

/// Loads, logs what was repaired, and refuses while a live item needs the person.
fn load_for(store: &dyn SecretStore, db: &vapor_store::VaporStore) -> Result<Loaded, Refused> {
    let loaded = load_any(store, db)?;
    if loaded.blocked {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!(
                "{}; remove one with `vapor connection rm --id <id>`",
                loaded.problems.join("; ")
            ),
        ));
    }
    Ok(loaded)
}

/// Loads and logs what was repaired, whatever the store holds.
fn load_any(store: &dyn SecretStore, db: &vapor_store::VaporStore) -> Result<Loaded, Refused> {
    let loaded = load(store, db, now_secs()).map_err(internal)?;
    log_repairs(&loaded);
    Ok(loaded)
}

/// How long checks of a connection wait after `failures` wrong values in a row.
fn wait_after(failures: u32) -> u64 {
    if failures < FREE_FAILURES {
        return 0;
    }
    let doublings = (failures - FREE_FAILURES).min(20);
    (FIRST_WAIT_SECS << doublings).min(MAX_WAIT_SECS)
}

/// Checks `typed` against the connection's value, counting a wrong one in the secret
/// store. While the count's wait runs, refuses without checking.
fn check_typed(
    store: &dyn SecretStore,
    conn: &Connection,
    typed: &SecretBytes,
    now: u64,
) -> Result<(), Refused> {
    let key = Lockout::key(&conn.id);
    let mut count = match store
        .get(&key)
        .map_err(|e| internal(format!("the secret store could not be read: {e}")))?
    {
        Some(item) => Lockout::from_item(&item).unwrap_or(Lockout {
            connection: conn.id.clone(),
            failures: FREE_FAILURES,
            last_failure_at: now,
        }),
        None => Lockout {
            connection: conn.id.clone(),
            ..Lockout::default()
        },
    };
    let until = count
        .last_failure_at
        .saturating_add(wait_after(count.failures));
    if count.failures >= FREE_FAILURES && now < until {
        let minutes = (until - now).div_ceil(60);
        return Err(refuse(
            StatusCode::TOO_MANY_REQUESTS,
            format!(
                "{} wrong values were typed for this connection; try again in {minutes} minute{}, or remove it and add it again",
                count.failures,
                if minutes == 1 { "" } else { "s" }
            ),
        ));
    }
    if conn.value.same_under(typed, &conn.fp_key) {
        if count.failures > 0 {
            store
                .delete(&key)
                .map_err(|e| internal(format!("the secret store could not be changed: {e}")))?;
        }
        return Ok(());
    }
    count.failures = count.failures.saturating_add(1);
    count.last_failure_at = now;
    put(store, &key, &count.to_item().map_err(internal)?)?;
    if count.failures >= FREE_FAILURES {
        eprintln!(
            "vapord: connections: {} wrong values for {}; its checks wait {} seconds",
            count.failures,
            conn.id,
            wait_after(count.failures)
        );
    }
    Err(refuse(
        StatusCode::FORBIDDEN,
        "the value typed is not this connection's value; changing a connection needs it",
    ))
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
        "daily_cap": s.daily_cap,
        "unsafe_get": s.unsafe_get,
        "fingerprint": conn.fingerprint(),
        "created_at": conn.created_at,
        "rotated_at": conn.rotated_at,
        "last_used_at": last_used,
    })
}

/// `GET /v2/connections/status`: whether connections are available and which store
/// holds them. Off, it opens nothing. Like every GET it needs no token: it tells only
/// which store this is, and opens the store the first time.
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

/// The request's connection, when the server recorded one.
type PeerInfo = Option<Extension<axum::extract::ConnectInfo<Peer>>>;

fn peer_of(info: PeerInfo) -> Option<Peer> {
    info.map(|Extension(axum::extract::ConnectInfo(peer))| peer)
}

async fn list(
    State(state): State<DaemonState>,
    writer: Option<Extension<Writer>>,
    Extension(rule): Extension<HostRule>,
    info: PeerInfo,
    bytes: Bytes,
) -> Response {
    handle(
        state,
        writer.map(|w| w.0),
        rule,
        peer_of(info),
        bytes,
        |store, db, bytes| {
            if !bytes.is_empty() {
                let _: EmptyBody = body(bytes)?;
            }
            let loaded = load_for(store, db)?;
            // Built from the items; only the time of last use is the table's own.
            let used = db.connection_rows().map_err(internal)?;
            let rows: Vec<_> = loaded
                .live
                .iter()
                .map(|conn| {
                    let mut row = conn.row();
                    row.last_used_at = used
                        .iter()
                        .find(|r| r.id == conn.id)
                        .and_then(|r| r.last_used_at);
                    row
                })
                .collect();
            Ok(json!({
                "connections": rows,
                "repaired": loaded.repaired,
                "retired_values": loaded.retired.len(),
                "problems": loaded.problems,
            }))
        },
    )
    .await
}

async fn show(
    State(state): State<DaemonState>,
    writer: Option<Extension<Writer>>,
    Extension(rule): Extension<HostRule>,
    info: PeerInfo,
    bytes: Bytes,
) -> Response {
    handle(
        state,
        writer.map(|w| w.0),
        rule,
        peer_of(info),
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
    /// Zero removes it.
    #[serde(default)]
    daily_cap: Option<u32>,
    #[serde(default)]
    unsafe_get: Option<Vec<String>>,
}

/// The body of a rotate: the new value and, to keep the connection's id, the current
/// value typed again.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RotateBody<'a> {
    name: String,
    /// The new value.
    #[serde(borrow)]
    value_b64: &'a str,
    #[serde(borrow, default)]
    current_b64: Option<&'a str>,
}

/// A connection named, or an item named by its id.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForgetBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    now: bool,
}

fn non_empty(text: Option<String>) -> Option<String> {
    text.filter(|t| !t.is_empty())
}

/// Applies `fields` over `settings`. `kind` names the auth scheme; its fields come
/// from `fields`, or stay as they were when `fields` leaves them out.
fn apply(settings: &mut Settings, kind: &str, f: ChangeBody<'_>) -> Result<(), Refused> {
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
    if let Some(cap) = f.daily_cap {
        settings.daily_cap = (cap != 0).then_some(cap);
    }
    if let Some(hosts) = f.unsafe_get {
        settings.unsafe_get = hosts;
    }
    Ok(())
}

async fn add(
    State(state): State<DaemonState>,
    writer: Option<Extension<Writer>>,
    Extension(rule): Extension<HostRule>,
    info: PeerInfo,
    bytes: Bytes,
) -> Response {
    handle(
        state,
        writer.map(|w| w.0),
        rule,
        peer_of(info),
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
                daily_cap: None,
                unsafe_get: Vec::new(),
            };
            apply(&mut settings, &kind, b)?;
            item::check_settings(&mut settings).map_err(bad)?;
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
    info: PeerInfo,
    bytes: Bytes,
) -> Response {
    handle(
        state,
        writer.map(|w| w.0),
        rule,
        peer_of(info),
        bytes,
        |store, db, bytes| {
            let b: ChangeBody<'_> = body(bytes)?;
            if b.kind.is_some() {
                return Err(bad(
                    "an edit keeps the kind; remove the connection and add it again to change it",
                ));
            }
            let typed = SecretBytes::from_base64(b.value_b64)
                .ok_or_else(|| bad("the value is not standard base64"))?;
            let loaded = load_for(store, db)?;
            let old = named(&loaded, &b.name)?;
            check_typed(store, old, &typed, now_secs())?;
            let mut settings = old.settings.clone();
            let kind = old.settings.auth.kind();
            apply(&mut settings, kind, b)?;
            item::check_settings(&mut settings).map_err(bad)?;
            let conn = Connection {
                id: old.id.clone(),
                name: old.name.clone(),
                settings,
                value: SecretBytes::copy_of(old.value.expose()),
                fp_key: SecretBytes::copy_of(old.fp_key.expose()),
                created_at: old.created_at,
                rotated_at: old.rotated_at,
            };
            put(store, &conn.id, &conn.to_item().map_err(internal)?)?;
            load_for(store, db)?;
            Ok(describe(&conn, db))
        },
    )
    .await
}

fn retired_item(conn: &Connection, now: u64) -> Result<SecretBytes, String> {
    Retired {
        connection: conn.id.clone(),
        name: conn.name.clone(),
        auth: conn.settings.auth.clone(),
        value: SecretBytes::copy_of(conn.value.expose()),
        retired_at: now,
    }
    .to_item()
}

/// Files the connection's value as a retired value of its id.
fn retire(store: &dyn SecretStore, conn: &Connection, now: u64) -> Result<(), Refused> {
    let key = item::mint_id(RETIRED_PREFIX, now_ms()).map_err(internal)?;
    put(store, &key, &retired_item(conn, now).map_err(internal)?)
}

/// Resolve committed rotations before inspecting or changing individual items. When
/// the store has no pending rotation the caller can use the same enumeration.
fn finish_rotations(store: &dyn SecretStore) -> std::io::Result<Vec<String>> {
    let keys = store.keys()?;
    let mut finished = false;
    for key in &keys {
        if let Some(old_id) = key.strip_prefix(ROTATION_PREFIX) {
            finish_rotation(store, key, old_id)?;
            finished = true;
        }
    }
    if finished { store.keys() } else { Ok(keys) }
}

/// Under the change lock, each write can be repeated after an interruption. Use the
/// replacement's minted suffix for the retired key, so replay cannot retire twice.
/// A grant naming the old ID never addresses the new value.
fn finish_rotation(store: &dyn SecretStore, key: &str, old_id: &str) -> std::io::Result<()> {
    use std::io::Error;
    let invalid = || Error::other("the protected rotation disagrees with the connection items");
    let pending = store.get(key)?.ok_or_else(invalid)?;
    let new = Connection::from_item(&pending).map_err(|_| invalid())?;
    new.check_read().map_err(|_| invalid())?;
    let now = new.rotated_at.ok_or_else(invalid)?;
    if new.id == old_id || !old_id.starts_with(LIVE_PREFIX) {
        return Err(invalid());
    }
    let installed = store.get(&new.id)?;
    if installed
        .as_ref()
        .is_some_and(|item| !item.same_as(&pending))
    {
        return Err(invalid());
    }
    if let Some(item) = store.get(old_id)? {
        let old = Connection::from_item(&item).map_err(|_| invalid())?;
        old.check_read().map_err(|_| invalid())?;
        if old.id != old_id || old.name != new.name {
            return Err(invalid());
        }
        let retired_key = format!("{RETIRED_PREFIX}{}", &new.id[LIVE_PREFIX.len()..]);
        let retired = retired_item(&old, now).map_err(Error::other)?;
        match store.get(&retired_key)? {
            Some(stored) if !stored.same_as(&retired) => return Err(invalid()),
            Some(_) => {}
            None => store.put(&retired_key, &retired)?,
        }
        if installed.is_none() {
            store.put(&new.id, &pending)?;
        }
        store.delete(old_id)?;
    } else if installed.is_none() {
        return Err(invalid());
    }
    store.delete(key)?;
    Ok(())
}

fn delete(store: &dyn SecretStore, key: &str) -> Result<bool, Refused> {
    store
        .delete(key)
        .map_err(|e| internal(format!("the secret store could not be changed: {e}")))
}

/// Replaces a connection's value. With the current value typed again, the connection
/// keeps its id. Without it, the connection gets a new id: nothing that named the old
/// id applies to a value whose sender did not show they held the old one. Either way
/// the old value is retired and the fingerprint key is new.
async fn rotate(
    State(state): State<DaemonState>,
    writer: Option<Extension<Writer>>,
    Extension(rule): Extension<HostRule>,
    info: PeerInfo,
    bytes: Bytes,
) -> Response {
    handle(
        state,
        writer.map(|w| w.0),
        rule,
        peer_of(info),
        bytes,
        |store, db, bytes| {
            let b: RotateBody<'_> = body(bytes)?;
            let value = decode_value(b.value_b64)?;
            let current = b
                .current_b64
                .map(|text| {
                    SecretBytes::from_base64(text)
                        .ok_or_else(|| bad("the current value is not standard base64"))
                })
                .transpose()?;
            let loaded = load_for(store, db)?;
            let old = named(&loaded, &b.name)?;
            let now = now_secs();
            if let Some(current) = &current {
                check_typed(store, old, current, now)?;
            }
            let keep_id = current.is_some();
            let id = if keep_id {
                old.id.clone()
            } else {
                item::mint_id(LIVE_PREFIX, now_ms()).map_err(internal)?
            };
            let conn = Connection {
                id,
                name: old.name.clone(),
                settings: old.settings.clone(),
                value,
                fp_key: Connection::new_fp_key().map_err(internal)?,
                created_at: if keep_id { old.created_at } else { now },
                rotated_at: Some(now),
            };
            let replacement = conn.to_item().map_err(internal)?;
            if keep_id {
                retire(store, old, now)?;
                put(store, &conn.id, &replacement)?;
            } else {
                // Committing this item makes the rotation recoverable. load_for finishes
                // it before publishing the new display row and clears the old lockout.
                put(store, &format!("{ROTATION_PREFIX}{}", old.id), &replacement)?;
            }
            load_for(store, db)?;
            let mut out = describe(&conn, db);
            out["id_kept"] = json!(keep_id);
            if !keep_id {
                out["replaced_id"] = json!(old.id);
                out["note"] = json!(
                    "rotated without the current value, so the connection has a new id; nothing that named the old id applies to it"
                );
            }
            Ok(out)
        },
    )
    .await
}

fn one_of(name: Option<String>, id: Option<String>) -> Result<Result<String, String>, Refused> {
    match (name, id) {
        (Some(name), None) => Ok(Ok(name)),
        (None, Some(id)) => Ok(Err(id)),
        _ => Err(bad("name the connection, or give one item's --id")),
    }
}

async fn remove(
    State(state): State<DaemonState>,
    writer: Option<Extension<Writer>>,
    Extension(rule): Extension<HostRule>,
    info: PeerInfo,
    bytes: Bytes,
) -> Response {
    handle(
        state,
        writer.map(|w| w.0),
        rule,
        peer_of(info),
        bytes,
        |store, db, bytes| {
            let b: RemoveBody = body(bytes)?;
            let now = now_secs();
            match one_of(b.name, b.id)? {
                Ok(name) => {
                    let loaded = load_for(store, db)?;
                    let old = named(&loaded, &name)?;
                    retire(store, old, now)?;
                    delete(store, &old.id)?;
                    delete(store, &Lockout::key(&old.id))?;
                    load_for(store, db)?;
                    Ok(json!({
                        "removed": old.name,
                        "id": old.id,
                        "retired_for_days": RETIRED_KEEP_SECS / 86_400,
                    }))
                }
                Err(id) => {
                    // By id, whatever else the store holds: the way out of a clash or
                    // of an item that cannot be used.
                    if !(id.starts_with(LIVE_PREFIX) || id.starts_with(RETIRED_PREFIX))
                        || !vapor_os::secrets::valid_key(&id)
                    {
                        return Err(bad(
                            "an --id is a connection's cn_ id or a retired value's rt_ id",
                        ));
                    }
                    // Removing by ID also works for unreadable items; finish an outstanding
                    // rotation before deciding what this ID names.
                    finish_rotations(store).map_err(|e| internal(e.to_string()))?;
                    let item = store
                        .get(&id)
                        .map_err(|e| internal(format!("the secret store could not be read: {e}")))?
                        .ok_or_else(|| {
                            refuse(StatusCode::NOT_FOUND, "no item by that id on this computer")
                        })?;
                    let readable = id.starts_with(LIVE_PREFIX)
                        && Connection::from_item(&item)
                            .ok()
                            .filter(|conn| conn.id == id)
                            .map(|conn| retire(store, &conn, now))
                            .transpose()?
                            .is_some();
                    delete(store, &id)?;
                    delete(store, &Lockout::key(&id))?;
                    load_any(store, db)?;
                    Ok(json!({
                        "removed_id": id,
                        "retired_for_days": readable.then_some(RETIRED_KEEP_SECS / 86_400),
                    }))
                }
            }
        },
    )
    .await
}

/// Drops retired values at once: those of the live connection with that name, or,
/// with none, every retired value filed under that name; or those of one id.
async fn forget(
    State(state): State<DaemonState>,
    writer: Option<Extension<Writer>>,
    Extension(rule): Extension<HostRule>,
    info: PeerInfo,
    bytes: Bytes,
) -> Response {
    handle(
        state,
        writer.map(|w| w.0),
        rule,
        peer_of(info),
        bytes,
        |store, db, bytes| {
            let b: ForgetBody = body(bytes)?;
            if !b.now {
                return Err(bad(
                    "forget drops retired values at once; say so with --now",
                ));
            }
            let which = one_of(b.name, b.id)?;
            let loaded = load_any(store, db)?;
            let matches: Box<dyn Fn(&Retired) -> bool> = match &which {
                Err(id) => {
                    let id = id.clone();
                    Box::new(move |r: &Retired| r.connection == id)
                }
                Ok(name) => match loaded.live.iter().find(|c| &c.name == name) {
                    Some(conn) => {
                        let id = conn.id.clone();
                        Box::new(move |r: &Retired| r.connection == id)
                    }
                    None => {
                        let name = name.clone();
                        Box::new(move |r: &Retired| r.name == name)
                    }
                },
            };
            let mut dropped = 0;
            for (key, old) in &loaded.retired {
                if matches(old) {
                    delete(store, key)?;
                    dropped += 1;
                }
            }
            let named = match which {
                Ok(name) => json!({ "forgotten": name }),
                Err(id) => json!({ "forgotten_id": id }),
            };
            let mut out = named;
            out["retired_values_dropped"] = json!(dropped);
            Ok(out)
        },
    )
    .await
}

#[cfg(test)]
mod tests;
