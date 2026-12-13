// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The wrapper may ask only whether it can remind its present Mission pass about
//! the checkpoint that its admitted instructions already require.

use super::*;
use crate::prompt_history::MissionCompletion;
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use vapor_proto::session_approval::{CheckpointReminder, valid_checkpoint_witness};
use vapor_store::missions::{ReminderCheck, ReminderStep};

fn now_ms() -> Result<u64, Error> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|time| u64::try_from(time.as_millis()).ok())
        .ok_or(Error::SERVICE_UNAVAILABLE)
}

fn with_current<T>(
    state: &DaemonState,
    peer: Option<Peer>,
    check: &CheckpointReminder,
    expected_revision: Option<u32>,
    work: impl FnOnce(&vapor_store::VaporStore, u32, std::time::Instant, u32) -> Result<T, Error>,
) -> Result<T, Error> {
    let id = &check.run;
    let caller = peer_pid(state, id, peer)?;
    let db = state
        .vapor_store()
        .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
    state
        .with_approval_task(id, |task| {
            let (subject, pid) = binding(state, task)?;
            if subject.session_id != *id
                || pid != caller
                || !matches!(task.state, TaskState::Idle | TaskState::Working)
                || task.attention.is_some()
            {
                return Err(Error::CONFLICT);
            }
            let sessions = state
                .approval_controls()
                .0
                .lock()
                .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
            let live = sessions.get(id).ok_or(Error::CONFLICT)?;
            let (revision, enabled) = db
                .session_approval(&subject)
                .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
            if !enabled
                || expected_revision.is_some_and(|expected| expected != revision)
                || live.applied != Some(revision)
                || live.pid != pid
                || live.subject != subject
                || live.instance != check.instance
                || !live.limits.transient_retries
                || live.seen.elapsed() >= FRESH
            {
                return Err(Error::CONFLICT);
            }
            // A recycled PID must not inherit an earlier wrapper's enrollment.
            let birth = vapor_os::peer::process_birth(pid).ok_or(Error::CONFLICT)?;
            if live.process_birth.as_ref() != Some(&birth) {
                return Err(Error::CONFLICT);
            }
            if task.state == TaskState::Working {
                // A wrapper can observe its empty composer before the next host heartbeat.
                return Err(StatusCode::NO_CONTENT);
            }
            work(&db, pid, live.seen, revision)
        })
        .ok_or(Error::NOT_FOUND)?
}

pub(super) async fn claim(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let result = run(state, guard, peer.map(|p| p.0.0), headers, body).await;
    let mut response = match result {
        Ok(Claim::Preview(witness)) => (StatusCode::OK, witness).into_response(),
        Ok(Claim::Submit) => StatusCode::CREATED.into_response(),
        Ok(Claim::NotReady) => StatusCode::NO_CONTENT.into_response(),
        Err(code) => code.into_response(),
    };
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

enum Claim {
    Preview(String),
    Submit,
    NotReady,
}

#[derive(Clone)]
struct Context {
    state: DaemonState,
    guard: Arc<Guard>,
    peer: Option<Peer>,
    headers: HeaderMap,
    check: Arc<CheckpointReminder>,
}

impl Context {
    fn authorized(&self) -> bool {
        !self.state.event_log().is_closing()
            && matches!(self.guard.authenticated_writer(&self.headers), Ok(Writer::Wrapper { session }) if session == self.check.run)
    }

    async fn verify(
        &self,
        evidence: Arc<MissionCompletion>,
        witness: String,
        approval_revision: u32,
        recheck: bool,
    ) -> Result<bool, Error> {
        let ctx = self.clone();
        crate::blocking::run(move || {
            if !ctx.authorized() {
                return Err(Error::FORBIDDEN);
            }
            with_current(
                &ctx.state,
                ctx.peer,
                &ctx.check,
                Some(approval_revision),
                |db, pid, last_seen, _| {
                    let home = ctx.state.effective_home_dir();
                    let host = &ctx.state.host_id().0;
                    let step = if recheck {
                        ReminderStep::Recheck(&witness)
                    } else if ctx.check.witness.is_some() {
                        ReminderStep::Claim(&witness)
                    } else {
                        ReminderStep::Preview
                    };
                    db.checkpoint_reminder(
                        ReminderCheck {
                            host,
                            run: &ctx.check.run,
                            ended_at_ms: evidence.ended_at_ms,
                            step,
                        },
                        || now_ms().map_err(|_| "Clock unavailable".to_owned()),
                        |row| {
                            last_seen.elapsed() < FRESH
                                && ctx.authorized()
                                && evidence.still_current(row, &home, host)
                        },
                        || {
                            vapor_providers::mission_receipts::claim_checkpoint_reminder(
                                &home,
                                &ctx.check.run,
                                pid,
                                &evidence.exchange_id,
                                evidence.ended_at_ms,
                            )
                            .map_err(|e| e.to_string())
                        },
                    )
                    .map_err(|_| Error::SERVICE_UNAVAILABLE)
                },
            )
        })
        .await
        .map_err(|_| Error::SERVICE_UNAVAILABLE)?
    }
}

// A new approval revision invalidates previews even if the same wrapper
// reports the same completion after the person enables approvals again.
fn reminder_witness(
    check: &CheckpointReminder,
    approval_revision: u32,
    exchange_id: &str,
    ended_at_ms: u64,
    source_revision: &str,
) -> Result<String, Error> {
    let bytes = serde_json::to_vec(&(
        &check.run,
        &check.instance,
        check.after_ms,
        approval_revision,
        exchange_id,
        ended_at_ms,
        source_revision,
    ))
    .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
    let witness = format!("{:x}", Sha256::digest(bytes));
    if check.witness.as_ref().is_some_and(|v| v != &witness) {
        return Err(Error::CONFLICT);
    }
    Ok(witness)
}

async fn run(
    state: DaemonState,
    guard: Arc<Guard>,
    peer: Option<Peer>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Claim, Error> {
    if !state.mission_checkpoint_reminders() {
        return Err(Error::NOT_FOUND);
    }
    let check: CheckpointReminder =
        serde_json::from_slice(&body).map_err(|_| Error::BAD_REQUEST)?;
    if !valid_instance(&check.instance)
        || check.after_ms == 0
        || check
            .witness
            .as_deref()
            .is_some_and(|v| !valid_checkpoint_witness(v))
        || vapor_providers::mission_receipts::run_dir(&state.effective_home_dir(), &check.run)
            .is_err()
    {
        return Err(Error::BAD_REQUEST);
    }
    let ctx = Context {
        state,
        guard,
        peer,
        headers,
        check: Arc::new(check),
    };
    if !ctx.authorized() {
        return Err(Error::FORBIDDEN);
    }
    let admitted = ctx.clone();
    let approval_revision = crate::blocking::run(move || {
        with_current(
            &admitted.state,
            admitted.peer,
            &admitted.check,
            None,
            |db, _, _, revision| {
                if db
                    .mission_run(&admitted.state.host_id().0, &admitted.check.run)
                    .map_err(|_| Error::SERVICE_UNAVAILABLE)?
                    .is_some_and(|r| {
                        r.launch_claimed && !r.estimated_settlement && r.checkpoint.is_none()
                    })
                {
                    Ok(revision)
                } else {
                    Err(Error::CONFLICT)
                }
            },
        )
    })
    .await
    .map_err(|_| Error::SERVICE_UNAVAILABLE)??;
    let Some(evidence) = crate::prompt_history::mission_completion(&ctx.state, &ctx.check.run)
        .await
        .map_err(|_| Error::SERVICE_UNAVAILABLE)?
    else {
        return Ok(Claim::NotReady);
    };
    if evidence.ended_at_ms <= ctx.check.after_ms {
        return Ok(Claim::NotReady);
    }
    let witness = reminder_witness(
        &ctx.check,
        approval_revision,
        &evidence.exchange_id,
        evidence.ended_at_ms,
        &evidence.revision,
    )?;
    let evidence = Arc::new(evidence);
    if !ctx
        .verify(evidence.clone(), witness.clone(), approval_revision, false)
        .await?
    {
        return Ok(Claim::NotReady);
    }
    if ctx.check.witness.is_none() {
        return Ok(Claim::Preview(witness));
    }
    // Claim is durable. A source withdrawal or newer turn during authorization
    // consumes the claim and prevents Enter, including after a lost reply.
    let final_evidence = crate::prompt_history::mission_completion(&ctx.state, &ctx.check.run)
        .await
        .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
    if final_evidence.as_ref() != Some(evidence.as_ref())
        || !ctx
            .verify(evidence, witness, approval_revision, true)
            .await?
    {
        return Err(Error::CONFLICT);
    }
    Ok(Claim::Submit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::{
        AccountId, AdoptSessionRequest, AttachTaskRequest, ProviderKind, SessionId,
        session_approval::PermissionMode,
    };

    async fn enrolled() -> Option<(DaemonState, Synchronize)> {
        let pid = std::process::id();
        vapor_os::peer::process_birth(pid)?;
        let state = DaemonState::new(vapor_core::RoutingPolicy::default(), None, None);
        let host_id = Some(state.host_id().clone());
        let account_id = AccountId("claude:fixture".into());
        let task = state
            .adopt_session(AdoptSessionRequest {
                pid,
                host_id: host_id.clone(),
                session_id: SessionId("fixture-wrapper".into()),
                account_id: account_id.clone(),
                provider: ProviderKind::Claude,
                cwd: "/fixture".into(),
                rex_session: None,
                rex_block: None,
                native_session_id: None,
            })
            .await
            .unwrap();
        state
            .attach_task(
                &task.id,
                AttachTaskRequest {
                    pid,
                    host_id,
                    session_id: SessionId(task.id.clone()),
                    account_id,
                    rex_block: None,
                    native_session_id: None,
                },
            )
            .await
            .unwrap()
            .unwrap();
        let peer = Some(Peer::Process(pid));
        let mut req = Synchronize {
            sequence: 1,
            session_id: task.id.clone(),
            instance: "1".repeat(32),
            limits: Limits {
                permissions: PermissionMode::Off,
                launch_questions: false,
                transient_retries: true,
            },
            applied_revision: Some(1),
        };
        synchronize(&state, peer, &req, true).unwrap();
        req.sequence += 1;
        assert!(synchronize(&state, peer, &req, true).unwrap().0.applied);
        Some((state, req))
    }

    // spec[verify approval-request.policy.scoped]
    #[tokio::test]
    async fn turning_approvals_off_and_back_on_invalidates_a_checkpoint_preview() {
        let Some((state, mut req)) = enrolled().await else {
            return;
        };
        let peer = Some(Peer::Process(std::process::id()));
        let mut task = state.get_task(&req.session_id).unwrap();
        task.state = TaskState::Idle;
        let (subject, _) = binding(&state, &task).unwrap();
        state.hold_tasks().upsert(task);
        let mut check = CheckpointReminder {
            run: req.session_id.clone(),
            instance: req.instance.clone(),
            after_ms: 1,
            witness: None,
        };
        // Keep the wrapper, completed exchange, and source revision unchanged.
        let proof = |check: &CheckpointReminder| {
            with_current(&state, peer, check, None, |_, _, _, revision| {
                reminder_witness(check, revision, "constant", 2, "source")
            })
        };
        let admitted = req.applied_revision.unwrap();
        let old = proof(&check).unwrap();
        check.witness = Some(old.clone());
        assert_eq!(proof(&check), Ok(old.clone()));
        for (seen_revision, enabled) in [(1, false), (2, true)] {
            let change = Change {
                subject: subject.clone(),
                instance: req.instance.clone(),
                seen_revision,
                enabled,
            };
            let status = person_setting(&state, &subject, Some(&change)).unwrap();
            assert_eq!(status.revision, seen_revision + 1);
            req.sequence += 1;
            assert!(!synchronize(&state, peer, &req, true).unwrap().0.applied);
            req.sequence += 1;
            req.applied_revision = Some(status.revision);
            assert!(synchronize(&state, peer, &req, true).unwrap().0.applied);
            if !enabled {
                assert_eq!(proof(&check), Err(Error::CONFLICT));
            }
        }
        assert_eq!(proof(&check), Err(Error::CONFLICT));
        // A claim admitted before the toggle must stop before entering storage
        // even if reading the completed exchange finishes after the toggle.
        assert_eq!(
            with_current(&state, peer, &check, Some(admitted), |_, _, _, _| panic!(
                "stale claim reached storage"
            )),
            Err::<(), _>(Error::CONFLICT)
        );
        check.witness = None;
        let fresh = proof(&check).unwrap();
        assert_ne!(fresh, old);
        check.witness = Some(fresh.clone());
        assert_eq!(proof(&check), Ok(fresh));
    }

    #[tokio::test]
    async fn a_reused_pid_cannot_claim_the_enrolled_wrappers_reminder() {
        let Some((state, req)) = enrolled().await else {
            return;
        };
        let peer = Some(Peer::Process(std::process::id()));
        let reminder = CheckpointReminder {
            run: req.session_id.clone(),
            instance: req.instance,
            after_ms: 1,
            witness: None,
        };
        let current = || with_current(&state, peer, &reminder, None, |_, _, _, _| Ok(()));
        // This wrapper is working. It can retry once it returns to an empty prompt.
        assert_eq!(current(), Err(Error::NO_CONTENT));
        for birth in [Some("replaced".to_owned()), None] {
            let mut sessions = state.approval_controls().0.lock().unwrap();
            sessions.get_mut(&req.session_id).unwrap().process_birth = birth;
            drop(sessions);
            assert_eq!(current(), Err(Error::CONFLICT));
        }
    }
}
