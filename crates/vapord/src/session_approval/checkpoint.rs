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
    work: impl FnOnce(&vapor_store::VaporStore, u32, std::time::Instant) -> Result<T, Error>,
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
                || live.applied != Some(revision)
                || live.pid != pid
                || live.subject != subject
                || live.instance != check.instance
                || !live.limits.transient_retries
                || live.seen.elapsed() >= FRESH
            {
                return Err(Error::CONFLICT);
            }
            if task.state == TaskState::Working {
                // A wrapper can observe its empty composer before the next host heartbeat.
                return Err(StatusCode::NO_CONTENT);
            }
            work(&db, pid, live.seen)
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
        recheck: bool,
    ) -> Result<bool, Error> {
        let ctx = self.clone();
        crate::blocking::run(move || {
            if !ctx.authorized() {
                return Err(Error::FORBIDDEN);
            }
            with_current(&ctx.state, ctx.peer, &ctx.check, |db, pid, last_seen| {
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
            })
        })
        .await
        .map_err(|_| Error::SERVICE_UNAVAILABLE)?
    }
}

async fn run(
    state: DaemonState,
    guard: Arc<Guard>,
    peer: Option<Peer>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Claim, Error> {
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
    crate::blocking::run(move || {
        with_current(
            &admitted.state,
            admitted.peer,
            &admitted.check,
            |db, _, _| {
                if db
                    .mission_run(&admitted.state.host_id().0, &admitted.check.run)
                    .map_err(|_| Error::SERVICE_UNAVAILABLE)?
                    .is_some_and(|r| {
                        r.launch_claimed && !r.estimated_settlement && r.checkpoint.is_none()
                    })
                {
                    Ok(())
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
    let bytes = serde_json::to_vec(&(
        &ctx.check.run,
        &ctx.check.instance,
        ctx.check.after_ms,
        &evidence.exchange_id,
        evidence.ended_at_ms,
        &evidence.revision,
    ))
    .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
    let witness = format!("{:x}", Sha256::digest(bytes));
    if ctx.check.witness.as_ref().is_some_and(|v| v != &witness) {
        return Err(Error::CONFLICT);
    }
    let evidence = Arc::new(evidence);
    if !ctx.verify(evidence.clone(), witness.clone(), false).await? {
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
        || !ctx.verify(evidence, witness, true).await?
    {
        return Err(Error::CONFLICT);
    }
    Ok(Claim::Submit)
}
