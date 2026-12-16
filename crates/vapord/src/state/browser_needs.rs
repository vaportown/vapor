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
use std::{
    collections::{BTreeMap, BTreeSet},
    net::Ipv4Addr,
    sync::RwLock,
    time::Duration,
};
use vapor_os::paths::Platform;
use vapor_proto::{AttentionKind, HostId, PoolEvent, TaskAttention, TaskRecord, TaskState};

#[cfg(test)]
mod tests;

const FACET: &str = "vapor.browser";
const MAX_BODY: usize = 48 * 1024;
const MAX_REQUESTS: usize = 64;
const PERIOD: Duration = Duration::from_secs(3);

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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Link {
    task_id: Option<String>,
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

// spec[impl notification.browser.private]
// spec[impl notification.push.no-agent-text]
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
            || !crate::registry::valid_digest(&request.request_id)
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
}

impl Target {
    fn live(task: &TaskRecord, host: &HostId) -> bool {
        task.host_id.as_ref() == Some(host)
            && !matches!(task.state, TaskState::Exited | TaskState::Failed)
            && task.session_id.as_ref().is_some_and(|id| !id.0.is_empty())
    }

    fn matches(&self, task: &TaskRecord, host: &HostId) -> bool {
        Self::live(task, host)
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
    kind: Kind,
    request_id: String,
    count: usize,
    shared: bool,
    since_secs: u64,
}

#[derive(Default)]
pub(super) struct BrowserNeeds {
    waiting: RwLock<BTreeMap<String, Pending>>,
}

impl BrowserNeeds {
    fn pending(&self, task: &TaskRecord, host: &HostId) -> Option<Pending> {
        self.waiting
            .read()
            .ok()?
            .get(&task.id)
            .filter(|need| need.target.matches(task, host))
            .cloned()
    }

    fn replace(&self, mut next: BTreeMap<String, Pending>) -> BTreeSet<String> {
        let mut waiting = self.waiting.write().unwrap_or_else(|e| e.into_inner());
        for (id, need) in &mut next {
            if let Some(previous) = waiting.get(id)
                && previous.target == need.target
                && previous.request_id == need.request_id
            {
                need.since_secs = previous.since_secs;
            }
        }
        let changed = waiting
            .keys()
            .chain(next.keys())
            .filter(|id| waiting.get(*id) != next.get(*id))
            .cloned()
            .collect();
        *waiting = next;
        changed
    }
}

/// A digest keeps its first binding for the lifetime of the pause, even
/// if a read fails or the session ends while Browser is waiting.
#[derive(Default)]
struct Poll {
    bound: BTreeMap<String, (Target, Kind)>,
}

impl Poll {
    fn update(
        &mut self,
        state: &DaemonState,
        active: &[Target],
        snapshot: Option<Vec<Request>>,
        now: u64,
    ) {
        let mut next = BTreeMap::<String, Pending>::new();
        if let Some(mut requests) = snapshot {
            self.bound
                .retain(|id, _| requests.iter().any(|r| r.request_id == *id));
            // Prefer an explicitly shared tab. Stable ordering avoids a
            // new alert when two requests change order between replies.
            requests.sort_unstable_by(|a, b| {
                b.shared
                    .cmp(&a.shared)
                    .then_with(|| a.request_id.cmp(&b.request_id))
            });
            let current = state.browser_targets();
            for request in requests {
                let Some(target) = request.link.target(active) else {
                    continue;
                };
                let (owner, kind) = self
                    .bound
                    .entry(request.request_id.clone())
                    .or_insert_with(|| (target.clone(), request.kind));
                if owner != target
                    || *kind != request.kind
                    || request.link.target(&current) != Some(target)
                {
                    continue;
                }
                next.entry(target.id.clone())
                    .and_modify(|p| p.count += 1)
                    .or_insert_with(|| Pending {
                        target: target.clone(),
                        kind: request.kind,
                        request_id: request.request_id,
                        count: 1,
                        shared: request.shared,
                        since_secs: now,
                    });
            }
        }
        let changed = state.inner.runtime.browser.replace(next);
        for id in changed {
            crate::notifications_v2::browser_changed(state, &id);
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
        tasks
            .records()
            .filter(|task| Target::live(task, self.host_id()))
            .filter_map(|task| {
                Some(Target {
                    id: task.id.clone(),
                    wrapper: task.session_id.as_ref()?.0.clone(),
                    created: task.created_at_secs,
                })
            })
            .collect()
    }

    pub(crate) fn browser_message(&self, task: &TaskRecord) -> Option<&'static str> {
        Some(
            self.inner
                .runtime
                .browser
                .pending(task, self.host_id())?
                .kind
                .message(),
        )
    }

    /// Reserve the facet on every outgoing row, including rows from a
    /// legacy event writer. It never grants access to a tab.
    // spec[impl notification.count.same-everywhere+3]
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

    pub(crate) fn presented_tasks(&self) -> Vec<TaskRecord> {
        let mut tasks = self.list_tasks();
        for task in &mut tasks {
            self.present_browser(task);
        }
        tasks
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
        .body(Full::new(Bytes::from_static(br#"{"sessionNeeds":{}}"#)))
        .ok()?;
    let result = async move {
        let response = sender.send_request(request).await.ok()?;
        if response.status() != hyper::StatusCode::OK {
            return None;
        }
        let body = Limited::new(response.into_body(), MAX_BODY)
            .collect()
            .await
            .ok()?
            .to_bytes();
        decode(&body)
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
        if Platform::current() != Platform::MacOs
            || vapor_os::secrets::TEST_BUILD
            || std::env::var_os("VAPOR_BROWSER_URL")
                .is_some_and(|url| !url.to_str().is_some_and(endpoint_allowed))
        {
            return None;
        }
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
                    tokio::time::timeout(Duration::from_secs(2), query(7846))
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
