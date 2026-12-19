// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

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
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::watch;
use vapor_proto::{
    TaskRecord, TaskState,
    session_approval::{Change, Limits, Status, Subject, Synchronize, valid_instance},
};

mod checkpoint;
mod enrollment;
pub(crate) mod input;

const WATCH: Duration = Duration::from_secs(10);
const FRESH: Duration = Duration::from_secs(30);
const MAX_LIVE: usize = 512;
type Error = StatusCode;

#[derive(Default)]
pub(crate) struct Sessions(Mutex<HashMap<String, Presence>>);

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
    wake: watch::Sender<()>,
    input: Option<input::Offer>,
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
        .route(
            "/session-approval/mission-checkpoint",
            post(checkpoint::claim),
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

/// The task read lock must cover both this check and the requested operation.
pub(crate) fn live_wrapper_pid(
    state: &DaemonState,
    task: &TaskRecord,
    subject: &Subject,
) -> Option<u32> {
    let (bound, pid) = binding(state, task).ok()?;
    if bound != *subject || task.facets.contains_key("vapor.mission") {
        return None;
    }
    let birth = vapor_os::peer::process_birth(pid)?;
    let sessions = state.approval_controls().0.lock().ok()?;
    sessions
        .get(&subject.session_id)?
        .matches(subject, pid, &birth)
        .then_some(pid)
}

/// Use the same local process and freshness proof as interactive controls.
/// The caller holds the task read lock while collecting this snapshot.
pub(crate) fn idle_wrapper(state: &DaemonState, task: &TaskRecord) -> Option<(Subject, u32)> {
    if task.state != TaskState::Idle || task.attention.is_some() {
        return None;
    }
    let (subject, _) = binding(state, task).ok()?;
    let pid = live_wrapper_pid(state, task, &subject)?;
    Some((subject, pid))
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

fn peer_pid(state: &DaemonState, id: &str, peer: Option<Peer>) -> Result<u32, Error> {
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
        .with_approval_task(&id, |task| {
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
            sessions.retain(|_, p| now.duration_since(p.seen) < FRESH);
            if sessions.len() >= MAX_LIVE && !sessions.contains_key(&subject.session_id) {
                return Err(Error::TOO_MANY_REQUESTS);
            }
            let (revision, enabled) = db
                .session_approval(&subject)
                .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
            if !new_request && !sessions.contains_key(&subject.session_id) {
                return Err(Error::NOT_FOUND);
            }
            let slot = sessions.entry(subject.session_id.clone());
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
                wake: watch::channel(()).0,
                input: None,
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
            let watch = (new_request && status.applied).then(|| live.wake.subscribe());
            Ok((status, watch))
        })
        .ok_or(Error::NOT_FOUND)?
}

fn sync_principal(guard: &Guard, headers: &HeaderMap) -> Result<Option<String>, Error> {
    match guard.authenticated_writer(headers) {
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
    let principal = match sync_principal(&guard, &headers) {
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
    let peer = peer.map(|p| p.0.0);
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
        if sync_principal(&guard, &headers)? == principal {
            Ok(status)
        } else {
            Err(Error::FORBIDDEN)
        }
    }))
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

    #[tokio::test]
    async fn only_the_serving_wrapper_can_ack_the_actual_revision_and_binding() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let pid = std::process::id();
        let task = state
            .adopt_session(AdoptSessionRequest {
                pid,
                host_id: Some(state.host_id().clone()),
                session_id: SessionId("fixture-wrapper".into()),
                account_id: AccountId("claude:fixture".into()),
                provider: ProviderKind::Claude,
                cwd: "/fixture".into(),
                rex_session: None,
                rex_block: None,
                native_session_id: None,
            })
            .await
            .unwrap();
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
        assert!(
            state
                .queue_session_message_with_meta(&task.id, "msg/q", "Status?", question.clone())
                .is_ok()
        );
        assert!(
            wake.has_changed().unwrap(),
            "a new side question must wake the recipient"
        );
        wake.borrow_and_update();
        assert!(
            state
                .queue_session_message_with_meta(&task.id, "msg/q", "Status?", question)
                .is_ok()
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
            synchronize(&state, owner, &req, true),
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
        let task = state
            .adopt_session(AdoptSessionRequest {
                pid,
                host_id: Some(state.host_id().clone()),
                session_id: SessionId("approval-process".into()),
                account_id: AccountId("claude:fixture".into()),
                provider: ProviderKind::Claude,
                cwd: "/fixture".into(),
                rex_session: None,
                rex_block: None,
                native_session_id: None,
            })
            .await
            .unwrap();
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
        assert_eq!(live_wrapper_pid(&state, &task, &subject), None);
        let first = synchronize(&state, peer, &req, true).unwrap().0;
        req.sequence += 1;
        req.applied_revision = Some(first.revision);
        let confirmed = synchronize(&state, peer, &req, true).unwrap().0;
        assert!(confirmed.applied && confirmed.enabled);
        assert_eq!(live_wrapper_pid(&state, &task, &subject), Some(pid));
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
            assert_eq!(live_wrapper_pid(&state, &task, &subject), None);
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
}
