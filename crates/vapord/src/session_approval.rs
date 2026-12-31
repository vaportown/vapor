// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Person-owned control for a live local wrapper. A desired change and its actual
//! application at the PTY are separate until the same enrolled process acknowledges it.

mod launch_choice;

use crate::{events_v2::Guard, http::Peer, state::DaemonState, tokens::Writer};
use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{ConnectInfo, DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::watch;
use vapor_proto::{
    TaskRecord, TaskState,
    session_approval::{Change, Limits, Status, Subject, Synchronize, valid_instance},
};
use vapor_store::locks::Mutex;

mod enrollment;
pub(crate) mod input;

const WATCH: Duration = Duration::from_secs(10);
const FRESH: Duration = Duration::from_secs(30);
const MAX_LIVE: usize = 512;
type Error = StatusCode;

#[derive(Default)]
pub(crate) struct Sessions(Mutex<HashMap<String, Presence>>, tokio::sync::Notify);

/// A launch can request a decision before it starts polling the host.
/// The process identity must survive the review even in that interval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HookPolicy {
    pub(crate) revision: u32,
    pub(crate) birth: String,
    pub(crate) instance: Option<String>,
}

impl Sessions {
    /// End the recipient's long poll. The hint carries no text or authority.
    /// A lost hint is covered by the wrapper's regular inbox poll.
    pub(crate) fn wake_inbox(&self, task: &str, wrapper: &str) {
        if let Ok(sessions) = self.0.lock()
            && let Some(live) = sessions.get(wrapper)
            && live.subject.task_id == task
        {
            live.wake.send_replace(());
        }
    }

    /// [queue.first] `task` has a question that its wrapper can show below the client. A wrapper
    /// that shows none has no other request open, so this ends its poll, or its next one.
    pub(crate) fn wake_question(&self, task: &str) {
        let Ok(mut sessions) = self.0.lock() else {
            return;
        };
        for live in sessions.values_mut() {
            if live.subject.task_id == task {
                live.asks = true;
                live.wake.send_replace(());
            }
        }
    }

    /// After a restart Claude can reach the daemon just before its wrapper's
    /// first poll. Wait for that poll before spending a judgment. Older wrappers
    /// that never poll keep the original checks after a short wait.
    pub(crate) async fn begin_hook(
        &self,
        db: &vapor_store::VaporStore,
        subject: &Subject,
        pid: Option<u32>,
        provider: vapor_proto::ProviderKind,
    ) -> Result<HookPolicy, Error> {
        let mut joined = std::pin::pin!(self.1.notified());
        joined.as_mut().enable();
        let first = self.hook_policy(db, subject, pid)?;
        if first.instance.is_some() || provider != vapor_proto::ProviderKind::Claude {
            return Ok(first);
        }
        let until = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let expired = tokio::time::timeout_at(until, joined.as_mut())
                .await
                .is_err();
            joined.set(self.1.notified());
            joined.as_mut().enable();
            let current = self.hook_policy(db, subject, pid)?;
            if current.birth != first.birth || current.revision != first.revision {
                return Err(Error::CONFLICT);
            }
            if expired || current.instance.is_some() {
                return Ok(current);
            }
        }
    }

    /// A hook can precede first enrollment. A stale or restricted enrollment
    /// must never be mistaken for an unregistered launch.
    pub(crate) fn hook_policy(
        &self,
        db: &vapor_store::VaporStore,
        subject: &Subject,
        pid: Option<u32>,
    ) -> Result<HookPolicy, Error> {
        // Use the same lock order as person_setting. A change cannot commit
        // between reading the revision and checking the live wrapper.
        let sessions = self.0.lock().map_err(|_| Error::SERVICE_UNAVAILABLE)?;
        let (revision, enabled) = db
            .session_approval(subject)
            .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
        if !enabled {
            return Err(Error::FORBIDDEN);
        }
        let birth = pid
            .and_then(vapor_os::peer::process_birth)
            .ok_or(Error::CONFLICT)?;
        let Some(live) = sessions.get(&subject.session_id) else {
            return Ok(HookPolicy {
                revision,
                birth,
                instance: None,
            });
        };
        if live.subject != *subject
            || Some(live.pid) != pid
            || live.process_birth.as_ref() != Some(&birth)
            || live.seen.elapsed() >= FRESH
            || live.limits.permissions != vapor_proto::session_approval::PermissionMode::Auto
        {
            return Err(Error::CONFLICT);
        }
        Ok(HookPolicy {
            revision,
            birth,
            instance: Some(live.instance.clone()),
        })
    }
}
struct Presence {
    subject: Subject,
    instance: String,
    pid: u32,
    process_birth: Option<String>,
    limits: Limits,
    sequence: u64,
    offered: u32,
    applied: Option<u32>,
    seen: Instant,
    /// A question that no poll has ended for yet.
    asks: bool,
    wake: watch::Sender<()>,
    input: Option<input::Offer>,
    prompt: watch::Sender<bool>,
}

pub(crate) fn routes(allow_enrollment: bool) -> Router<DaemonState> {
    let mut router = Router::new();
    if allow_enrollment {
        router = router.route("/events/reports/enroll", post(enrollment::enroll));
    }
    let control = |change| {
        post(move |State(state), Extension(guard), peer, headers, body| {
            person(state, guard, peer, headers, body, change)
        })
    };
    router
        .merge(input::routes())
        .route("/session-approval/read", control(false))
        .route("/session-approval/set", control(true))
        .route("/session-approval/sync", post(sync))
        .route(
            "/session-approval/launch-choice",
            post(launch_choice::record),
        )
        .layer(DefaultBodyLimit::max(4096))
}

fn binding(state: &DaemonState, task: &TaskRecord) -> Result<(Subject, u32), Error> {
    if task.host_id.as_ref() != Some(state.host_id())
        || matches!(
            task.state,
            TaskState::Launching | TaskState::Exited | TaskState::Failed
        )
    {
        return Err(Error::NOT_FOUND);
    }
    let pid = task.pid.filter(|n| *n != 0).ok_or(Error::NOT_FOUND)?;
    let session_id = task.session_id.as_ref().ok_or(Error::NOT_FOUND)?.0.clone();
    Ok((
        Subject {
            host_id: state.host_id().0.clone(),
            task_id: task.id.clone(),
            created_at_secs: task.created_at_secs,
            session_id,
        },
        pid,
    ))
}

impl Presence {
    fn matches(&self, subject: &Subject, pid: u32, birth: &str) -> bool {
        self.subject == *subject
            && self.pid == pid
            && self.process_birth.as_deref() == Some(birth)
            && self.seen.elapsed() < FRESH
    }

    fn status(&self, revision: u32, enabled: bool) -> Status {
        Status {
            subject: self.subject.clone(),
            instance: self.instance.clone(),
            revision,
            enabled,
            applied: self.applied == Some(revision),
            limits: self.limits,
        }
    }
}

fn response(result: Result<Status, Error>) -> Response {
    let mut r = match result {
        Ok(status) => Json(status).into_response(),
        Err(status) => status.into_response(),
    };
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    r
}

async fn person(
    state: DaemonState,
    guard: Arc<Guard>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    headers: HeaderMap,
    body: Bytes,
    change: bool,
) -> Response {
    let Some(peer) = peer.map(|p| p.0.0) else {
        return Error::FORBIDDEN.into_response();
    };
    if let Some(r) = crate::http::local_person_refusal(&state, &guard, &headers, Some(peer)) {
        return r;
    }
    response(
        crate::blocking::run(move || {
            let (subject, change) = if change {
                let c: Change = serde_json::from_slice(&body).map_err(|_| Error::BAD_REQUEST)?;
                (c.subject.clone(), Some(c))
            } else {
                (
                    serde_json::from_slice(&body).map_err(|_| Error::BAD_REQUEST)?,
                    None,
                )
            };
            if !subject.valid() {
                return Err(Error::BAD_REQUEST);
            }
            person_setting(&state, &subject, change.as_ref())
        })
        .await
        .unwrap_or(Err(Error::SERVICE_UNAVAILABLE)),
    )
}

fn person_setting(
    state: &DaemonState,
    subject: &Subject,
    change: Option<&Change>,
) -> Result<Status, Error> {
    // Open the database before taking the task read lock. No database initialization
    // or filesystem migration should block live task reattachment.
    let db = state
        .vapor_store()
        .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
    state
        .with_approval_task(&subject.task_id, |task| {
            let (bound, pid) = binding(state, task)?;
            if bound != *subject {
                return Err(Error::NOT_FOUND);
            }
            // The wrapper can exit before the next task heartbeat. Its last
            // acknowledgment must not speak for a process that reused the PID.
            let birth = vapor_os::peer::process_birth(pid).ok_or(Error::NOT_FOUND)?;
            let sessions = state
                .approval_controls()
                .0
                .lock()
                .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
            let live = sessions
                .get(&subject.session_id)
                .filter(|l| l.matches(subject, pid, &birth))
                .ok_or(Error::NOT_FOUND)?;
            let (revision, enabled) = if let Some(change) = change {
                if change.instance != live.instance {
                    return Err(Error::CONFLICT);
                }
                let setting = db
                    .change_session_approval(subject, change.seen_revision, change.enabled)
                    .map_err(|_| Error::SERVICE_UNAVAILABLE)?
                    .ok_or(Error::CONFLICT)?;
                if live.offered != setting.0 {
                    live.wake.send_replace(());
                }
                setting
            } else {
                db.session_approval(subject)
                    .map_err(|_| Error::SERVICE_UNAVAILABLE)?
            };
            Ok(live.status(revision, enabled))
        })
        .ok_or(Error::NOT_FOUND)?
}

pub(crate) fn peer_pid(state: &DaemonState, id: &str, peer: Option<Peer>) -> Result<u32, Error> {
    Ok(match peer {
        Some(Peer::Process(pid)) => pid,
        Some(Peer::Tcp { server, client }) => {
            let pid = state
                .with_approval_task(id, |task| task.pid)
                .flatten()
                .ok_or(Error::FORBIDDEN)?;
            if !vapor_os::peer::owns_loopback_connection(pid, client, server) {
                return Err(Error::FORBIDDEN);
            }
            pid
        }
        _ => return Err(Error::FORBIDDEN),
    })
}

type Poll = (Status, Option<watch::Receiver<()>>);
fn synchronize(
    state: &DaemonState,
    peer: Option<Peer>,
    req: &Synchronize,
    new_request: bool,
) -> Result<Poll, Error> {
    let id = state
        .task_id_for_session(&req.session_id)
        .ok_or(Error::NOT_FOUND)?;
    let caller = peer_pid(state, &id, peer)?;
    let db = state
        .vapor_store()
        .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
    state
        .with_tasks(|tasks| {
            let task = tasks.by_id(&id).ok_or(Error::NOT_FOUND)?;
            let (subject, pid) = binding(state, task)?;
            if pid != caller || !subject.valid() || subject.session_id != req.session_id {
                return Err(Error::FORBIDDEN);
            }
            let birth = vapor_os::peer::process_birth(pid).ok_or(Error::FORBIDDEN)?;
            let mut sessions = state
                .approval_controls()
                .0
                .lock()
                .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
            let now = Instant::now();
            // A wrapper that moves to a new release stays the same process. The program that
            // reported before is gone, so the new one doesn't wait until its report is old.
            let moved = |p: &Presence| {
                new_request
                    && p.instance != req.instance
                    && p.subject == subject
                    && p.pid == pid
                    && p.process_birth.as_deref() == Some(&birth)
            };
            // Keep stale enrollments while their task is still bound so hook_policy and
            // synchronize never mistake a stale, restricted, or PID-recycled session for an
            // unregistered launch. Prune stale entries once the task exits or rebinds.
            let still_bound = |p: &Presence| {
                tasks
                    .by_id(&p.subject.task_id)
                    .is_some_and(|t| binding(state, t).is_ok_and(|(s, _)| s == p.subject))
            };
            sessions
                .retain(|_, p| (now.duration_since(p.seen) < FRESH || still_bound(p)) && !moved(p));
            if sessions.len() >= MAX_LIVE && !sessions.contains_key(&subject.session_id) {
                return Err(Error::TOO_MANY_REQUESTS);
            }
            let (revision, enabled) = db
                .session_approval(&subject)
                .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
            if !new_request
                && sessions
                    .get(&subject.session_id)
                    .is_none_or(|p| now.duration_since(p.seen) >= FRESH)
            {
                return Err(Error::NOT_FOUND);
            }
            let slot = sessions.entry(subject.session_id.clone());
            if matches!(&slot, std::collections::hash_map::Entry::Vacant(_)) {
                state.approval_controls().1.notify_waiters();
            }
            let live = slot.or_insert_with(|| Presence {
                subject: subject.clone(),
                instance: req.instance.clone(),
                pid,
                process_birth: Some(birth.clone()),
                limits: req.limits,
                sequence: 0,
                offered: 0,
                applied: None,
                seen: now,
                asks: false,
                wake: watch::channel(()).0,
                input: None,
                prompt: watch::channel(false).0,
            });
            if live.subject != subject
                || live.pid != pid
                || live.process_birth.as_ref() != Some(&birth)
                || live.instance != req.instance
                || live.limits != req.limits
            {
                return Err(Error::CONFLICT);
            }
            if new_request {
                if req.sequence <= live.sequence {
                    return Err(Error::CONFLICT);
                }
                live.sequence = req.sequence;
                live.seen = now;
                live.applied = req
                    .applied_revision
                    .filter(|r| *r == revision && live.offered == revision);
            } else if req.sequence != live.sequence {
                // A delayed long poll cannot overwrite a newer acknowledgment after reconnection.
                return Err(Error::CONFLICT);
            }
            live.offered = revision;
            let status = live.status(revision, enabled);
            let asks = std::mem::take(&mut live.asks);
            let watch = (new_request && status.applied && !asks).then(|| live.wake.subscribe());
            Ok((status, watch))
        })
        .ok_or(Error::NOT_FOUND)?
}

fn sync_principal(
    guard: &Guard,
    headers: &HeaderMap,
    peer: Option<Peer>,
) -> Result<Option<String>, Error> {
    match guard.authenticated_writer(headers, peer) {
        Ok(Writer::Wrapper { session }) => Ok(Some(session)),
        // A restarted managed host may have rotated its wrapper credentials.
        // The exact registered OS process must still own this connection.
        Ok(Writer::Person) => Ok(None),
        Ok(_) => Err(Error::FORBIDDEN),
        Err((code, _)) => Err(code),
    }
}

async fn sync(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let peer = peer.map(|p| p.0.0);
    let principal = match sync_principal(&guard, &headers, peer) {
        Ok(principal) => principal,
        Err(code) => return response(Err(code)),
    };
    let req: Synchronize = match serde_json::from_slice(&body) {
        Ok(s) => s,
        Err(_) => return Error::BAD_REQUEST.into_response(),
    };
    if req.sequence == 0
        || principal.as_ref().is_some_and(|s| &req.session_id != s)
        || !valid_instance(&req.instance)
    {
        return Error::FORBIDDEN.into_response();
    }
    let poll = |wait| {
        let state = state.clone();
        let req = req.clone();
        crate::blocking::run(move || synchronize(&state, peer, &req, wait))
    };
    let first = poll(true).await.unwrap_or(Err(Error::SERVICE_UNAVAILABLE));
    let result = match first {
        Ok((_, Some(mut changed))) => {
            let mut closing = state.event_log().closing();
            tokio::select! {
                biased;
                _ = closing.wait_for(|closing| *closing) => return response(Err(Error::SERVICE_UNAVAILABLE)),
                _ = tokio::time::timeout(WATCH, changed.changed()) => {}
            }
            poll(false).await.unwrap_or(Err(Error::SERVICE_UNAVAILABLE))
        }
        result => result,
    };
    response(result.and_then(|(status, _)| {
        // The daemon can revoke a credential while this connection waits for a change.
        if state.event_log().is_closing() {
            return Err(Error::SERVICE_UNAVAILABLE);
        }
        if sync_principal(&guard, &headers, peer)? == principal {
            Ok(status)
        } else {
            Err(Error::FORBIDDEN)
        }
    }))
}

#[cfg(test)]
pub(crate) fn test_prompt_request(
    state: &DaemonState,
    session: &vapor_proto::SessionId,
) -> watch::Receiver<()> {
    state.approval_controls().0.lock().unwrap()[&session.0]
        .wake
        .subscribe()
}

#[cfg(test)]
pub(crate) fn register_test_wrapper(state: &DaemonState, session: &vapor_proto::SessionId) {
    let request = Synchronize {
        sequence: 1,
        session_id: session.0.clone(),
        instance: "c".repeat(32),
        limits: Limits {
            permissions: vapor_proto::session_approval::PermissionMode::Review,
            launch_questions: false,
            transient_retries: true,
        },
        applied_revision: None,
    };
    synchronize(
        state,
        Some(Peer::Process(std::process::id())),
        &request,
        true,
    )
    .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_core::RoutingPolicy;
    use vapor_proto::{
        AccountId, AdoptSessionRequest, ProviderKind, SessionId, session_approval::PermissionMode,
    };

    async fn adopted(state: &DaemonState, session: &str) -> vapor_proto::TaskRecord {
        state
            .adopt_session(AdoptSessionRequest {
                pid: std::process::id(),
                host_id: Some(state.host_id().clone()),
                session_id: SessionId(session.into()),
                account_id: AccountId("claude:fixture".into()),
                provider: ProviderKind::Claude,
                cwd: "/fixture".into(),
                rex_session: None,
                rex_block: None,
                native_session_id: None,
            })
            .await
            .unwrap()
    }

    // A new daemon can issue the hook's credential before the wrapper reports
    // its launch settings. Bind the review to that first report.
    #[tokio::test(start_paused = true)]
    async fn a_claude_hook_waits_for_its_wrapper_after_a_restart() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let task = adopted(&state, "hook").await;
        let (subject, pid) = binding(&state, &task).unwrap();
        let store = state.vapor_store().unwrap();
        let controls = state.approval_controls();
        let review = controls.begin_hook(&store, &subject, task.pid, ProviderKind::Claude);
        tokio::pin!(review);
        assert!(futures_util::poll!(&mut review).is_pending());

        let req = Synchronize {
            sequence: 1,
            session_id: subject.session_id.clone(),
            instance: "1".repeat(32),
            limits: Limits {
                permissions: PermissionMode::Auto,
                launch_questions: true,
                transient_retries: true,
            },
            applied_revision: None,
        };
        synchronize(&state, Some(Peer::Process(pid)), &req, true).unwrap();
        let std::task::Poll::Ready(Ok(policy)) = futures_util::poll!(&mut review) else {
            panic!("the first poll should let the hook proceed");
        };
        assert_eq!(policy.instance, Some(req.instance));
        assert_eq!(controls.hook_policy(&store, &subject, task.pid), Ok(policy));
    }

    #[tokio::test(start_paused = true)]
    async fn turning_approval_back_on_does_not_revive_a_waiting_hook() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let task = adopted(&state, "waiting").await;
        let (subject, _) = binding(&state, &task).unwrap();
        let store = state.vapor_store().unwrap();
        let controls = state.approval_controls();
        let review = controls.begin_hook(&store, &subject, task.pid, ProviderKind::Claude);
        tokio::pin!(review);
        assert!(futures_util::poll!(&mut review).is_pending());
        for enabled in [false, true] {
            let (revision, _) = store.session_approval(&subject).unwrap();
            store
                .change_session_approval(&subject, revision, enabled)
                .unwrap()
                .unwrap();
        }
        assert_eq!(review.await, Err(Error::CONFLICT));
    }

    #[tokio::test]
    async fn a_session_that_moved_to_a_new_release_is_heard_at_once() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let task = adopted(&state, "moved").await;
        let (subject, pid) = binding(&state, &task).unwrap();
        let owner = Some(Peer::Process(pid));
        let mut before = Synchronize {
            sequence: 1,
            session_id: subject.session_id.clone(),
            instance: "1".repeat(32),
            limits: Limits {
                permissions: PermissionMode::Auto,
                launch_questions: true,
                transient_retries: true,
            },
            applied_revision: None,
        };
        let revision = synchronize(&state, owner, &before, true)
            .unwrap()
            .0
            .revision;
        before.sequence += 1;
        before.applied_revision = Some(revision);
        assert!(synchronize(&state, owner, &before, true).unwrap().0.applied);

        // The new program counts from the start, and its limits can differ.
        let mut after = Synchronize {
            sequence: 1,
            instance: "2".repeat(32),
            limits: Limits {
                launch_questions: false,
                ..before.limits
            },
            ..before.clone()
        };
        let first = synchronize(&state, owner, &after, true).unwrap().0;
        assert!(!first.applied, "it has yet to hear the setting");
        assert!(matches!(
            synchronize(&state, owner, &before, false),
            Err(Error::CONFLICT)
        ));
        after.sequence += 1;
        assert!(synchronize(&state, owner, &after, true).unwrap().0.applied);
        let store = state.vapor_store().unwrap();
        let controls = state.approval_controls();
        let policy = controls.hook_policy(&store, &subject, Some(pid)).unwrap();
        assert_eq!(policy.instance, Some(after.instance));
    }

    #[tokio::test]
    async fn only_the_serving_wrapper_can_ack_the_actual_revision_and_binding() {
        use crate::inbox::Queued;

        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let pid = std::process::id();
        let task = adopted(&state, "fixture-wrapper").await;
        let (subject, _) = binding(&state, &task).unwrap();
        let mut req = Synchronize {
            sequence: 1,
            session_id: subject.session_id.clone(),
            instance: "1".repeat(32),
            limits: Limits {
                permissions: PermissionMode::Review,
                launch_questions: false,
                transient_retries: true,
            },
            applied_revision: Some(1),
        };
        let owner = Some(Peer::Process(pid));
        assert!(matches!(
            synchronize(&state, None, &req, true),
            Err(Error::FORBIDDEN)
        ));
        assert!(matches!(
            synchronize(&state, Some(Peer::Process(pid + 1)), &req, true),
            Err(Error::FORBIDDEN)
        ));
        assert!(!synchronize(&state, owner, &req, true).unwrap().0.applied);
        req.sequence += 1;
        let (status, wake) = synchronize(&state, owner, &req, true).unwrap();
        assert!(status.applied);
        let mut wake = wake.unwrap();
        let question = vapor_store::shepherd::InboxMessageMeta {
            delivery_mode: vapor_proto::MessageDeliveryMode::BtwSideChat,
            ..Default::default()
        };
        assert_eq!(
            state
                .queue_session_message_with_meta(&task.id, "msg/q", "Status?", question.clone())
                .unwrap(),
            Queued::Queued
        );
        assert!(
            wake.has_changed().unwrap(),
            "a new side question must wake the recipient"
        );
        wake.borrow_and_update();
        assert_eq!(
            state
                .queue_session_message_with_meta(&task.id, "msg/q", "Status?", question)
                .unwrap(),
            Queued::AlreadyQueued
        );
        assert!(
            !wake.has_changed().unwrap(),
            "a duplicate cannot wake it again"
        );
        let db = state.vapor_store().unwrap();
        assert_eq!(
            db.change_session_approval(&subject, 1, false).unwrap(),
            Some((2, false))
        );
        let last_request = req.clone();
        req.sequence += 1;
        let off = synchronize(&state, owner, &req, true).unwrap().0;
        assert!(!off.applied && !off.enabled);
        req.instance = "2".repeat(32);
        assert!(matches!(
            synchronize(&state, owner, &req, false),
            Err(Error::CONFLICT)
        ));
        req.instance = "1".repeat(32);
        req.sequence += 1;
        req.applied_revision = Some(2);
        assert!(synchronize(&state, owner, &req, true).unwrap().1.is_some());
        assert!(matches!(
            synchronize(&state, owner, &last_request, false),
            Err(Error::CONFLICT)
        ));
        assert!(synchronize(&state, owner, &req, false).unwrap().0.applied);
        let prior_change = Change {
            subject: subject.clone(),
            instance: req.instance.clone(),
            seen_revision: 2,
            enabled: true,
        };
        let rebound = state
            .attach_task(
                &task.id,
                vapor_proto::AttachTaskRequest {
                    pid,
                    host_id: Some(state.host_id().clone()),
                    session_id: SessionId("replacement".into()),
                    account_id: AccountId("claude:fixture".into()),
                    rex_block: None,
                    native_session_id: None,
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rebound.created_at_secs, task.created_at_secs);
        assert_eq!(
            person_setting(&state, &subject, Some(&prior_change)),
            Err(Error::NOT_FOUND)
        );
        let (new_subject, _) = binding(&state, &rebound).unwrap();
        assert_eq!(db.session_approval(&new_subject).unwrap(), (2, false));
        req.session_id = "unrelated-wrapper".into();
        assert!(matches!(
            synchronize(&state, owner, &req, true),
            Err(Error::NOT_FOUND)
        ));
    }

    #[tokio::test]
    async fn a_recycled_process_cannot_report_or_change_a_live_approval_choice() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let pid = std::process::id();
        let task = adopted(&state, "approval-process").await;
        let (subject, _) = binding(&state, &task).unwrap();
        let mut req = Synchronize {
            sequence: 1,
            session_id: subject.session_id.clone(),
            instance: "c".repeat(32),
            limits: Limits {
                permissions: PermissionMode::Auto,
                launch_questions: true,
                transient_retries: true,
            },
            applied_revision: None,
        };
        let store = state.vapor_store().unwrap();
        // Before first enrollment, an absent or dead process cannot own a decision.
        for missing in [None, Some(u32::MAX)] {
            assert!(
                state
                    .approval_controls()
                    .hook_policy(&store, &subject, missing)
                    .is_err()
            );
        }
        assert!(
            state
                .approval_controls()
                .hook_policy(&store, &subject, task.pid)
                .is_ok()
        );
        let peer = Some(Peer::Process(pid));
        let first = synchronize(&state, peer, &req, true).unwrap().0;
        req.sequence += 1;
        req.applied_revision = Some(first.revision);
        let confirmed = synchronize(&state, peer, &req, true).unwrap().0;
        assert!(confirmed.applied && confirmed.enabled);
        assert_eq!(
            state
                .approval_controls()
                .hook_policy(&store, &subject, task.pid),
            Ok(HookPolicy {
                revision: confirmed.revision,
                birth: vapor_os::peer::process_birth(pid).unwrap(),
                instance: Some(req.instance.clone())
            })
        );
        let change = Change {
            subject: subject.clone(),
            instance: req.instance.clone(),
            seen_revision: confirmed.revision,
            enabled: false,
        };
        // Model stale host state while every client-supplied field and the PID match.
        for birth in [Some("earlier process".to_string()), None] {
            state
                .approval_controls()
                .0
                .lock()
                .unwrap()
                .get_mut(&subject.session_id)
                .unwrap()
                .process_birth = birth;
            assert!(
                state
                    .approval_controls()
                    .hook_policy(&store, &subject, task.pid)
                    .is_err()
            );
            assert_eq!(
                person_setting(&state, &subject, None),
                Err(Error::NOT_FOUND)
            );
            assert_eq!(
                person_setting(&state, &subject, Some(&change)),
                Err(Error::NOT_FOUND)
            );
            assert!(matches!(
                synchronize(&state, peer, &req, false),
                Err(Error::CONFLICT)
            ));
            let next = Synchronize {
                sequence: req.sequence + 1,
                ..req.clone()
            };
            assert!(matches!(
                synchronize(&state, peer, &next, true),
                Err(Error::CONFLICT)
            ));
            assert_eq!(
                store.session_approval(&subject).unwrap(),
                (confirmed.revision, true)
            );
        }
    }

    #[tokio::test]
    async fn stale_or_restricted_enrollment_is_not_evicted_by_another_sessions_sync() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let pid = std::process::id();
        let owner = Some(Peer::Process(pid));
        let store = state.vapor_store().unwrap();

        // Restricted (Review) session enrolls, then goes stale (> FRESH).
        let restricted_task = adopted(&state, "restricted-stale").await;
        let (restricted_subject, _) = binding(&state, &restricted_task).unwrap();
        let restricted_req = Synchronize {
            sequence: 5,
            session_id: restricted_subject.session_id.clone(),
            instance: "1".repeat(32),
            limits: Limits {
                permissions: PermissionMode::Review,
                launch_questions: false,
                transient_retries: true,
            },
            applied_revision: None,
        };
        synchronize(&state, owner, &restricted_req, true).unwrap();
        assert_eq!(
            state
                .approval_controls()
                .hook_policy(&store, &restricted_subject, restricted_task.pid),
            Err(Error::CONFLICT)
        );

        // Auto session enrolls with an older process birth (simulating PID recycling) and goes stale.
        let recycled_task = adopted(&state, "recycled-stale").await;
        let (recycled_subject, _) = binding(&state, &recycled_task).unwrap();
        let recycled_req = Synchronize {
            sequence: 3,
            session_id: recycled_subject.session_id.clone(),
            instance: "2".repeat(32),
            limits: Limits {
                permissions: PermissionMode::Auto,
                launch_questions: true,
                transient_retries: true,
            },
            applied_revision: None,
        };
        synchronize(&state, owner, &recycled_req, true).unwrap();

        // Backdate both enrollments past FRESH and simulate PID recycling on recycled_task.
        {
            let mut sessions = state.approval_controls().0.lock().unwrap();
            let old = Instant::now() - FRESH - Duration::from_secs(1);
            sessions
                .get_mut(&restricted_subject.session_id)
                .unwrap()
                .seen = old;
            let recycled = sessions.get_mut(&recycled_subject.session_id).unwrap();
            recycled.seen = old;
            recycled.process_birth = Some("earlier-process-birth".into());
        }

        // An unrelated session syncs; this must NOT evict still-live stale/restricted entries.
        let other_task = adopted(&state, "other-active").await;
        let (other_subject, _) = binding(&state, &other_task).unwrap();
        let other_req = Synchronize {
            sequence: 1,
            session_id: other_subject.session_id.clone(),
            instance: "3".repeat(32),
            limits: Limits {
                permissions: PermissionMode::Auto,
                launch_questions: true,
                transient_retries: true,
            },
            applied_revision: None,
        };
        synchronize(&state, owner, &other_req, true).unwrap();

        // Restricted stale session must STILL fail closed (never mistaken for unregistered launch).
        assert_eq!(
            state
                .approval_controls()
                .hook_policy(&store, &restricted_subject, restricted_task.pid),
            Err(Error::CONFLICT)
        );
        // Replaying an older sequence number on the stale session must still be rejected.
        let replay = Synchronize {
            sequence: 1,
            ..restricted_req.clone()
        };
        assert_eq!(
            synchronize(&state, owner, &replay, true).err(),
            Some(Error::CONFLICT)
        );
        // A delayed long-poll continuation on a stale session must be rejected with NOT_FOUND.
        assert_eq!(
            synchronize(&state, owner, &restricted_req, false).err(),
            Some(Error::NOT_FOUND)
        );

        // Recycled PID must STILL fail closed for BOTH hook_policy AND fresh synchronize.
        assert_eq!(
            state
                .approval_controls()
                .hook_policy(&store, &recycled_subject, recycled_task.pid),
            Err(Error::CONFLICT)
        );
        let hijack = Synchronize {
            sequence: 4,
            ..recycled_req.clone()
        };
        assert_eq!(
            synchronize(&state, owner, &hijack, true).err(),
            Some(Error::CONFLICT)
        );

        // The genuine live restricted wrapper can still reconnect with a higher sequence.
        let resume = Synchronize {
            sequence: 6,
            ..restricted_req
        };
        assert!(synchronize(&state, owner, &resume, true).is_ok());
        // Still restricted, so hook_policy remains CONFLICT.
        assert_eq!(
            state
                .approval_controls()
                .hook_policy(&store, &restricted_subject, restricted_task.pid),
            Err(Error::CONFLICT)
        );

        // Once a task is rebound (session replaced), its old stale entry IS pruned on next sync.
        {
            let mut sessions = state.approval_controls().0.lock().unwrap();
            sessions
                .get_mut(&restricted_subject.session_id)
                .unwrap()
                .seen = Instant::now() - FRESH - Duration::from_secs(1);
        }
        state
            .attach_task(
                &restricted_task.id,
                vapor_proto::AttachTaskRequest {
                    pid,
                    host_id: Some(state.host_id().clone()),
                    session_id: SessionId("restricted-replaced".into()),
                    account_id: AccountId("claude:fixture".into()),
                    rex_block: None,
                    native_session_id: None,
                },
            )
            .await
            .unwrap()
            .unwrap();
        let other_next = Synchronize {
            sequence: 2,
            ..other_req
        };
        synchronize(&state, owner, &other_next, true).unwrap();
        assert!(
            !state
                .approval_controls()
                .0
                .lock()
                .unwrap()
                .contains_key(&restricted_subject.session_id)
        );
    }
}
