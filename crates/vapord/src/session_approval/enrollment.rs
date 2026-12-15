// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! An idle wrapper may have missed the first report's answer or outlived
//! the host. Recover the same roles without replaying a lifecycle event.

use super::*;
use vapor_proto::session_approval::ReportEnrollment;

// spec[impl files.agents.scoped-access]
pub(super) async fn enroll(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    body: Bytes,
) -> Result<Response, Error> {
    if writer != Writer::Person {
        return Err(Error::FORBIDDEN);
    }
    let req: ReportEnrollment = serde_json::from_slice(&body).map_err(|_| Error::BAD_REQUEST)?;
    let pair = crate::blocking::run(move || recover(&state, peer.map(|p| p.0.0), &req))
        .await
        .map_err(|_| Error::SERVICE_UNAVAILABLE)??;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "wrapper_token": pair.0,
            "session_token": pair.1,
        })),
    )
        .into_response())
}

fn recover(
    state: &DaemonState,
    peer: Option<Peer>,
    req: &ReportEnrollment,
) -> Result<(String, String), Error> {
    if !valid_instance(&req.instance)
        || !crate::reports_v2::valid_report_id(&req.report_id)
        || req.session_id.len() > crate::reports_v2::MAX_SESSION_ID
    {
        return Err(Error::BAD_REQUEST);
    }
    let id = state
        .task_id_for_session(&req.session_id)
        .ok_or(Error::NOT_FOUND)?;
    let caller = peer_pid(state, &id, peer)?;
    state
        .with_approval_task(&id, |task| {
            let (subject, pid) = binding(state, task)?;
            if pid != caller
                || !subject.valid()
                || subject.session_id != req.session_id
                || subject.host_id != req.host_id
                || vapor_os::peer::process_birth(pid).as_ref() != Some(&req.birth)
            {
                return Err(Error::FORBIDDEN);
            }
            let sessions = state
                .approval_controls()
                .0
                .lock()
                .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
            if sessions.get(&req.session_id).is_some_and(|current| {
                current.pid != pid
                    || current.subject != subject
                    || current.instance != req.instance
                    || current.process_birth.as_ref() != Some(&req.birth)
            }) {
                return Err(Error::FORBIDDEN);
            }
            if state.event_log().is_closing() {
                return Err(Error::SERVICE_UNAVAILABLE);
            }
            // A live pair can only be returned for the original report ID. A
            // different request cannot replace the serving wrapper's credentials.
            state
                .tokens()
                .issue(&req.session_id, &req.report_id)
                .map_err(|_| Error::SERVICE_UNAVAILABLE)?
                .ok_or(Error::CONFLICT)
        })
        .ok_or(Error::NOT_FOUND)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_core::RoutingPolicy;
    use vapor_proto::{
        AccountId, AdoptSessionRequest, ProviderKind, SessionId, session_approval::PermissionMode,
    };

    // spec[verify files.agents.scoped-access]
    #[tokio::test]
    async fn enrollment_checks_the_live_wrapper_and_never_replaces_a_pair_or_an_off_choice() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let pid = std::process::id();
        let task = state
            .adopt_session(AdoptSessionRequest {
                pid,
                host_id: Some(state.host_id().clone()),
                session_id: SessionId("enrollment-fixture".into()),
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
        let owner = Some(Peer::Process(pid));
        let mut req = ReportEnrollment {
            session_id: subject.session_id.clone(),
            host_id: subject.host_id.clone(),
            instance: "1".repeat(32),
            report_id: "launch-1".to_string(),
            birth: vapor_os::peer::process_birth(pid).unwrap(),
        };
        let input = Bytes::from(serde_json::to_vec(&req).unwrap());
        for writer in [
            Writer::Session {
                session: req.session_id.clone(),
            },
            Writer::Wrapper {
                session: req.session_id.clone(),
            },
        ] {
            assert!(matches!(
                enroll(
                    State(state.clone()),
                    Extension(writer),
                    Some(Extension(ConnectInfo(Peer::Process(pid)))),
                    input.clone()
                )
                .await,
                Err(Error::FORBIDDEN)
            ));
        }
        assert!(matches!(
            enroll(
                State(state.clone()),
                Extension(Writer::Person),
                None,
                Bytes::from_static(b"{}")
            )
            .await,
            Err(Error::BAD_REQUEST)
        ));
        for peer in [None, Some(Peer::Unknown), Some(Peer::Process(pid + 1))] {
            assert!(matches!(recover(&state, peer, &req), Err(Error::FORBIDDEN)));
        }
        req.birth.push('x');
        assert!(matches!(
            recover(&state, owner, &req),
            Err(Error::FORBIDDEN)
        ));
        req.birth.pop();
        req.host_id.push('x');
        assert!(matches!(
            recover(&state, owner, &req),
            Err(Error::FORBIDDEN)
        ));
        req.host_id.pop();
        req.report_id.push('/');
        assert!(matches!(
            recover(&state, owner, &req),
            Err(Error::BAD_REQUEST)
        ));
        req.report_id.pop();

        // An answer lost after the first issuance is recoverable even before
        // the wrapper's first successful approval poll.
        let pair = state
            .tokens()
            .issue(&req.session_id, &req.report_id)
            .unwrap()
            .unwrap();
        assert!(recover(&state, owner, &req).unwrap() == pair);
        let mut poll = Synchronize {
            session_id: req.session_id.clone(),
            instance: req.instance.clone(),
            sequence: 1,
            limits: Limits {
                permissions: PermissionMode::Review,
                launch_questions: false,
                transient_retries: true,
            },
            applied_revision: None,
        };
        assert!(synchronize(&state, owner, &poll, true).unwrap().0.enabled);
        assert_eq!(
            state
                .vapor_store()
                .unwrap()
                .change_session_approval(&subject, 1, false)
                .unwrap(),
            Some((2, false))
        );
        req.instance = "2".repeat(32);
        assert!(matches!(
            recover(&state, owner, &req),
            Err(Error::FORBIDDEN)
        ));
        req.instance = poll.instance.clone();
        req.report_id.push('2');
        assert!(matches!(recover(&state, owner, &req), Err(Error::CONFLICT)));
        req.report_id.pop();
        assert!(recover(&state, owner, &req).unwrap() == pair);
        poll.sequence += 1;
        let off = synchronize(&state, owner, &poll, true).unwrap().0;
        assert_eq!((off.revision, off.enabled, off.applied), (2, false, false));
    }
}
