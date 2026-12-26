// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Follow Browser requests on this Mac without changing what a wrapper reported.
//! A wait is attached to one running session. Each reply is a complete snapshot.
//! A failed read withdraws all Browser actions until the next successful reply.

use super::DaemonState;
use axum::body::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::BTreeSet, net::Ipv4Addr, time::Duration};
use vapor_os::paths::Platform;
use vapor_proto::{AttentionKind, HostId, PoolEvent, TaskAttention, TaskRecord, TaskState};
use vapor_store::locks::RwLock;

#[cfg(test)]
mod tests;

const FACET: &str = "vapor.browser";
const MAX_BODY: usize = 48 * 1024;
const MAX_REQUESTS: usize = 64;
const PERIOD: Duration = Duration::from_secs(3);
/// The longest wait for one answer.
const ANSWER: Duration = Duration::from_secs(2);
#[cfg(not(test))]
const PORT: u16 = 7846;

// Only the Mac can supply local Browser requests. Other hosts strip the
// reserved facet but need no request locks or UI payloads. Tests inject
// snapshots directly, including on Linux.
fn local_requests_supported() -> bool {
    cfg!(test) || Platform::current() == Platform::MacOs
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Handoff,
    Pick,
}

impl Kind {
    fn message(self) -> &'static str {
        match self {
            Self::Handoff => "Continue in Vapor Browser.",
            Self::Pick => "Select an element in Vapor Browser.",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Link {
    #[serde(skip_serializing_if = "Option::is_none")]
    task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
}

impl Link {
    fn valid(&self) -> bool {
        (self.task_id.is_some() || self.session_id.is_some())
            && [&self.task_id, &self.session_id]
                .into_iter()
                .flatten()
                .all(|id| (1..=256).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_graphic()))
    }

    /// Require agreement on every supplied identifier. A second host can
    /// have the same task id, and a pane can outlive its wrapping process.
    fn target<'a>(&self, active: &'a [Target]) -> Option<&'a Target> {
        let mut matches = active.iter().filter(|t| {
            self.task_id.as_ref().is_none_or(|id| *id == t.id)
                && self.session_id.as_ref().is_none_or(|id| *id == t.wrapper)
        });
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Request {
    link: Link,
    kind: Kind,
    /// Browser's public digest for a particular pause. A phone compares
    /// this with the identity inside a separately verified share.
    request_id: String,
    shared: bool,
}

/// The form of a request's name: a SHA-256 in lowercase hex.
fn valid_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn decode(bytes: &[u8]) -> Option<Vec<Request>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        ok: bool,
        data: Vec<Request>,
    }
    if bytes.len() > MAX_BODY {
        return None;
    }
    let reply: Reply = serde_json::from_slice(bytes).ok()?;
    if !reply.ok || reply.data.len() > MAX_REQUESTS {
        return None;
    }
    let mut ids = BTreeSet::new();
    for request in &reply.data {
        if !request.link.valid()
            || !valid_digest(&request.request_id)
            || (request.shared && request.kind != Kind::Handoff)
            || !ids.insert(&request.request_id)
        {
            return None;
        }
    }
    Some(reply.data)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    id: String,
    wrapper: String,
    created: u64,
    pid: u32,
}

impl Target {
    // Adoption stamps this daemon's host on remote sessions too. Only
    // watched_pid retains a process for a wrapper registered on this host.
    fn live(task: &TaskRecord, host: &HostId) -> bool {
        task.host_id.as_ref() == Some(host)
            && task.pid.is_some_and(|pid| pid != 0)
            && !matches!(task.state, TaskState::Exited | TaskState::Failed)
            && task.session_id.as_ref().is_some_and(|id| !id.0.is_empty())
    }

    fn matches(&self, task: &TaskRecord, host: &HostId) -> bool {
        Self::live(task, host)
            && task.pid == Some(self.pid)
            && task.id == self.id
            && task.created_at_secs == self.created
            && task
                .session_id
                .as_ref()
                .is_some_and(|id| id.0 == self.wrapper)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Pending {
    target: Target,
    /// As Browser wrote it. It only finds a request by the same words.
    link: Link,
    kind: Kind,
    request_id: String,
    count: usize,
    shared: bool,
    since_secs: u64,
}

/// What came of bringing a step's window forward.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Raised {
    Yes,
    /// The step is done, or another one waits.
    Changed,
    /// Vapor Browser is closed, or a version that can't do this.
    No,
}

#[derive(Default)]
pub(super) struct BrowserNeeds {
    // The Browser caps its snapshot at MAX_REQUESTS. Keep one compact
    // list with the task ID already stored on each pending request.
    waiting: RwLock<Vec<Pending>>,
    /// A test has a stand-in here, and never asks the person's own browser.
    #[cfg(test)]
    pub(super) stand_in: std::sync::OnceLock<u16>,
}

impl BrowserNeeds {
    #[cfg(test)]
    fn port(&self) -> Option<u16> {
        self.stand_in.get().copied()
    }

    /// Where Browser listens, when it is the one on this machine.
    #[cfg(not(test))]
    fn port(&self) -> Option<u16> {
        let elsewhere = std::env::var_os("VAPOR_BROWSER_URL")
            .is_some_and(|url| !url.to_str().is_some_and(endpoint_allowed));
        (local_requests_supported() && !vapor_os::secrets::TEST_BUILD && !elsewhere).then_some(PORT)
    }

    fn pending(&self, task: &TaskRecord, host: &HostId) -> Option<Pending> {
        if !local_requests_supported() {
            return None;
        }
        self.waiting
            .read()
            .ok()?
            .iter()
            .find(|need| need.target.matches(task, host))
            .cloned()
    }

    // Called while the task table is locked. Another wrapper does not
    // inherit what the one before it was waiting for.
    pub(super) fn registration(&self, task: &TaskRecord, host: &HostId) -> bool {
        if !local_requests_supported() {
            return false;
        }
        let mut waiting = self.waiting.write().unwrap_or_else(|e| e.into_inner());
        let before = waiting.len();
        waiting.retain(|need| need.target.id != task.id || need.target.matches(task, host));
        waiting.len() != before
    }

    /// Returns the sessions for which something changed.
    fn replace(&self, next: Vec<Pending>) -> BTreeSet<String> {
        let mut waiting = self.waiting.write().unwrap_or_else(|e| e.into_inner());
        let went = waiting.iter().filter(|need| !next.contains(need));
        let came = next.iter().filter(|need| !waiting.contains(need));
        let changed = went.chain(came).map(|p| p.target.id.clone()).collect();
        *waiting = next;
        changed
    }
}

/// A digest keeps its first binding for the lifetime of the pause, even
/// if a read fails or the session ends while Browser is waiting.
struct Binding {
    id: String,
    target: Target,
    kind: Kind,
    since: u64,
}

#[derive(Default)]
struct Poll {
    bound: Vec<Binding>,
}

impl Poll {
    fn first_seen(&mut self, request: &Request, target: &Target, now: u64) -> Option<u64> {
        if let Some(prior) = self.bound.iter().find(|p| p.id == request.request_id) {
            return (prior.target == *target && prior.kind == request.kind).then_some(prior.since);
        }
        self.bound.push(Binding {
            id: request.request_id.clone(),
            target: target.clone(),
            kind: request.kind,
            since: now,
        });
        Some(now)
    }

    fn update(
        &mut self,
        state: &DaemonState,
        active: &[Target],
        snapshot: Option<Vec<Request>>,
        now: u64,
    ) {
        let mut next = Vec::<Pending>::new();
        // Keep registration and replacement in the same lock order. A late
        // reply cannot reinsert a pause after a remote takeover.
        let tasks = state.inner.tasks.read().ok();
        if let Some(requests) = snapshot {
            self.bound
                .retain(|p| requests.iter().any(|r| r.request_id == p.id));
            let current = tasks
                .as_deref()
                .map(|store| state.browser_targets_in(store))
                .unwrap_or_default();
            for request in requests {
                let Some(target) = request.link.target(active) else {
                    continue;
                };
                let Some(since_secs) = self.first_seen(&request, target, now) else {
                    continue;
                };
                if request.link.target(&current) != Some(target) {
                    continue;
                }
                if let Some(p) = next.iter_mut().find(|p| p.target.id == target.id) {
                    p.count += 1;
                    // Prefer the shared tab, then the lowest digest. A change
                    // in listing order alone must not raise a second alert.
                    if (!request.shared, &request.request_id) < (!p.shared, &p.request_id) {
                        p.link = request.link;
                        p.request_id = request.request_id;
                        p.kind = request.kind;
                        p.shared = request.shared;
                        p.since_secs = since_secs;
                    }
                } else {
                    next.push(Pending {
                        target: target.clone(),
                        link: request.link,
                        kind: request.kind,
                        request_id: request.request_id,
                        count: 1,
                        shared: request.shared,
                        since_secs,
                    });
                }
            }
        }
        let changed = state.inner.runtime.browser.replace(next);
        drop(tasks);
        let retries = crate::notifications_v2::browser_retries(state);
        for id in changed.union(&retries) {
            crate::notifications_v2::browser_changed(state, id);
        }
        // [queue.changed] A replacement or a new count can leave the
        // notification text alone. Idle screens need the current action.
        if !changed.is_empty() {
            crate::home::touch(state);
        }
        for id in changed {
            // Re-read under the publication lock so a late reply cannot
            // revive a removed row. The notification records the transition
            // in the event log. The wrapper has made no new status report.
            let _order = state.publish_order();
            if let Some(task) = state.current_task(&id) {
                let _ = state.inner.events.send(PoolEvent::TaskUpdated(task));
            }
        }
    }
}

impl DaemonState {
    fn browser_targets(&self) -> Vec<Target> {
        let Ok(tasks) = self.inner.tasks.read() else {
            return Vec::new();
        };
        self.browser_targets_in(&tasks)
    }

    fn browser_targets_in(&self, tasks: &super::TaskStore) -> Vec<Target> {
        tasks
            .records()
            .filter(|task| Target::live(task, self.host_id()))
            .filter_map(|task| {
                Some(Target {
                    id: task.id.clone(),
                    wrapper: task.session_id.as_ref()?.0.clone(),
                    created: task.created_at_secs,
                    pid: task.pid?,
                })
            })
            .collect()
    }

    pub(crate) fn browser_message(&self, task: &TaskRecord) -> Option<&'static str> {
        if !local_requests_supported() {
            return None;
        }
        let waiting = self.inner.runtime.browser.waiting.read().ok()?;
        let need = waiting.iter().find(|p| p.target.id == task.id)?;
        need.target
            .matches(task, self.host_id())
            .then(|| need.kind.message())
    }

    /// Read the action and the words from one snapshot. A pick can replace a
    /// handoff while its notification row is being read.
    pub(crate) fn browser_step(&self, task: &TaskRecord) -> Option<(String, String, u64)> {
        let waits = self.inner.runtime.browser.pending(task, self.host_id())?;
        let mut message = waits.kind.message().to_owned();
        if waits.count > 1 {
            message.push_str(&format!(" {} steps pending.", waits.count));
        }
        Some((waits.request_id, message, waits.since_secs))
    }

    /// Brings the window of exactly this step forward. The agent goes on waiting for it.
    pub(crate) async fn raise_browser_step(&self, task: &TaskRecord, step: &str) -> Raised {
        let browser = &self.inner.runtime.browser;
        let waits = browser.pending(task, self.host_id());
        let Some(waits) = waits.filter(|waits| waits.request_id == step) else {
            return Raised::Changed;
        };
        let Some(port) = browser.port() else {
            return Raised::No;
        };
        #[derive(Deserialize)]
        struct Reply {
            ok: bool,
            data: bool,
        }
        let ask = json!({"focusSessionRequest": {"link": waits.link, "requestId": step}});
        let reply = tokio::time::timeout(ANSWER, call(port, ask.to_string())).await;
        let reply = reply.ok().flatten();
        if reply.is_some_and(|r| serde_json::from_slice(&r).is_ok_and(|r: Reply| r.ok && r.data)) {
            return Raised::Yes;
        }
        // It gives one kind of answer for a step that is done and for a call it doesn't know.
        match tokio::time::timeout(ANSWER, query(port)).await {
            Ok(Some(left)) if left.iter().all(|left| left.request_id != step) => Raised::Changed,
            _ => Raised::No,
        }
    }

    /// Reserve the facet on every outgoing row, including rows from a
    /// legacy event writer. It never grants access to a tab.
    pub(crate) fn present_browser(&self, task: &mut TaskRecord) {
        task.facets.remove(FACET);
        let Some(p) = self.inner.runtime.browser.pending(task, self.host_id()) else {
            return;
        };
        let primary = task.attention.is_none();
        task.facets.insert(
            FACET.into(),
            json!({
                "request_id":p.request_id,
                "kind":p.kind,
                "count":p.count,
                "shared":p.shared,
                "since_secs":p.since_secs,
                "primary":primary,
            }),
        );
        if primary {
            task.attention = Some(TaskAttention {
                kind: AttentionKind::Question,
                message: p.kind.message().into(),
                since_secs: p.since_secs,
            });
        }
    }

    // A repeated dispatch can return a session that is already waiting.
    // Project the reply only, never the record used for routing or storage.
    pub(crate) fn presented_dispatch(
        &self,
        mut response: vapor_proto::DispatchResponse,
    ) -> vapor_proto::DispatchResponse {
        self.present_browser(&mut response.task);
        response
    }
}

// Only the local default runs this monitor. A person may point the CLI
// at a remote daemon, which cannot identify this Mac's running sessions.
fn endpoint_allowed(url: &str) -> bool {
    matches!(
        url.trim().trim_end_matches('/'),
        "http://127.0.0.1:7846" | "http://localhost:7846"
    )
}

async fn query(port: u16) -> Option<Vec<Request>> {
    decode(&call(port, r#"{"sessionNeeds":{}}"#.into()).await?)
}

/// The answer to one request. A redirect or a long one counts as none.
async fn call(port: u16, ask: String) -> Option<Bytes> {
    let stream = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .ok()?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .ok()?;
    // Never forward client credentials to a listener found by polling a port.
    let request = hyper::Request::post("/rpc")
        .header("host", format!("127.0.0.1:{port}"))
        .header("content-type", "application/json")
        .header("connection", "close")
        .body(Full::new(Bytes::from(ask)))
        .ok()?;
    let result = async move {
        let response = sender.send_request(request).await.ok()?;
        if response.status() != hyper::StatusCode::OK {
            return None;
        }
        let body = Limited::new(response.into_body(), MAX_BODY).collect();
        Some(body.await.ok()?.to_bytes())
    };
    // Drive the connection here so a timeout also drops its socket.
    tokio::pin!(result);
    tokio::select! {
        reply=&mut result=>reply,
        _=connection=>result.await,
    }
}

impl DaemonState {
    pub(crate) fn start_browser_needs(&self) -> Option<tokio::task::JoinHandle<()>> {
        let port = self.inner.runtime.browser.port()?;
        let state = self.clone();
        Some(crate::spawn_background(async move {
            let mut poll = Poll::default();
            let mut delay = PERIOD;
            while !state.event_log().is_closing() {
                let reader = state.clone();
                let Ok(active) = crate::blocking::run(move || reader.browser_targets()).await
                else {
                    return;
                };
                let snapshot = if active.is_empty() {
                    None
                } else {
                    tokio::time::timeout(ANSWER, query(port))
                        .await
                        .ok()
                        .flatten()
                };
                delay = if active.is_empty() || snapshot.is_some() {
                    PERIOD
                } else {
                    (delay * 2).min(Duration::from_secs(24))
                };
                let writer = state.clone();
                let Ok(next) = crate::blocking::run(move || {
                    poll.update(&writer, &active, snapshot, Self::now_secs());
                    poll
                })
                .await
                else {
                    return;
                };
                poll = next;
                tokio::time::sleep(delay).await;
            }
        }))
    }
}
