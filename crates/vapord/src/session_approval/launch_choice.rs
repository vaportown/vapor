// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Record a fixed observation from the currently enrolled local wrapper. These
//! receipts describe an existing key decision and grant no permission to send one.

use super::*;
use vapor_events::{DAEMON_SOURCE, Draft, Origin, Refs};
use vapor_proto::session_approval::{
    LaunchChoicePhase as Phase, LaunchChoiceReceipt, MAX_LAUNCH_CHOICES,
};

pub(super) async fn record(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let peer = peer.map(|p| p.0.0);
    let Ok(Writer::Wrapper { session }) = guard.authenticated_writer(&headers, peer) else {
        return Error::FORBIDDEN;
    };
    let Ok(receipt) = serde_json::from_slice::<LaunchChoiceReceipt>(&body) else {
        return Error::BAD_REQUEST;
    };
    if receipt.session_id != session
        || !valid_instance(&receipt.instance)
        || !(1..=MAX_LAUNCH_CHOICES).contains(&receipt.ordinal)
    {
        return Error::FORBIDDEN;
    }
    crate::blocking::run(move || {
        observe_current(&state, peer, &receipt, || {
            matches!(guard.authenticated_writer(&headers, peer), Ok(Writer::Wrapper {session: s}) if s == session)
        })
    })
    .await
    .unwrap_or(Err(Error::SERVICE_UNAVAILABLE))
    .unwrap_or_else(|status| status)
}

/// Whether the request's token is still the wrapper's own. This runs while the table of the
/// sessions is locked for reading, and must not lock it again: a change that waits between the
/// two would stop both, and then everybody else.
#[cfg(test)]
fn still_its_token(guard: &Guard, headers: &HeaderMap, session: &str) -> bool {
    matches!(guard.token_writer(headers), Ok(Writer::Wrapper { session: s }) if s == session)
}

fn observe_current(
    state: &DaemonState,
    peer: Option<Peer>,
    receipt: &LaunchChoiceReceipt,
    still_authorized: impl FnOnce() -> bool,
) -> Result<StatusCode, Error> {
    let session = &receipt.session_id;
    let task = state.task_id_for_session(session).ok_or(Error::NOT_FOUND)?;
    let caller = peer_pid(state, &task, peer)?;
    let db = state
        .vapor_store()
        .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
    state
        .with_approval_task(&task, |task| {
            let (subject, pid) = binding(state, task)?;
            let sessions = state
                .approval_controls()
                .0
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let live = sessions.get(session).ok_or(Error::NOT_FOUND)?;
            if pid != caller
                || live.pid != pid
                || live.subject != subject
                || &subject.session_id != session
                || live.instance != receipt.instance
                || live.seen.elapsed() >= FRESH
                || !still_authorized()
            {
                return Err(Error::FORBIDDEN);
            }
            let birth = vapor_os::peer::process_birth(caller).ok_or(Error::FORBIDDEN)?;
            if live.process_birth.as_deref() != Some(&birth) {
                return Err(Error::FORBIDDEN);
            }
            append(state, &db, &subject, caller, &birth, receipt)
        })
        .ok_or(Error::NOT_FOUND)?
}

fn append(
    state: &DaemonState,
    db: &vapor_store::VaporStore,
    subject: &Subject,
    pid: u32,
    birth: &str,
    receipt: &LaunchChoiceReceipt,
) -> Result<StatusCode, Error> {
    // The live wrapper lock serializes this decision with every other receipt
    // from that process. The event store keeps producer IDs across restarts.
    let kind = serde_json::to_value(receipt.kind).map_err(|_| Error::BAD_REQUEST)?;
    let name = kind.as_str().ok_or(Error::BAD_REQUEST)?;
    // Two distinct wrappers can intentionally choose the same instance string.
    // Only the authenticated host/session pair may contribute to this lifecycle.
    use sha2::{Digest, Sha256};
    let owner = serde_json::to_vec(&(subject, pid, birth, &receipt.instance))
        .map_err(|_| Error::BAD_REQUEST)?;
    let id = format!("{:x}.{}.{name}", Sha256::digest(owner), receipt.ordinal);
    let event_id = |phase| {
        let name = serde_json::to_value(phase).ok()?;
        Some(format!("launch-choice/{id}/{}", name.as_str()?))
    };
    let known = |phase| {
        db.event_id_known(DAEMON_SOURCE, &event_id(phase).ok_or(Error::BAD_REQUEST)?)
            .map_err(|_| Error::SERVICE_UNAVAILABLE)
    };
    if known(receipt.phase)? {
        return Ok(Error::NO_CONTENT);
    }
    let presented = known(Phase::Presented)?;
    let written = known(Phase::InputWritten)?;
    for terminal in [
        Phase::ClientAdvanced,
        Phase::Withdrawn,
        Phase::OutcomeUnknown,
    ] {
        if known(terminal)? {
            return Err(Error::CONFLICT);
        }
    }
    let allowed = match receipt.phase {
        Phase::Presented => !presented,
        Phase::WaitingForPerson | Phase::InputWritten | Phase::Withdrawn => presented && !written,
        Phase::ClientAdvanced => written,
        Phase::OutcomeUnknown => presented,
    };
    if !allowed {
        return Err(Error::CONFLICT);
    }
    let event = Draft {
        event_type: "approval.launch.observed",
        subject: vapor_events::Subject::new("approval", &id).map_err(|_| Error::BAD_REQUEST)?,
        time: None,
        refs: Refs {
            session: Some(receipt.session_id.clone()),
            ..Default::default()
        },
        data: serde_json::json!({"wrapper_session":receipt.session_id,"choice_id":id,"kind":kind,"phase":receipt.phase}),
    };
    let mut record = vapor_events::Append::built_in(
        event,
        &state.host_id().0,
        Origin::INTERNAL,
        crate::events_v2::now(),
    )
    .map_err(|_| Error::BAD_REQUEST)?;
    record.id = event_id(receipt.phase);
    let result = db
        .append_events_until(&[record], Some(&state.event_log().deadline()))
        .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
    if let Some(event) = result.into_iter().flatten().next() {
        state.event_log().note_head(event.seq);
    }
    Ok(Error::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::session_approval::LaunchChoiceKind;

    #[tokio::test]
    async fn reattaching_a_new_process_with_the_old_client_identity_cannot_finish_its_choice() {
        use std::process::{Command, Stdio};
        use vapor_proto::{
            AccountId, AdoptSessionRequest, AttachTaskRequest, ProviderKind, SessionId,
        };
        let pid = std::process::id();
        if vapor_os::peer::process_birth(pid).is_none() {
            return;
        }
        // stdin is a private pipe. The child exits on EOF, including test unwinding.
        let mut first = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let first_pid = first.id();
        let session = SessionId("fixture-wrapper".into());
        let account = AccountId("fixture-harness".into());
        let state = DaemonState::new(vapor_core::RoutingPolicy::default(), None, None);
        let task = state
            .adopt_session(AdoptSessionRequest {
                pid: first_pid,
                host_id: Some(state.host_id().clone()),
                session_id: session.clone(),
                account_id: account.clone(),
                provider: ProviderKind::Claude,
                cwd: "/fixture".into(),
                rex_session: None,
                rex_block: None,
                native_session_id: None,
            })
            .await
            .unwrap();
        let request = Synchronize {
            sequence: 1,
            session_id: session.0.clone(),
            instance: "1".repeat(32),
            limits: Limits {
                permissions: vapor_proto::session_approval::PermissionMode::Off,
                launch_questions: true,
                transient_retries: false,
            },
            applied_revision: None,
        };
        let emit = |pid, phase| {
            let receipt = LaunchChoiceReceipt {
                session_id: session.0.clone(),
                instance: request.instance.clone(),
                ordinal: 1,
                kind: LaunchChoiceKind::FolderTrust,
                phase,
            };
            observe_current(&state, Some(Peer::Process(pid)), &receipt, || true)
        };
        synchronize(&state, Some(Peer::Process(first_pid)), &request, true).unwrap();
        assert_eq!(emit(first_pid, Phase::Presented), Ok(Error::NO_CONTENT));
        assert_eq!(emit(first_pid, Phase::InputWritten), Ok(Error::NO_CONTENT));
        state.approval_controls().0.lock().unwrap().clear();
        synchronize(&state, Some(Peer::Process(first_pid)), &request, true).unwrap();
        assert_eq!(emit(first_pid, Phase::InputWritten), Ok(Error::NO_CONTENT));
        drop(first.stdin.take());
        assert!(first.wait().unwrap().success());
        state
            .attach_task(
                &task.id,
                AttachTaskRequest {
                    pid,
                    host_id: Some(state.host_id().clone()),
                    session_id: session.clone(),
                    account_id: account,
                    rex_block: None,
                    native_session_id: None,
                },
            )
            .await
            .unwrap()
            .unwrap();
        state.approval_controls().0.lock().unwrap().clear();
        synchronize(&state, Some(Peer::Process(pid)), &request, true).unwrap();
        assert_eq!(emit(pid, Phase::ClientAdvanced), Err(Error::CONFLICT));
        assert_eq!(
            emit(first_pid, Phase::ClientAdvanced),
            Err(Error::FORBIDDEN)
        );
        assert_eq!(emit(pid, Phase::Presented), Ok(Error::NO_CONTENT));
    }

    #[tokio::test]
    async fn a_receipt_is_recorded_while_a_change_to_the_sessions_waits() {
        use vapor_proto::{AccountId, AdoptSessionRequest, ProviderKind, SessionId};
        let pid = std::process::id();
        if vapor_os::peer::process_birth(pid).is_none() {
            return;
        }
        let session = SessionId("fixture-wrapper".into());
        let state = DaemonState::new(vapor_core::RoutingPolicy::default(), None, None);
        state
            .adopt_session(AdoptSessionRequest {
                pid,
                host_id: Some(state.host_id().clone()),
                session_id: session.clone(),
                account_id: AccountId("fixture-harness".into()),
                provider: ProviderKind::Claude,
                cwd: "/fixture".into(),
                rex_session: None,
                rex_block: None,
                native_session_id: None,
            })
            .await
            .unwrap();
        let request = Synchronize {
            sequence: 1,
            session_id: session.0.clone(),
            instance: "1".repeat(32),
            limits: Limits {
                permissions: vapor_proto::session_approval::PermissionMode::Off,
                launch_questions: true,
                transient_retries: false,
            },
            applied_revision: None,
        };
        let peer = Some(Peer::Process(pid));
        synchronize(&state, peer, &request, true).unwrap();
        let (token, _) = state.tokens().issue(&session.0, "report").unwrap().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
        let guard = Guard::new(state.clone(), crate::events_v2::HostRule::Socket, None);
        assert!(guard.authenticated_writer(&headers, peer).is_ok());
        let receipt = LaunchChoiceReceipt {
            session_id: session.0.clone(),
            instance: request.instance.clone(),
            ordinal: 1,
            kind: LaunchChoiceKind::FolderTrust,
            phase: Phase::Presented,
        };
        let (done, recorded) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = observe_current(&state, peer, &receipt, || {
                let changes = state.clone();
                std::thread::spawn(move || drop(changes.hold_tasks()));
                // Nobody else may read once the change waits.
                while state.tasks_can_be_read() {
                    std::thread::yield_now();
                }
                still_its_token(&guard, &headers, &session.0)
            });
            let _ = done.send(result);
        });
        let recorded = recorded.recv_timeout(std::time::Duration::from_secs(20));
        let recorded = recorded.expect("the receipt waits for a lock that it holds");
        assert_eq!(recorded, Ok(Error::NO_CONTENT));
    }

    #[test]
    fn receipts_are_scoped_monotonic_and_duplicate_observations_are_idempotent() {
        let state = DaemonState::new(vapor_core::RoutingPolicy::default(), None, None);
        let db = state.vapor_store().unwrap();
        let observe = |session: &str, pid, birth, phase| {
            append(
                &state,
                &db,
                &Subject {
                    host_id: state.host_id().0.clone(),
                    task_id: "fixture-task".into(),
                    created_at_secs: 100,
                    session_id: session.into(),
                },
                pid,
                birth,
                &LaunchChoiceReceipt {
                    session_id: session.into(),
                    instance: "1".repeat(32),
                    ordinal: 1,
                    kind: LaunchChoiceKind::FolderTrust,
                    phase,
                },
            )
        };
        assert_eq!(
            observe("a", 100, "first", Phase::ClientAdvanced),
            Err(Error::CONFLICT)
        );
        for phase in [
            Phase::Presented,
            Phase::WaitingForPerson,
            Phase::InputWritten,
            Phase::ClientAdvanced,
        ] {
            assert_eq!(observe("a", 100, "first", phase), Ok(Error::NO_CONTENT));
            assert_eq!(observe("a", 100, "first", phase), Ok(Error::NO_CONTENT));
        }
        assert_eq!(
            observe("a", 100, "first", Phase::OutcomeUnknown),
            Err(Error::CONFLICT)
        );
        // Separate enrollments may have the exact same session, supplied instance and ordinal.
        // A replacement process, including PID reuse, cannot finish the original choice.
        for (pid, birth) in [(101, "first"), (100, "replacement")] {
            assert_eq!(
                observe("a", pid, birth, Phase::ClientAdvanced),
                Err(Error::CONFLICT)
            );
            assert_eq!(
                observe("a", pid, birth, Phase::Presented),
                Ok(Error::NO_CONTENT)
            );
        }
        assert_eq!(
            observe("b", 200, "second", Phase::InputWritten),
            Err(Error::CONFLICT)
        );
        assert_eq!(
            observe("b", 200, "second", Phase::Presented),
            Ok(Error::NO_CONTENT)
        );
        assert_eq!(
            observe("b", 200, "second", Phase::Withdrawn),
            Ok(Error::NO_CONTENT)
        );
        assert_eq!(
            observe("b", 200, "second", Phase::InputWritten),
            Err(Error::CONFLICT)
        );
    }
}
