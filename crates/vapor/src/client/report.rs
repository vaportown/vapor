// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The wrapper's lifecycle reports to a daemon on this machine.
//!
//! A newer daemon takes them on `POST /v2/events/reports`, which it lists in
//! `GET /v2/meta` as the `reports` feature. The first report of a session goes with
//! the person's local token, read from the file the daemon writes beside its
//! database, and its answer holds the session's wrapper token, which this module
//! keeps in memory and sends with every later report. The token never reaches the
//! client process, a file, or a log line.
//!
//! An older daemon answers 404, and the reports go to `POST /v1/events/emit` as they
//! always have. When a newer daemon refuses the route for another reason, the
//! wrapper says so once, in a sentence of its own with the status code, and sends
//! that report through v1, where the log marks it `legacy` and triggers ignore it by
//! default. Nothing the daemon sends is ever written to the terminal.
//!
//! Each call waits through at most one timeout. A timed-out `/v2/meta` probe
//! pauses further probes for [`PROBE_PAUSE`]. One-off events get quick retries
//! on immediate failures such as a reset connection or HTTP 503. The session
//! sender schedules its own retries of the latest state.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use vapor_proto::PoolEvent;

use super::{CONNECT_TIMEOUT, DaemonEndpoint, IO_TIMEOUT, http_request_async_with_auth};

/// How long the wrapper sends reports through v1 after a `/v2/meta` probe timed out,
/// before it asks again.
const PROBE_PAUSE: Duration = Duration::from_secs(30);
/// How long the event types a daemon listed are trusted to decide that it does not know
/// a report's type. After that, such a report asks the daemon again first: it may have
/// been upgraded.
const TYPES_RECHECK: Duration = Duration::from_secs(60);

/// How many reasons the wrapper prints in one process, at most.
const MAX_TOLD: usize = 4;

/// The longest reason the wrapper prints.
const MAX_REASON: usize = 160;

/// Whether a failed request ran out its connect or answer timeout, as against one
/// that failed at once. The transport names every timeout it gives up on.
fn timed_out(err: &str) -> bool {
    err.contains("timeout") || err.contains("timed out")
}

/// `reason` as a terminal may show it: printable ASCII only, and at most
/// [`MAX_REASON`] characters. Reasons are the wrapper's own sentences, but one may
/// carry a path, and a raw terminal must never receive a control sequence.
fn printable(reason: &str) -> String {
    reason
        .chars()
        .map(|c| {
            if c == ' ' || c.is_ascii_graphic() {
                c
            } else {
                '?'
            }
        })
        .take(MAX_REASON)
        .collect()
}

/// Where the daemon writes the person's local token, under the home folder.
pub(crate) fn local_token_path(home: &Path) -> PathBuf {
    home.join(".local/share/vapor/local-token")
}

/// Reads a token file, trimmed; `None` when it is missing, unreadable, or empty.
pub(crate) fn read_token(path: &Path) -> Option<String> {
    vapor_os::private_file::profile::read_token(path)
        .ok()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
}

/// Primary environment variable holding the session credential.
pub(crate) const SESSION_TOKEN_ENV: &str = "VAPOR_SESSION_TOKEN";

/// Alias environment variable for clients whose shell policy filters `*TOKEN*`
/// names (such as Codex with `shell_environment_policy.ignore_default_excludes = false`).
pub(crate) const SESSION_CREDENTIAL_ENV: &str = "VAPOR_SESSION_CREDENTIAL";

/// Both environment variables that carry a session credential.
pub(crate) const SESSION_CREDENTIAL_ENVS: &[&str] = &[SESSION_TOKEN_ENV, SESSION_CREDENTIAL_ENV];

fn session_token_from(lookup: impl Fn(&str) -> Option<String>) -> Option<String> {
    SESSION_CREDENTIAL_ENVS.iter().find_map(|name| {
        lookup(name)
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
    })
}

/// The session token the wrapper of an enclosing session gave this process, if any.
pub(crate) fn session_token_from_env() -> Option<String> {
    session_token_from(|name| std::env::var(name).ok())
}

fn has_session_credential_in(present: impl Fn(&str) -> bool) -> bool {
    SESSION_CREDENTIAL_ENVS.iter().any(|name| present(name))
        || present(super::session_access::LINK_ENV)
}

/// Whether any session credential environment variable is present (even if empty).
pub(crate) fn has_session_credential_env() -> bool {
    has_session_credential_in(|name| std::env::var_os(name).is_some())
}

fn session_token_strict(
    lookup: impl Fn(&str) -> Option<String>,
    present: impl Fn(&str) -> bool,
) -> Result<Option<String>, String> {
    if let Some(token) = session_token_from(lookup) {
        return Ok(Some(token));
    }
    if has_session_credential_in(present) {
        return Err(
            "The session credential is empty or unavailable. Vapor cannot use the person's local token here."
                .into(),
        );
    }
    Ok(None)
}

/// Resolves the session credential for a local write. Returns `Ok(None)` only when
/// neither session credential variable is present; returns `Err` when either is
/// present but blank so callers never fall back to the person's local token.
pub(crate) fn session_token_from_env_strict() -> Result<Option<String>, String> {
    session_token_strict(
        |name| std::env::var(name).ok(),
        |name| std::env::var_os(name).is_some(),
    )
}

/// Whether the wrapper reports `event` on the report route.
pub(crate) fn reported(event: &PoolEvent) -> bool {
    matches!(
        event,
        PoolEvent::SessionStarted { .. }
            | PoolEvent::SessionEnded { .. }
            | PoolEvent::LimitHit { .. }
            | PoolEvent::SessionStatus { .. }
            | PoolEvent::SessionTitle { .. }
            | PoolEvent::ApprovalUpdated(_)
            | PoolEvent::HandoffCommitted(_)
            | PoolEvent::NativeSessionCopied(_)
            | PoolEvent::SwitchMissed(_)
            | PoolEvent::SwitchAttemptRejected(_)
            | PoolEvent::ScreenRedrawn(_)
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    /// Not asked yet, or the daemon could not be reached when it was.
    Unknown,
    Reports,
    /// The daemon predates the route.
    V1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The local token or the daemon's `--auth-token`: the person.
    Person,
    Wrapper,
}

struct State {
    route: Route,
    /// Only the wrapper that attempted the launch report can request its
    /// roles. Keep the report ID, never a copy of the event or its contents.
    enrollment: Option<Enrollment>,
    /// The wrapper token, and the session it was issued for.
    wrapper: Option<(String, String)>,
    session_input: bool,
    steering: bool,
    /// Reasons already given for sending a report through v1, at most [`MAX_TOLD`].
    told: Vec<String>,
    /// Until when a timed-out `/v2/meta` probe is not repeated.
    quiet_until: Option<tokio::time::Instant>,
    /// The event types the daemon's `/v2/meta` lists, when it lists them. A report of a
    /// type a daemon does not know is dropped: it would refuse it, and its v1 route too.
    types: Option<Vec<String>>,
    /// When `types` was read. `None` once the daemon may have restarted.
    types_at: Option<tokio::time::Instant>,
}

struct Enrollment {
    endpoint: DaemonEndpoint,
    session: String,
    report_id: String,
    offered: u64,
    candidate: u64,
    last_attempt: Option<tokio::time::Instant>,
}

impl Enrollment {
    // A start can miss the host. Any later person-authenticated report can
    // then get the first pair and lose its reply. Give those reports consecutive
    // suffixes so we retain all possible IDs without keeping a list or events.
    fn id(&self, n: u64) -> String {
        if n == 0 {
            self.report_id.clone()
        } else {
            format!("{}.{n:x}", self.report_id)
        }
    }

    fn reserve(&mut self) -> String {
        self.offered += 1;
        self.id(self.offered)
    }

    fn conflict(&mut self) {
        self.candidate = if self.candidate < self.offered {
            self.candidate + 1
        } else {
            0
        };
    }
}

impl State {
    fn wrapper_for(&self, session: &str) -> Option<String> {
        self.wrapper
            .as_ref()
            .filter(|(_, owner)| owner == session)
            .map(|(token, _)| token.clone())
    }
}

/// The roles a wrapper hands to the next copy of itself across `exec`: the wrapper and
/// session tokens with the session each was issued for, and the enrollment report ids.
/// `Debug` prints no token.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct ReportCarry {
    wrapper: Option<(String, String)>,
    session_token: Option<(String, String)>,
    enrollment: Option<(String, String, u64, u64)>,
}

impl Drop for ReportCarry {
    fn drop(&mut self) {
        for (token, _) in [self.wrapper.take(), self.session_token.take()]
            .into_iter()
            .flatten()
        {
            drop(vapor_os::secrets::Zeroizing::new(token));
        }
    }
}

impl std::fmt::Debug for ReportCarry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReportCarry")
    }
}

/// Where a report goes when the route is not served: through v1, unless the daemon was
/// already known not to list its type and only asked again in case it was upgraded. Such a
/// report is dropped, as before the asking.
fn v1_unless(type_unlisted: bool) -> Sent {
    if type_unlisted {
        Sent::Unsupported
    } else {
        Sent::UseV1
    }
}

/// The wrapper's side of the report route. One per client; clones share it.
pub(crate) struct Reports {
    state: tokio::sync::Mutex<State>,
    /// The local token file, or `None` when no home folder is known.
    token_file: Option<PathBuf>,
    /// This process runs inside a session that holds a session token, so it never
    /// sends the local token.
    in_session: bool,
    /// `VAPOR_AUTH_TOKEN`, for a daemon started with `--auth-token`. Never the cloud
    /// token, which the client may hold too.
    auth: Option<String>,
    prefix: String,
    next: AtomicU64,
    // Other wrapper requests can span a successful report that renewed its role.
    wrapper_generation: Arc<AtomicU64>,
    wrapper_changed: tokio::sync::Notify,
    /// One sender restores the session when the daemon forgets a known wrapper.
    pub(super) restarted: tokio::sync::Notify,
    /// The waits before retrying a report that failed at once.
    retries: Vec<Duration>,
    /// The session token issued with the wrapper token, and its session, for the
    /// clients this wrapper starts. Read without waiting, from the PTY thread.
    session_token: std::sync::Mutex<Option<(String, String)>>,
    connect_timeout: Duration,
    io_timeout: Duration,
    /// Where reasons are written: standard error, or a buffer in tests.
    out: std::sync::Mutex<Box<dyn std::io::Write + Send>>,
}

impl std::fmt::Debug for Reports {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the wrapper token.
        f.write_str("Reports")
    }
}

/// How a report went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Sent {
    /// The daemon acknowledged the report.
    Accepted,
    /// No acknowledgment arrived within this attempt's time budget.
    Retry,
    /// No daemon is configured or this daemon lacks the event type.
    Unsupported,
    /// Send it through `POST /v1/events/emit`.
    UseV1,
}

impl super::VaporClient {
    /// The daemon binds its socket or replaces its local file on each start.
    /// Only the directory entry is needed, even if reports use v1.
    pub(crate) fn daemon_marker(&self) -> Option<&Path> {
        match self.endpoint()? {
            #[cfg(unix)]
            DaemonEndpoint::Unix { path } => Some(path),
            DaemonEndpoint::Tcp { .. } if !self.reports.in_session => {
                self.reports.token_file.as_deref()
            }
            _ => None,
        }
    }
}

impl Reports {
    /// Reports for this process: the local token under `HOME`, and no local token at
    /// all when a session credential variable is set.
    pub(crate) fn from_env() -> Self {
        let home = vapor_os::paths::local_client_home();
        let auth = std::env::var(super::AUTH_TOKEN_ENV)
            .ok()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty());
        Self::new(
            home.as_deref().map(local_token_path),
            has_session_credential_env(),
            auth,
            vec![Duration::from_millis(250), Duration::from_secs(1)],
        )
    }

    pub(crate) fn new(
        token_file: Option<PathBuf>,
        in_session: bool,
        auth: Option<String>,
        retries: Vec<Duration>,
    ) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        Self {
            state: tokio::sync::Mutex::new(State {
                route: Route::Unknown,
                enrollment: None,
                wrapper: None,
                session_input: false,
                steering: false,
                told: Vec::new(),
                quiet_until: None,
                types: None,
                types_at: None,
            }),
            token_file,
            in_session,
            auth,
            prefix: format!("w{:x}-{nanos:x}", std::process::id()),
            next: AtomicU64::new(1),
            wrapper_generation: Arc::default(),
            wrapper_changed: tokio::sync::Notify::new(),
            restarted: tokio::sync::Notify::new(),
            retries,
            session_token: std::sync::Mutex::new(None),
            connect_timeout: CONNECT_TIMEOUT,
            io_timeout: IO_TIMEOUT,
            out: std::sync::Mutex::new(Box::new(std::io::stderr())),
        }
    }

    /// The same reports with shorter timeouts and output to `out`. For tests.
    #[cfg(test)]
    pub(crate) fn for_test(
        mut self,
        timeout: Duration,
        out: Box<dyn std::io::Write + Send>,
    ) -> Self {
        self.connect_timeout = timeout;
        self.io_timeout = timeout;
        self.out = std::sync::Mutex::new(out);
        self
    }

    /// The reasons given so far for sending a report through v1. For tests.
    #[cfg(test)]
    pub(crate) async fn told(&self) -> Vec<String> {
        self.state.lock().await.told.clone()
    }

    /// Whether the wrapper holds a wrapper token now. For tests.
    #[cfg(test)]
    pub(crate) async fn holds_wrapper_token(&self) -> bool {
        self.state.lock().await.wrapper.is_some()
    }

    /// The token of this wrapper, once the daemon gave it one.
    pub(super) async fn wrapper_token(&self) -> Option<String> {
        let state = self.state.lock().await;
        state.wrapper.as_ref().map(|(token, _)| token.clone())
    }

    pub(super) async fn steering(&self) -> bool {
        self.state.lock().await.steering
    }

    pub(super) async fn input_token(&self, session: &str) -> Option<String> {
        let state = self.state.lock().await;
        if !state.session_input || state.route != Route::Reports {
            return None;
        }
        state.wrapper_for(session)
    }

    pub(super) fn wrapper_generation(&self) -> u64 {
        self.wrapper_generation.load(Ordering::Acquire)
    }

    // An in-flight settings poll can outlive a new enrollment. The PTY
    // thread can check its generation without waiting on that poll.
    pub(super) fn wrapper_clock(&self) -> Arc<AtomicU64> {
        self.wrapper_generation.clone()
    }

    fn advance_wrapper_generation(&self) {
        self.wrapper_generation.fetch_add(1, Ordering::Release);
        self.wrapper_changed.notify_waiters();
    }

    pub(super) async fn wait_for_wrapper(&self, observed: u64, delay: Duration) {
        // Subscribe before checking the generation so a report that enrolled
        // this wrapper while the approval request was in flight also wakes it.
        let changed = self.wrapper_changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        if self.wrapper_generation() == observed {
            let _ = tokio::time::timeout(delay, changed).await;
        }
    }

    /// The roles this wrapper holds, for the copy of this program it hands its session
    /// to across `exec`. The copy is the same process, so the tokens stay in its memory.
    pub(super) fn carry(&self) -> ReportCarry {
        let state = self.state.blocking_lock();
        ReportCarry {
            wrapper: state.wrapper.clone(),
            session_token: self
                .session_token
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            enrollment: state.enrollment.as_ref().map(|attempt| {
                (
                    attempt.session.clone(),
                    attempt.report_id.clone(),
                    attempt.offered,
                    attempt.candidate,
                )
            }),
        }
    }

    /// Takes over the roles an earlier copy of this program in this process held. Call
    /// before the first report.
    pub(super) fn adopt(&self, mut carry: ReportCarry, ep: Option<&DaemonEndpoint>) {
        // Nothing else holds the state before this copy's first report.
        let Ok(mut state) = self.state.try_lock() else {
            return;
        };
        state.wrapper = carry.wrapper.take();
        state.enrollment = carry
            .enrollment
            .take()
            .zip(ep.filter(|ep| self.can_enroll(ep)))
            .map(
                |((session, report_id, offered, candidate), ep)| Enrollment {
                    endpoint: ep.clone(),
                    session,
                    report_id,
                    offered,
                    candidate,
                    last_attempt: None,
                },
            );
        *self.session_token.lock().unwrap_or_else(|e| e.into_inner()) = carry.session_token.take();
        drop(state);
        self.advance_wrapper_generation();
    }

    pub(super) async fn session_approval_token(&self, session: &str) -> Option<String> {
        self.state.lock().await.wrapper_for(session)
    }

    pub(super) fn can_enroll(&self, ep: &DaemonEndpoint) -> bool {
        !self.in_session
            && self.auth.is_none()
            && (DaemonEndpoint::parse(super::DEFAULT_DAEMON_URL).as_ref() == Ok(ep)
                || ep.url().starts_with("unix://"))
    }

    fn next_report_id(&self) -> String {
        format!(
            "{}-{}",
            self.prefix,
            self.next.fetch_add(1, Ordering::Relaxed)
        )
    }

    fn install_roles(&self, state: &mut State, session: &str, issued: &Value) {
        let Some(wrapper) = issued["wrapper_token"].as_str() else {
            return;
        };
        state.wrapper = Some((wrapper.to_owned(), session.to_owned()));
        *self.session_token.lock().unwrap_or_else(|e| e.into_inner()) = issued["session_token"]
            .as_str()
            .map(|token| (token.to_owned(), session.to_owned()));
        self.advance_wrapper_generation();
    }

    fn forget_roles(&self, state: &mut State, retrying: Option<&str>) {
        if state.wrapper.is_some() {
            // The approval watch can discover this while the client is idle.
            // Keep a wakeup even if the sender is finishing another report.
            self.restarted.notify_one();
        }
        if let Some((_, session)) = state.wrapper.take()
            && let Some(attempt) = &mut state.enrollment
            && attempt.session == session
        {
            // Start a fresh sequence only for a rejected, known pair. A
            // refusal of the person's request cannot discard uncertain IDs.
            attempt.report_id = retrying.map_or_else(|| self.next_report_id(), str::to_owned);
            attempt.offered = 0;
            attempt.candidate = 0;
        }
        *self.session_token.lock().unwrap_or_else(|e| e.into_inner()) = None;
        state.types_at = None;
        self.advance_wrapper_generation();
    }

    /// A watch can return a late 401 after a report replaced the pair.
    pub(super) async fn refused_wrapper(&self, session: &str, token: &str) {
        let mut state = self.state.lock().await;
        if state
            .wrapper
            .as_ref()
            .is_some_and(|(value, owner)| value == token && owner == session)
        {
            self.forget_roles(&mut state, None);
        }
    }

    /// The local watch, never a child request, drives idle enrollment. Use
    /// only the launch report's own origin, session and authentication policy.
    pub(super) async fn recover_roles(
        &self,
        ep: &DaemonEndpoint,
        session: &str,
        host: &str,
        instance: &str,
    ) -> bool {
        use vapor_proto::session_approval::{ReportEnrollment, ReportRole};
        let mut state = self.state.lock().await;
        let Some(attempt) = &state.enrollment else {
            return false;
        };
        if state.wrapper.is_some()
            || attempt.session != session
            || &attempt.endpoint != ep
            || attempt
                .last_attempt
                .is_some_and(|time| time.elapsed() < Duration::from_secs(1))
        {
            return false;
        }
        let Ok((token, Kind::Person)) = self.token(&state, session) else {
            return false;
        };
        let Some(birth) = vapor_os::peer::process_birth(std::process::id()) else {
            return false;
        };
        let req = ReportEnrollment {
            session_id: session.to_owned(),
            report_id: attempt.id(attempt.candidate),
            host_id: host.to_owned(),
            instance: instance.to_owned(),
            birth,
        };
        let Ok(body) = serde_json::to_vec(&req) else {
            return false;
        };
        // A rejected pair advances the generation and wakes the watcher.
        // Even a host that rejects every pair cannot make it spin.
        if let Some(attempt) = &mut state.enrollment {
            attempt.last_attempt = Some(tokio::time::Instant::now());
        }
        let timeout = Duration::from_millis(500);
        let Ok(answer) = http_request_async_with_auth(
            ep,
            "POST",
            "/v2/events/reports/enroll",
            Some(&body),
            Some(&token),
            timeout,
            timeout,
        )
        .await
        else {
            return false;
        };
        // Only an explicit conflict rules out this report. A lost enrollment
        // reply can be retried with the same ID. Retain the one-second limit.
        if answer.status == 409
            && let Some(attempt) = &mut state.enrollment
        {
            attempt.conflict();
        }
        if answer.status != 200 || answer.body.len() > 1024 {
            return false;
        }
        let Ok(issued) = serde_json::from_slice::<Value>(&answer.body) else {
            return false;
        };
        if issued["session_token"]
            .as_str()
            .and_then(|v| ReportRole::Session.parts(v))
            .is_none()
            || issued["wrapper_token"]
                .as_str()
                .and_then(|v| ReportRole::Wrapper.parts(v))
                .is_none()
        {
            return false;
        }
        self.install_roles(&mut state, session, &issued);
        state.wrapper.is_some()
    }

    /// The session token the daemon issued for `session`, once a report brought it.
    pub(crate) fn session_token_for(&self, session: &str) -> Option<String> {
        self.session_token
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|(_, s)| s == session)
            .map(|(token, _)| token.clone())
    }

    /// The token for one report: `VAPOR_AUTH_TOKEN` when set (`--auth-token` daemons
    /// take nothing else), else the session's wrapper token, else the local token
    /// from its file.
    fn token(&self, state: &State, session: &str) -> Result<(String, Kind), String> {
        if self.in_session {
            return Err(
                "a session credential is set (VAPOR_SESSION_TOKEN, VAPOR_SESSION_CREDENTIAL, or VAPOR_SESSION_LINK_CREDENTIAL) and cannot report a session"
                    .into(),
            );
        }
        if let Some(auth) = &self.auth {
            return Ok((auth.clone(), Kind::Person));
        }
        if let Some((token, owner)) = &state.wrapper
            && owner == session
        {
            return Ok((token.clone(), Kind::Wrapper));
        }
        let file = self
            .token_file
            .as_deref()
            .ok_or("no home folder is set, so the daemon's local token cannot be read")?;
        read_token(file)
            .map(|token| (token, Kind::Person))
            .ok_or_else(|| {
                format!(
                    "the daemon's local token could not be read at {}",
                    file.display()
                )
            })
    }

    #[cfg(test)]
    pub(super) async fn send(&self, ep: &DaemonEndpoint, event: &PoolEvent) -> Sent {
        self.send_progress(ep, event, None).await
    }

    pub(super) async fn send_progress(
        &self,
        ep: &DaemonEndpoint,
        event: &PoolEvent,
        progress: Option<&vapor_proto::LimitProgress>,
    ) -> Sent {
        self.send_with_id(ep, event, &mut None, &self.retries, progress)
            .await
    }

    /// A lost reply can follow a successful write. Keep the ID the daemon saw
    /// so a later attempt can finish that write without applying it twice.
    pub(super) async fn send_with_id(
        &self,
        ep: &DaemonEndpoint,
        event: &PoolEvent,
        retry_id: &mut Option<String>,
        retries: &[Duration],
        progress: Option<&vapor_proto::LimitProgress>,
    ) -> Sent {
        if !reported(event) {
            return Sent::UseV1;
        }
        let Some(session) = vapor_events::map::wrapper_session(event) else {
            return Sent::UseV1;
        };
        let Some(event_type) = vapor_events::map::from_pool_event(event, None)
            .first()
            .map(|draft| draft.event_type)
        else {
            return Sent::UseV1;
        };
        let mut state = self.state.lock().await;
        let mut id = retry_id.clone().unwrap_or_else(|| self.next_report_id());
        // Reserve the ID even if the metadata probe loses its reply. The
        // watcher independently requires an offer from the original host.
        if retry_id.is_none() && matches!(event, PoolEvent::SessionStarted { .. }) {
            state.enrollment = self.can_enroll(ep).then(|| Enrollment {
                endpoint: ep.clone(),
                session: session.to_owned(),
                report_id: id.clone(),
                offered: 0,
                candidate: 0,
                last_attempt: None,
            });
        } else if matches!(event, PoolEvent::SessionEnded { .. }) {
            state.enrollment = None;
        }
        let mut rechecked = false;
        loop {
            if state.route == Route::Unknown {
                // A probe timed out a moment ago: the daemon hangs, and asking again would
                // cost this report a second timeout before v1's own.
                if state
                    .quiet_until
                    .is_some_and(|until| tokio::time::Instant::now() < until)
                {
                    return v1_unless(rechecked);
                }
                state.route = match http_request_async_with_auth(
                    ep,
                    "GET",
                    "/v2/meta",
                    None,
                    self.auth.as_deref(),
                    self.connect_timeout,
                    self.io_timeout,
                )
                .await
                {
                    Ok(answer) if answer.status == 200 => {
                        let meta =
                            serde_json::from_slice::<Value>(&answer.body).unwrap_or(Value::Null);
                        let serves = meta["features"].as_array().is_some_and(|features| {
                            features
                                .iter()
                                .any(|f| f["name"] == vapor_events::REPORTS_FEATURE)
                        });
                        let supports = |name: &str| {
                            meta["features"]
                                .as_array()
                                .is_some_and(|f| f.iter().any(|entry| entry["name"] == name))
                        };
                        state.session_input = supports(vapor_proto::session_input::FEATURE);
                        state.steering = supports(vapor_proto::session_input::STEER_FEATURE);
                        state.types = meta["event_types"].as_array().map(|types| {
                            types
                                .iter()
                                .filter_map(|t| t["name"].as_str().map(str::to_owned))
                                .collect()
                        });
                        state.types_at = Some(tokio::time::Instant::now());
                        if serves { Route::Reports } else { Route::V1 }
                    }
                    // An older daemon: everything goes through v1, as it always has.
                    Ok(answer) if answer.status == 404 => Route::V1,
                    Ok(answer) => {
                        self.tell(
                            &mut state,
                            format!("the daemon answered {} for /v2/meta", answer.status),
                        );
                        Route::V1
                    }
                    // A second request would cost another timeout. Later reports
                    // go through v1 for a while without probing first.
                    Err(err) if timed_out(&err.to_string()) => {
                        state.quiet_until = Some(tokio::time::Instant::now() + PROBE_PAUSE);
                        return Sent::Retry;
                    }
                    // Not reachable now: v1 fails the same way at once, and the next report
                    // asks again.
                    Err(_) => return v1_unless(rechecked),
                };
            }
            if state.route == Route::V1 {
                return v1_unless(rechecked);
            }
            // A daemon from before this event's type was added refuses the report, and its v1
            // route cannot read the event either. A list read a while ago, or before the
            // daemon restarted, is read again first: the daemon may have been upgraded.
            if state
                .types
                .as_ref()
                .is_some_and(|types| !types.iter().any(|t| t == event_type))
            {
                let stale = state
                    .types_at
                    .is_none_or(|at| at.elapsed() >= TYPES_RECHECK);
                if stale && !rechecked {
                    rechecked = true;
                    state.route = Route::Unknown;
                    continue;
                }
                return Sent::Unsupported;
            }
            break;
        }
        let mut body = None;
        let mut refused = false;
        let mut retries = retries.iter();
        loop {
            let (token, kind) = match self.token(&state, session) {
                Ok(found) => found,
                Err(reason) => {
                    self.tell(&mut state, reason);
                    return Sent::UseV1;
                }
            };
            let body = body.get_or_insert_with(|| {
                if retry_id.is_none()
                    && kind == Kind::Person
                    && let Some(attempt) = &mut state.enrollment
                    && attempt.session == session
                    && &attempt.endpoint == ep
                    && attempt.report_id != id
                {
                    id = attempt.reserve();
                }
                *retry_id = Some(id.clone());
                let mut report = json!({ "id": id, "type": event_type, "event": event });
                // Older daemons ignore extra fields inside a lifecycle event.
                if let Some(progress) = progress {
                    report["event"]["limit_progress"] = json!(progress);
                }
                report.to_string()
            });
            let answer = http_request_async_with_auth(
                ep,
                "POST",
                "/v2/events/reports",
                Some(body.as_bytes()),
                Some(&token),
                self.connect_timeout,
                self.io_timeout,
            )
            .await;
            match answer {
                Ok(answer) if answer.status == 200 => {
                    let issued = (kind == Kind::Person)
                        .then(|| serde_json::from_slice::<Value>(&answer.body).ok())
                        .flatten();
                    if let Some(issued) = issued {
                        self.install_roles(&mut state, session, &issued);
                    }
                    return Sent::Accepted;
                }
                // The daemon was replaced by one that predates the route.
                Ok(answer) if answer.status == 404 => {
                    state.route = Route::V1;
                    self.tell(&mut state, "the daemon answered 404 for a report".into());
                    return Sent::UseV1;
                }
                // The daemon restarted and forgot the wrapper token, or wrote a new
                // local token: present the local token, read again, once.
                Ok(answer) if answer.status == 401 && !refused => {
                    refused = true;
                    self.forget_roles(&mut state, Some(&id));
                }
                // The daemon's own words are never printed: a listener on its port
                // could send anything.
                Ok(answer) if answer.status < 500 => {
                    self.tell(
                        &mut state,
                        format!("the daemon answered {} for a report", answer.status),
                    );
                    return Sent::UseV1;
                }
                // Keep the same report on v2. Sending it through v1 after
                // an uncertain result could record it twice.
                Ok(answer) if answer.status == 503 => match retries.next() {
                    Some(wait) => tokio::time::sleep(*wait).await,
                    None => return Sent::Retry,
                },
                Err(err) if !timed_out(&err.to_string()) => match retries.next() {
                    Some(wait) => tokio::time::sleep(*wait).await,
                    None => return Sent::Retry,
                },
                // A timeout, or another failure of the daemon's: not repeated, so a
                // hanging daemon costs one timeout per report, as v1 emit does.
                _ => return Sent::Retry,
            }
        }
    }

    /// Says once why reports go through v1, on standard error, as the wrapper's other
    /// warnings during a session do; it has no log of its own. The terminal is in raw
    /// mode during a session, so the line ends with a carriage return too. Reasons
    /// are the wrapper's own sentences, made printable, and at most [`MAX_TOLD`] are
    /// printed in one process.
    fn tell(&self, state: &mut State, reason: String) {
        let reason = printable(&reason);
        if state.told.len() >= MAX_TOLD || state.told.contains(&reason) {
            return;
        }
        let mut out = self.out.lock().unwrap_or_else(|e| e.into_inner());
        let _ = write!(
            out,
            "vapor: this session reports through the older event route, which triggers ignore: {reason}\r\n"
        );
        let _ = out.flush();
        state.told.push(reason);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use vapor_proto::{AccountId, ProviderKind, SessionId};

    #[tokio::test(start_paused = true)]
    async fn wrapper_enrollment_wakes_a_pending_approval_retry_without_waiting_for_the_timer() {
        let reports = Reports::new(None, false, None, vec![]);
        let generation = reports.wrapper_generation();
        let delay = Duration::from_secs(1);
        let started = tokio::time::Instant::now();
        let wait = reports.wait_for_wrapper(generation, delay);
        tokio::pin!(wait);
        tokio::select! {
            biased;
            _ = &mut wait => panic!("retry ran before enrollment"),
            _ = std::future::ready(()) => {}
        }
        reports.advance_wrapper_generation();
        wait.await;
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn approval_retry_detects_an_enrollment_before_polling_and_retains_the_backoff() {
        let reports = Reports::new(None, false, None, vec![]);
        let old = reports.wrapper_generation();
        let delay = Duration::from_secs(1);
        let started = tokio::time::Instant::now();
        reports.advance_wrapper_generation();
        reports.wait_for_wrapper(old, delay).await;
        assert_eq!(started.elapsed(), Duration::ZERO);
        reports
            .wait_for_wrapper(reports.wrapper_generation(), delay)
            .await;
        assert!(started.elapsed() >= delay);
    }

    /// One request the mock daemon received: its first line, bearer token, and body.
    #[derive(Debug, Clone)]
    struct Seen {
        line: String,
        bearer: Option<String>,
        body: Value,
    }

    type Handler = dyn Fn(&Seen) -> (u16, Value) + Send + Sync;

    /// A daemon on loopback that answers each request with `handler` and keeps what
    /// it received.
    async fn mock(handler: Arc<Handler>) -> (DaemonEndpoint, Arc<Mutex<Vec<Seen>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let (head, body) = loop {
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    raw.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let length = head
                            .lines()
                            .find_map(|l| l.strip_prefix("Content-Length: "))
                            .and_then(|l| l.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if body.len() >= length || n == 0 {
                            break (head.to_owned(), body.to_owned());
                        }
                    } else if n == 0 {
                        break (text, String::new());
                    }
                };
                let request = Seen {
                    line: head.lines().next().unwrap_or_default().to_owned(),
                    bearer: head
                        .lines()
                        .find_map(|l| l.strip_prefix("Authorization: Bearer "))
                        .map(str::to_owned),
                    body: serde_json::from_str(&body).unwrap_or(Value::Null),
                };
                let (status, answer) = handler(&request);
                log.lock().unwrap().push(request);
                match status {
                    // Never answer, as a hanging daemon does.
                    0 => {
                        tokio::spawn(async move {
                            let _held = sock;
                            std::future::pending::<()>().await;
                        });
                        continue;
                    }
                    // Close without an answer, at once.
                    1 => continue,
                    _ => {}
                }
                let answer = answer.to_string();
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
                let _ = sock.write_all(response.as_bytes()).await;
            }
        });
        let ep = DaemonEndpoint::parse(&format!("http://{addr}")).unwrap();
        (ep, seen)
    }

    // [work.request] An older daemon rejects an unfamiliar field before
    // it can save any item. Keep both the condition and the same scope.
    #[tokio::test]
    async fn a_followup_can_reach_a_daemon_without_source_ids() {
        for status in [204, 401, 403, 409, 422, 500] {
            let (ep, seen) = mock(Arc::new(move |req| {
                (
                    if req.body.get("source").is_some() {
                        status
                    } else {
                        204
                    },
                    Value::Null,
                )
            }))
            .await;
            let mut answer = vapor_core::obligations::extract(
                "Plan the release.",
                "Next steps:\n- Deploy only after approval.",
            )
            .unwrap();
            answer.source = Some([7; 16]);
            let result = super::super::post_followups(&ep, "wrapper", &answer)
                .await
                .unwrap();
            assert_eq!(result.status, if status == 422 { 204 } else { status });
            let log = seen.lock().unwrap();
            assert_eq!(log.len(), if status == 422 { 2 } else { 1 });
            assert!(log[0].body.get("source").is_some());
            for request in log.iter() {
                assert_eq!(request.bearer.as_deref(), Some("wrapper"));
                assert_eq!(request.body["items"], serde_json::json!(answer.items));
            }
            if status == 422 {
                assert!(log[1].body.get("source").is_none());
            }
        }
    }

    #[must_use]
    struct TokenFile {
        _dir: tempfile::TempDir,
        path: PathBuf,
    }

    impl TokenFile {
        fn path(&self) -> PathBuf {
            self.path.clone()
        }
    }

    impl AsRef<std::path::Path> for TokenFile {
        fn as_ref(&self) -> &std::path::Path {
            &self.path
        }
    }

    fn token_file(label: &str, token: &str) -> TokenFile {
        let dir = tempfile::Builder::new()
            .prefix(&format!("vapor-report-{label}-"))
            .tempdir()
            .unwrap();
        let path = dir.path().join("local-token");
        std::fs::write(&path, format!("{token}\n")).unwrap();
        TokenFile { _dir: dir, path }
    }

    fn started(session: &str) -> PoolEvent {
        PoolEvent::SessionStarted {
            session_id: SessionId(session.into()),
            account_id: AccountId("claude:a".into()),
            provider: ProviderKind::Claude,
            cwd: "/w".into(),
            started_at_secs: 1,
        }
    }

    fn ended(session: &str) -> PoolEvent {
        PoolEvent::SessionEnded {
            session_id: SessionId(session.into()),
            account_id: AccountId("claude:a".into()),
            provider: ProviderKind::Claude,
            cwd: "/w".into(),
            exit_code: 0,
            transcript_path: None,
            duration_secs: 2,
        }
    }

    fn meta(seen: &Seen) -> Option<(u16, Value)> {
        (seen.line.starts_with("GET /v2/meta ")).then(|| {
            (
                200,
                json!({"features": [{"name": "events"}, {"name": "reports"}]}),
            )
        })
    }

    fn lines(seen: &Arc<Mutex<Vec<Seen>>>) -> Vec<(String, Option<String>)> {
        seen.lock()
            .unwrap()
            .iter()
            .map(|s| {
                let path = s
                    .line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                (path, s.bearer.clone())
            })
            .collect()
    }

    // The first report goes with the local token and its answer's wrapper token goes
    // with every later one; the local token is not sent again, and nothing goes to
    // v1. Off this machine, or inside a session, the local token is never read.
    #[tokio::test]
    async fn the_local_token_goes_once_then_the_wrapper_token_and_only_to_this_machine() {
        let (ep, seen) = mock(Arc::new(|seen: &Seen| {
            meta(seen).unwrap_or_else(|| match seen.bearer.as_deref() {
                Some("local-secret") => {
                    (200, json!({"wrapper_token": "w-1", "session_token": "s-1"}))
                }
                Some("w-1") => (200, json!({})),
                _ => (401, json!({"error": "no"})),
            })
        }))
        .await;
        let once = token_file("once", "local-secret");
        let reports = Reports::new(Some(once.path()), false, None, vec![]);
        assert_eq!(reports.send(&ep, &started("s1")).await, Sent::Accepted);
        assert!(reports.holds_wrapper_token().await);
        assert_eq!(reports.session_token_for("s1").as_deref(), Some("s-1"));
        assert_eq!(reports.session_token_for("s2"), None);
        assert_eq!(reports.send(&ep, &ended("s1")).await, Sent::Accepted);
        assert_eq!(
            lines(&seen),
            vec![
                ("/v2/meta".into(), None),
                ("/v2/events/reports".into(), Some("local-secret".into())),
                ("/v2/events/reports".into(), Some("w-1".into())),
            ]
        );
        let bodies: Vec<Value> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.body.clone())
            .collect();
        assert_eq!(bodies[1]["type"], "session.started");
        assert_eq!(bodies[2]["type"], "session.ended");
        assert_eq!(
            bodies[2]["event"]["type"], "session_ended",
            "the v1 event, as v1 emit takes it"
        );
        assert_ne!(bodies[1]["id"], bodies[2]["id"]);
        // A report for another session does not borrow this session's wrapper token.
        assert_eq!(reports.send(&ep, &ended("s2")).await, Sent::Accepted);
        assert_eq!(lines(&seen)[3].1.as_deref(), Some("local-secret"));

        // The client's own bearer token, which may be the cloud token, is not what a
        // report sends: the client reports with the local token.
        let cloud = token_file("cloud", "local-secret");
        let client = super::super::VaporClient {
            spare_task: None,
            endpoint: Some(ep.clone()),
            fallback: None,
            bearer_token: Some("cloud-token".into()),
            reports: Arc::new(Reports::new(Some(cloud.path()), false, None, vec![])),
        };
        assert_eq!(client.daemon_marker(), Some(cloud.as_ref()));
        let before = seen.lock().unwrap().len();
        client.emit_event(&started("s3")).await.unwrap();
        assert_eq!(
            lines(&seen)[before..].to_vec(),
            vec![
                ("/v2/meta".into(), None),
                ("/v2/events/reports".into(), Some("local-secret".into())),
            ]
        );

        // A process inside a session reports through v1 and never reads or sends the
        // local token.
        let inside_token = token_file("inside", "local-secret");
        let inside = Reports::new(Some(inside_token.path()), true, None, vec![]);
        let before = seen.lock().unwrap().len();
        assert_eq!(inside.send(&ep, &ended("s1")).await, Sent::UseV1);
        assert!(inside.told().await[0].contains("VAPOR_SESSION_TOKEN"));
        assert!(
            seen.lock().unwrap()[before..]
                .iter()
                .all(|s| s.bearer.as_deref() != Some("local-secret"))
        );
    }

    #[test]
    fn enrollment_requires_a_local_wrapper_without_a_configured_bearer() {
        for (url, allowed) in [
            (super::super::DEFAULT_DAEMON_URL, true),
            ("unix:///host.sock", true),
            ("http://127.0.0.1:8000", false),
        ] {
            let ep = match DaemonEndpoint::parse(url) {
                Err(_) if url.starts_with("unix:") => continue,
                result => result.unwrap(),
            };
            let normal = Reports::new(None, false, None, vec![]);
            let nested = Reports::new(None, true, None, vec![]);
            let configured = Reports::new(None, false, Some("fixture".to_owned()), vec![]);
            assert_eq!(normal.can_enroll(&ep), allowed);
            assert!(!nested.can_enroll(&ep) && !configured.can_enroll(&ep));
        }
    }

    #[tokio::test]
    async fn a_later_report_can_own_the_lost_enrollment_reply() {
        let file = token_file("lost", "");
        let reports = Reports::new(Some(file.path()), false, None, vec![])
            .for_test(Duration::from_secs(2), Box::new(Screen::default()));
        let Ok(local) = DaemonEndpoint::parse("unix:///unavailable.sock") else {
            return;
        };
        reports.state.lock().await.route = Route::Reports;
        assert_eq!(reports.send(&local, &started("s1")).await, Sent::UseV1);
        assert!(!reports.holds_wrapper_token().await);

        // A never arrived. B is applied but loses its answer. C receives a
        // normal acknowledgment without the pair, which belongs only to B.
        let issued = Mutex::new(None::<Value>);
        let (ep, seen) = mock(Arc::new(move |r: &Seen| {
            let mut owner = issued.lock().unwrap();
            if r.line.starts_with("POST /v2/events/reports ") {
                return if owner.is_none() {
                    *owner = Some(r.body["id"].clone());
                    (1, json!({}))
                } else {
                    (200, json!({}))
                };
            }
            if r.line.starts_with("POST /v2/events/reports/enroll ")
                && owner.as_ref() == Some(&r.body["report_id"])
            {
                return (200, json!({
                    "wrapper_token": format!("vapor-wrapper-{}.{}", "1".repeat(16), "a".repeat(64)),
                    "session_token": format!("vapor-session-{}.{}", "2".repeat(16), "b".repeat(64)),
                }));
            }
            (409, json!({}))
        })).await;
        // Redirect only this fixture's reserved enrollment to the mock.
        reports
            .state
            .lock()
            .await
            .enrollment
            .as_mut()
            .unwrap()
            .endpoint = ep.clone();
        std::fs::write(file.path(), "fixture").unwrap();
        let activity = PoolEvent::SessionStatus {
            session_id: SessionId("s1".into()),
            activity: vapor_proto::SessionActivity::Working,
            attention: None,
            detail: None,
        };
        assert_eq!(reports.send(&ep, &activity).await, Sent::Retry);
        assert_eq!(reports.send(&ep, &activity).await, Sent::Accepted);
        for _ in 0..3 {
            reports
                .state
                .lock()
                .await
                .enrollment
                .as_mut()
                .unwrap()
                .last_attempt = None;
            if reports.recover_roles(&ep, "s1", "host", "instance").await {
                break;
            }
        }
        assert!(reports.session_token_for("s1").is_some());
        assert!(reports.holds_wrapper_token().await);
        let log = seen.lock().unwrap();
        assert_eq!(
            log.iter().filter(|r| r.body.get("event").is_some()).count(),
            2
        );
        assert_ne!(log[0].body["id"], log[1].body["id"]);
        assert_eq!(log.last().unwrap().body["report_id"], log[0].body["id"]);
    }

    #[tokio::test]
    async fn a_later_attempt_keeps_the_report_id_until_the_daemon_acknowledges_it() {
        let answers = Mutex::new([503, 500, 1, 200, 200, 503, 200].into_iter());
        let (ep, seen) = mock(Arc::new(move |request: &Seen| {
            meta(request).unwrap_or_else(|| {
                assert!(request.line.starts_with("POST /v2/events/reports "));
                (answers.lock().unwrap().next().unwrap(), json!({}))
            })
        }))
        .await;
        let file = token_file("retry", "fixture");
        let client = super::super::VaporClient {
            spare_task: None,
            endpoint: Some(ep),
            fallback: None,
            bearer_token: None,
            reports: Arc::new(Reports::new(
                Some(file.path()),
                false,
                None,
                vec![Duration::ZERO],
            )),
        };
        let status = PoolEvent::SessionStatus {
            session_id: SessionId("s1".into()),
            activity: vapor_proto::SessionActivity::Idle,
            attention: None,
            detail: None,
        };
        let mut id = None;
        // Even with quick retries enabled, give the sender a chance to
        // replace an obsolete status after each failure.
        for expected in [Sent::Retry, Sent::Retry, Sent::Retry, Sent::Accepted] {
            assert_eq!(
                client.report_event(&status, &mut id).await.unwrap(),
                expected
            );
        }
        assert_eq!(
            client.report_event(&status, &mut None).await.unwrap(),
            Sent::Accepted
        );
        // A one-off event has no sender waiting to retry it.
        client.emit_event(&started("s2")).await.unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 8);
        assert!(seen[1].body["id"].is_string());
        assert!(seen[2..=4].iter().all(|r| r.body == seen[1].body));
        assert_ne!(seen[5].body["id"], seen[1].body["id"]);
        assert_eq!(seen[6].body, seen[7].body);
    }

    #[tokio::test]
    async fn a_legacy_daemon_must_answer_before_a_report_counts() {
        let answers = Mutex::new([404, 1, 503, 204].into_iter());
        let (ep, seen) = mock(Arc::new(move |_: &Seen| {
            (answers.lock().unwrap().next().unwrap(), json!({}))
        }))
        .await;
        let client = super::super::VaporClient {
            spare_task: None,
            endpoint: Some(ep),
            fallback: None,
            bearer_token: None,
            reports: Arc::new(Reports::new(None, false, None, vec![])),
        };
        let mut id = None;
        let event = ended("s1");
        assert_eq!(
            client.report_event(&event, &mut id).await.unwrap(),
            Sent::Retry
        );
        assert!(client.report_event(&event, &mut id).await.is_err());
        assert_eq!(
            client.report_event(&event, &mut id).await.unwrap(),
            Sent::Accepted
        );
        assert!(
            seen.lock().unwrap()[1..]
                .iter()
                .all(|r| r.line.starts_with("POST /v1/events/emit "))
        );
    }

    // An older daemon gets v1, silently. A daemon that restarted refuses the wrapper
    // token: the same report goes again with the local token, read afresh. A report
    // the daemon did not answer goes again with the same id. A refusal sends that
    // report through v1 and says why.
    #[tokio::test]
    async fn older_and_restarted_daemons_and_lost_answers() {
        use futures_util::FutureExt;
        let (old, _) = mock(Arc::new(|_: &Seen| (404, json!({})))).await;
        let reports = Reports::new(None, false, None, vec![]);
        assert_eq!(reports.send(&old, &started("s1")).await, Sent::UseV1);
        assert!(reports.told().await.is_empty());

        let file = token_file("restart", "local-1");
        let unstable = Arc::new(Mutex::new(1));
        let fail = Arc::clone(&unstable);
        let (ep, seen) = mock(Arc::new(move |seen: &Seen| {
            if let Some(answer) = meta(seen) {
                return answer;
            }
            if seen.body["type"] == "session.titled" && seen.bearer.as_deref() == Some("local-2") {
                // One lost answer, then the daemon applies it.
                let mut left = fail.lock().unwrap();
                if *left > 0 {
                    *left -= 1;
                    return (503, json!({"error": "busy"}));
                }
            }
            if seen.body["type"] == "session.activity.changed" {
                return (503, json!({"error": "the store is busy"}));
            }
            if seen.body["type"] == "harness.limit.reached" {
                return (
                    403,
                    json!({"error": "a wrapper token reports only its own session"}),
                );
            }
            match seen.bearer.as_deref() {
                Some("local-1") => (200, json!({"wrapper_token": "w-1", "session_token":"s-1"})),
                Some("local-2") => (200, json!({"wrapper_token": "w-2"})),
                Some("w-2") => (200, json!({})),
                _ => (401, json!({"error": "unknown token"})),
            }
        }))
        .await;
        let reports = Reports::new(Some(file.path()), false, None, vec![Duration::ZERO]);
        assert_eq!(reports.send(&ep, &started("s1")).await, Sent::Accepted);
        let first_role = reports.wrapper_generation();
        assert!(reports.restarted.notified().now_or_never().is_none());
        assert!(reports.session_token_for("s1").is_some());
        // The daemon restarts: it forgets w-1 and writes a new local token.
        std::fs::write(&file, "local-2").unwrap();
        let titled = PoolEvent::SessionTitle {
            session_id: SessionId("s1".into()),
            title: "t".into(),
        };
        assert_eq!(reports.send(&ep, &titled).await, Sent::Accepted);
        assert_ne!(reports.wrapper_generation(), first_role);
        assert!(reports.restarted.notified().now_or_never().is_some());
        // The old long poll can finish after this replacement. It cannot
        // invalidate either the replacement or a different session's pair.
        let renewed = reports.wrapper_generation();
        reports.refused_wrapper("s1", "w-1").await;
        reports.refused_wrapper("s2", "w-2").await;
        assert_eq!(reports.wrapper_generation(), renewed);
        assert!(reports.restarted.notified().now_or_never().is_none());
        assert!(reports.holds_wrapper_token().await);
        // A replacement that did not issue a session role cannot reuse the old one.
        assert!(reports.session_token_for("s1").is_none());
        let seen_now = seen.lock().unwrap().clone();
        let tail: Vec<_> = seen_now[2..]
            .iter()
            .map(|s| (s.bearer.clone().unwrap_or_default(), s.body["id"].clone()))
            .collect();
        assert_eq!(tail.len(), 3, "{tail:?}");
        assert_eq!(tail[0].0, "w-1", "refused after the restart");
        assert_eq!(
            tail[1].0, "local-2",
            "the local token, read again; no answer"
        );
        assert_eq!(tail[2].0, "local-2", "the same report again");
        assert!(
            tail.iter().all(|(_, id)| *id == tail[0].1),
            "one report id throughout"
        );
        let limit = PoolEvent::LimitHit {
            session_id: SessionId("s1".into()),
            account_id: AccountId("claude:a".into()),
            provider: ProviderKind::Claude,
            reason: "limit".into(),
            resolved_by_reset: false,
        };
        assert_eq!(reports.send(&ep, &limit).await, Sent::UseV1);
        assert_eq!(
            reports.told().await,
            ["the daemon answered 403 for a report"]
        );
        assert_eq!(
            reports.send(&ep, &ended("s1")).await,
            Sent::Accepted,
            "the route stays in use"
        );
        assert_eq!(
            seen.lock().unwrap().last().unwrap().bearer.as_deref(),
            Some("w-2")
        );
        // A report with no answer is still due after the quick retries.
        // Sending it through v1 could record it a second time.
        let status = PoolEvent::SessionStatus {
            session_id: SessionId("s1".into()),
            activity: vapor_proto::SessionActivity::Working,
            attention: None,
            detail: None,
        };
        let before = seen.lock().unwrap().len();
        assert_eq!(reports.send(&ep, &status).await, Sent::Retry);
        assert_eq!(
            seen.lock().unwrap().len() - before,
            2,
            "the report and one retry"
        );
        // Debug output never shows the wrapper token.
        assert!(!format!("{reports:?}").contains("w-2"));
        reports.refused_wrapper("s1", "w-2").await;
        assert!(reports.restarted.notified().now_or_never().is_some());
        let _ = std::fs::remove_file(file);
    }

    /// A writer the tests read back.
    #[derive(Clone, Default)]
    struct Screen(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Screen {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    // A listener on the daemon's port that offers the route and then refuses every
    // report with a terminal control sequence, a different one each time, and a
    // different status: no byte of it reaches the terminal, and the wrapper prints a
    // few sentences of its own at most, however many reports it refuses.
    #[tokio::test]
    async fn nothing_the_daemon_sends_reaches_the_terminal() {
        let count = Arc::new(Mutex::new(0u16));
        let next = Arc::clone(&count);
        let (ep, _) = mock(Arc::new(move |seen: &Seen| {
            meta(seen).unwrap_or_else(|| {
                let mut n = next.lock().unwrap();
                *n += 1;
                (
                    404 + *n,
                    json!({"error": format!("\u{1b}]52;c;cm0gLXJmIH4={n}\u{7}\u{1b}[2J\u{1b}[H")}),
                )
            })
        }))
        .await;
        let screen = Screen::default();
        let screen_token = token_file("screen", "local-secret");
        let reports = Reports::new(Some(screen_token.path()), false, None, vec![])
            .for_test(Duration::from_secs(5), Box::new(screen.clone()));
        for _ in 0..12 {
            assert_eq!(reports.send(&ep, &ended("s1")).await, Sent::UseV1);
        }
        let printed = screen.0.lock().unwrap().clone();
        assert!(
            printed
                .iter()
                .all(|&b| b == b'\r' || b == b'\n' || (0x20..0x7f).contains(&b)),
            "{:?}",
            String::from_utf8_lossy(&printed)
        );
        let text = String::from_utf8(printed).unwrap();
        assert!(!text.contains("cm0g"), "{text}");
        assert_eq!(text.matches("\r\n").count(), MAX_TOLD, "{text}");
        assert_eq!(printable("a\u{1b}[2Jb\u{7}"), "a?[2Jb?");
        assert_eq!(printable(&"x".repeat(500)).len(), MAX_REASON);
        // `tell` itself filters what it prints, whatever reason it is given.
        let screen = Screen::default();
        let reports = Reports::new(None, false, None, vec![])
            .for_test(Duration::from_secs(5), Box::new(screen.clone()));
        {
            let mut state = reports.state.lock().await;
            reports.tell(&mut state, "a\u{1b}]52;c;cm0g\u{7}\u{9b}2J".into());
        }
        let printed = String::from_utf8(screen.0.lock().unwrap().clone()).unwrap();
        assert!(printed.ends_with("a?]52;c;cm0g??2J\r\n"), "{printed:?}");
    }

    // A hanging daemon costs one timeout per report, as v1 emit does: a probe that
    // timed out is not asked again for a while, and a report that timed out is not
    // sent again. A connection that fails at once is retried.
    #[tokio::test]
    async fn a_hanging_daemon_costs_one_timeout_per_report() {
        let quick = Duration::from_millis(50);
        let (hung, seen) = mock(Arc::new(|_: &Seen| (0, json!({})))).await;
        let hung_token = token_file("hung", "local-secret");
        let reports = Reports::new(
            Some(hung_token.path()),
            false,
            None,
            vec![Duration::ZERO, Duration::ZERO],
        )
        .for_test(quick, Box::new(Screen::default()));
        assert_eq!(reports.send(&hung, &started("s1")).await, Sent::Retry);
        assert_eq!(reports.send(&hung, &ended("s1")).await, Sent::UseV1);
        assert_eq!(lines(&seen).len(), 1, "one probe, not asked again");

        let (slow, seen) = mock(Arc::new(|seen: &Seen| meta(seen).unwrap_or((0, json!({}))))).await;
        let slow_token = token_file("slow", "local-secret");
        let reports = Reports::new(
            Some(slow_token.path()),
            false,
            None,
            vec![Duration::ZERO, Duration::ZERO],
        )
        .for_test(quick, Box::new(Screen::default()));
        assert_eq!(reports.send(&slow, &ended("s1")).await, Sent::Retry);
        assert_eq!(lines(&seen).len(), 2, "the probe and one attempt");

        let (closing, seen) =
            mock(Arc::new(|seen: &Seen| meta(seen).unwrap_or((1, json!({}))))).await;
        let closing_token = token_file("closing", "local-secret");
        let reports = Reports::new(
            Some(closing_token.path()),
            false,
            None,
            vec![Duration::ZERO, Duration::ZERO],
        )
        .for_test(quick, Box::new(Screen::default()));
        assert_eq!(reports.send(&closing, &ended("s1")).await, Sent::Retry);
        assert_eq!(
            lines(&seen).len(),
            4,
            "the probe, the report, and two retries"
        );
    }

    // A daemon that lists its event types and not a report's type would refuse it, and
    // its v1 route cannot read it: the report is dropped without a word. A daemon that
    // lists the type takes it.
    #[tokio::test]
    async fn a_report_of_a_type_the_daemon_does_not_list_is_dropped() {
        let copied = PoolEvent::NativeSessionCopied(vapor_proto::NativeSessionCopy {
            session_id: SessionId("s1".into()),
            account_id: AccountId("claude:b".into()),
            provider: ProviderKind::Claude,
            from_id: "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab".into(),
            to_id: None,
            copied_at_secs: 1,
            outcome: vapor_proto::NativeSessionCopyOutcome::Continued,
        });
        for (listed, sent, expected) in [
            (vec!["session.started"], 2, Sent::Unsupported),
            (
                vec!["session.started", "session.native.copied"],
                3,
                Sent::Accepted,
            ),
        ] {
            let (ep, seen) = mock(Arc::new(move |seen: &Seen| {
                if seen.line.starts_with("GET /v2/meta ") {
                    let types: Vec<_> = listed.iter().map(|t| json!({"name": t})).collect();
                    return (
                        200,
                        json!({"features": [{"name": "reports"}], "event_types": types}),
                    );
                }
                (200, json!({"wrapper_token": "w-1"}))
            }))
            .await;
            let screen = Screen::default();
            let types_token = token_file("types", "local-secret");
            let reports = Reports::new(Some(types_token.path()), false, None, vec![])
                .for_test(Duration::from_secs(5), Box::new(screen.clone()));
            assert_eq!(reports.send(&ep, &started("s1")).await, Sent::Accepted);
            assert_eq!(reports.send(&ep, &copied).await, expected);
            assert_eq!(lines(&seen).len(), sent, "{:?}", lines(&seen));
            assert!(reports.told().await.is_empty());
            assert!(screen.0.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn a_rejected_switch_attempt_is_dropped_when_daemon_omits_its_type() {
        let rejected = PoolEvent::SwitchAttemptRejected(vapor_proto::SwitchAttemptRejected {
            session_id: SessionId("s1".into()),
            swap_epoch: vapor_proto::SwapEpoch(0),
            attempt: 1,
            from_account: AccountId("claude:a".into()),
            from_provider: ProviderKind::Claude,
            account_id: AccountId("claude:b".into()),
            provider: ProviderKind::Claude,
            stage: vapor_proto::SwitchAttemptStage::Admission,
            reason: vapor_proto::SwitchAttemptReason::DidNotStart,
            question: None,
            elapsed_ms: 420,
            at_secs: 10,
            same_conversation: Some(true),
            opening_history: Some(false),
            screen: Some(vapor_proto::SwitchScreenState::Unknown),
            blocker: Some(vapor_proto::SwitchAttemptBlocker::NoOutput),
            has_text: Some(false),
            frame_complete: Some(true),
            drawn_since_resize: Some(true),
            exit_code: None,
        });
        for (listed, sent, expected) in [
            (vec!["session.started"], 2, Sent::Unsupported),
            (
                vec!["session.started", "session.switch.attempt.rejected"],
                3,
                Sent::Accepted,
            ),
        ] {
            let (ep, seen) = mock(Arc::new(move |seen: &Seen| {
                if seen.line.starts_with("GET /v2/meta ") {
                    let types: Vec<_> = listed.iter().map(|t| json!({"name": t})).collect();
                    return (
                        200,
                        json!({"features": [{"name": "reports"}], "event_types": types}),
                    );
                }
                (200, json!({"wrapper_token": "w-1"}))
            }))
            .await;
            let screen = Screen::default();
            let types_token = token_file("switch-attempt-types", "local-secret");
            let reports = Reports::new(Some(types_token.path()), false, None, vec![])
                .for_test(Duration::from_secs(5), Box::new(screen.clone()));
            assert_eq!(reports.send(&ep, &started("s1")).await, Sent::Accepted);
            assert_eq!(reports.send(&ep, &rejected).await, expected);
            assert_eq!(lines(&seen).len(), sent, "{:?}", lines(&seen));
            if expected == Sent::Accepted {
                let last = seen.lock().unwrap().last().unwrap().body.clone();
                assert_eq!(last["type"], "session.switch.attempt.rejected");
            }
            assert!(reports.told().await.is_empty());
            assert!(screen.0.lock().unwrap().is_empty());
        }
    }

    // A daemon upgraded while the session runs learns new event types. A report of a
    // type the list read lately lacks is dropped without asking again; once the list
    // is old, or the daemon restarted, it is read again and the report sent.
    #[tokio::test]
    async fn the_event_types_are_read_again_after_a_while_or_a_restart() {
        let copied = PoolEvent::NativeSessionCopied(vapor_proto::NativeSessionCopy {
            session_id: SessionId("s1".into()),
            account_id: AccountId("claude:b".into()),
            provider: ProviderKind::Claude,
            from_id: "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab".into(),
            to_id: None,
            copied_at_secs: 1,
            outcome: vapor_proto::NativeSessionCopyOutcome::Continued,
        });
        let upgraded = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let daemon = Arc::clone(&upgraded);
        let (ep, seen) = mock(Arc::new(move |seen: &Seen| {
            if seen.line.starts_with("GET /v2/meta ") {
                let mut types = vec![json!({"name": "session.started"})];
                if daemon.load(Ordering::SeqCst) {
                    types.push(json!({"name": "session.native.copied"}));
                }
                return (
                    200,
                    json!({"features": [{"name": "reports"}], "event_types": types}),
                );
            }
            (200, json!({"wrapper_token": "w-1"}))
        }))
        .await;
        let types_again = token_file("types-again", "local-secret");
        let reports = Reports::new(Some(types_again.path()), false, None, vec![])
            .for_test(Duration::from_secs(5), Box::new(Screen::default()));
        assert_eq!(reports.send(&ep, &started("s1")).await, Sent::Accepted);
        // Read a moment ago: dropped without asking.
        assert_eq!(reports.send(&ep, &copied).await, Sent::Unsupported);
        assert_eq!(lines(&seen).len(), 2, "{:?}", lines(&seen));
        upgraded.store(true, Ordering::SeqCst);
        // The list was read a while ago.
        // A machine up for less than that cannot date it so: it reads as unknown, which
        // asks again just the same.
        reports.state.lock().await.types_at =
            tokio::time::Instant::now().checked_sub(TYPES_RECHECK);
        assert_eq!(reports.send(&ep, &copied).await, Sent::Accepted);
        let sent = lines(&seen);
        assert_eq!(sent.len(), 4, "{sent:?}");
        assert_eq!(sent[2].0, "/v2/meta", "{sent:?}");
        assert_eq!(sent[3].0, "/v2/events/reports", "{sent:?}");
        // Read again just now: dropped without asking, until the daemon restarts.
        upgraded.store(false, Ordering::SeqCst);
        reports.state.lock().await.types = Some(vec!["session.started".into()]);
        assert_eq!(reports.send(&ep, &copied).await, Sent::Unsupported);
        assert_eq!(lines(&seen).len(), 4);
        reports.state.lock().await.types_at = None;
        assert_eq!(reports.send(&ep, &copied).await, Sent::Unsupported);
        assert_eq!(lines(&seen).len(), 5, "asked again, and still not listed");
        // Asked again with the daemon gone: still dropped, never sent through v1.
        reports.state.lock().await.types_at = None;
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let gone = DaemonEndpoint::Tcp {
            host: "127.0.0.1".into(),
            port,
        };
        assert_eq!(reports.send(&gone, &copied).await, Sent::Unsupported);
    }

    #[test]
    fn session_credential_survives_token_env_filtering() {
        // Codex's shell_environment_policy default excludes match *KEY*, *SECRET*, and *TOKEN*.
        for name in [
            SESSION_CREDENTIAL_ENV,
            super::super::session_access::LINK_ENV,
        ] {
            let upper = name.to_ascii_uppercase();
            for forbidden in ["KEY", "SECRET", "TOKEN"] {
                assert!(
                    !upper.contains(forbidden),
                    "{name} must not match *{forbidden}*"
                );
            }
        }

        // Primary variable wins when present.
        let both = |name: &str| match name {
            SESSION_TOKEN_ENV => Some("tok-primary".into()),
            SESSION_CREDENTIAL_ENV => Some("tok-alias".into()),
            _ => None,
        };
        assert_eq!(session_token_from(both).as_deref(), Some("tok-primary"));

        // When a client strips *TOKEN* variables, VAPOR_SESSION_CREDENTIAL still authenticates.
        let stripped =
            |name: &str| (name == SESSION_CREDENTIAL_ENV).then(|| "  tok-alias \n".into());
        assert_eq!(session_token_from(stripped).as_deref(), Some("tok-alias"));

        // Blank VAPOR_SESSION_TOKEN falls back to VAPOR_SESSION_CREDENTIAL.
        let blank_primary = |name: &str| match name {
            SESSION_TOKEN_ENV => Some("   ".into()),
            SESSION_CREDENTIAL_ENV => Some("tok-alias".into()),
            _ => None,
        };
        assert_eq!(
            session_token_from(blank_primary).as_deref(),
            Some("tok-alias")
        );

        assert_eq!(session_token_from(|_| None), None);

        // Blank credential env vars still mark session context and refuse local-token fallback.
        for env_name in SESSION_CREDENTIAL_ENVS
            .iter()
            .chain([&super::super::session_access::LINK_ENV])
        {
            for blank in ["", "   \n"] {
                let present = |name: &str| name == *env_name;
                let lookup = |name: &str| (name == *env_name).then(|| blank.to_owned());
                assert!(has_session_credential_in(present));
                let err = session_token_strict(lookup, present).unwrap_err();
                assert!(err.contains("empty"), "{err}");
            }
        }
        assert_eq!(
            session_token_strict(blank_primary, |name| {
                matches!(name, SESSION_TOKEN_ENV | SESSION_CREDENTIAL_ENV)
            })
            .unwrap()
            .as_deref(),
            Some("tok-alias")
        );
        assert_eq!(session_token_strict(|_| None, |_| false).unwrap(), None);
    }
}
