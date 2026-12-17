// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Host-side dispatch timing. The arrival clock starts at this host. Rex may
//! report its pane after the wrapper has already attached to the task.

use super::{DaemonState, DispatchError};
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use vapor_proto::TaskRecord;
use vapor_store::local_health::{Development, DispatchOutcome, Permit, Sample, Scope};

const MAX_PENDING: usize = 256;
const FOLLOW_FOR: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
pub(super) struct Health {
    writes: crate::blocking::HealthWrites,
    local: OnceLock<Development>,
    pending: Mutex<BTreeMap<String, Flight>>,
}

impl DaemonState {
    pub(crate) fn health_writes(&self) -> &crate::blocking::HealthWrites {
        &self.inner.runtime.health.writes
    }

    pub(crate) fn local_health(&self, local: Option<Development>) {
        if let Some(local) = local {
            let _ = self.inner.runtime.health.local.set(local);
        }
    }

    pub(crate) fn development_permit(&self) -> Option<Permit> {
        self.inner.runtime.health.local.get()?.permit()
    }

    pub(crate) async fn begin_observation(&self) -> Option<Permit> {
        self.inner.runtime.health.permit().await
    }
}

#[derive(Clone)]
struct Attachment {
    at: Instant,
    session: String,
    harness: Option<String>,
}

#[derive(Clone)]
struct Flight {
    arrival: Instant,
    received_at_ms: Option<u64>,
    permit: Permit,
    spawning: Option<Instant>,
    pane: Option<Instant>,
    attached: Option<Attachment>,
    failed: bool,
    returned: bool,
    mission: Option<String>,
}

fn elapsed(start: Instant, end: Instant) -> u64 {
    u64::try_from(end.saturating_duration_since(start).as_millis()).unwrap_or(u64::MAX)
}

impl Flight {
    fn save(&self, task: Option<&str>, outcome: DispatchOutcome, now: Instant) {
        let attachment = self.attached.as_ref();
        let outcome = if attachment.is_some() {
            DispatchOutcome::Attached
        } else if self.failed {
            DispatchOutcome::Failed
        } else {
            outcome
        };
        let scope = Scope {
            mission: self.mission.as_deref(),
            session: attachment.map(|a| a.session.as_str()),
            harness: attachment.and_then(|a| a.harness.as_deref()),
            ..Scope::default()
        };
        self.permit.record(
            scope,
            Sample::Dispatch {
                outcome,
                admission_ms: Some(elapsed(self.arrival, self.spawning.unwrap_or(now))),
                pane_ms: self
                    .spawning
                    .zip(self.pane)
                    .map(|(start, end)| elapsed(start, end)),
                wrapper_ms: attachment.map(|a| elapsed(self.arrival, a.at)),
                // Attachment, an editor redraw, and visible work are not model output.
                received_at_ms: self.received_at_ms,
                client_to_host_ms: None,
                first_model_output_ms: None,
            },
            task,
        );
    }
}

pub(super) struct Dispatch<'a> {
    health: &'a Health,
    flight: Option<Flight>,
    task: Option<String>,
    lost: bool,
}

impl Health {
    async fn permit(&self) -> Option<Permit> {
        let local = self.local.get()?.clone();
        crate::blocking::run(move || local.permit()).await.ok()?
    }

    pub(super) async fn dispatch(&self, mission: Option<&str>, start: bool) -> Dispatch<'_> {
        let arrival = Instant::now();
        // The local client reports wall seconds. Keep measuring every
        // stage on the monotonic clock even if wall time is unavailable.
        let received_at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|time| u64::try_from(time.as_millis()).ok());
        let permit = if start { self.permit().await } else { None };
        Dispatch {
            health: self,
            flight: permit.map(|permit| Flight {
                arrival,
                received_at_ms,
                permit,
                mission: mission.map(String::from),
                spawning: None,
                pane: None,
                attached: None,
                returned: false,
                failed: false,
            }),
            task: None,
            lost: false,
        }
    }

    pub(super) fn attached(&self, task: &TaskRecord) {
        let Some(session) = &task.session_id else {
            return;
        };
        self.complete(
            &task.id,
            Some(Attachment {
                at: Instant::now(),
                session: session.0.clone(),
                harness: task.account_id.as_ref().map(|id| id.0.clone()),
            }),
        );
    }

    pub(super) fn failed(&self, task: &str) {
        self.complete(task, None);
    }

    fn complete(&self, task: &str, attachment: Option<Attachment>) {
        let now = Instant::now();
        let Some(flight) = self.pending.lock().ok().and_then(|mut pending| {
            let flight = pending.get_mut(task)?;
            if now.saturating_duration_since(flight.arrival) > FOLLOW_FOR {
                pending.remove(task);
                return None;
            }
            if let Some(attachment) = attachment {
                flight.attached.get_or_insert(attachment);
            } else {
                flight.failed = true;
            }
            if flight.returned {
                pending.remove(task)
            } else {
                None
            }
        }) else {
            return;
        };
        flight.save(Some(task), DispatchOutcome::Unconfirmed, now);
    }
}

impl Dispatch<'_> {
    pub(super) fn replay(&mut self) {
        self.flight = None;
    }

    pub(super) fn spawning(&mut self, id: &str) {
        let Some(flight) = &mut self.flight else {
            return;
        };
        let now = Instant::now();
        flight.spawning = Some(now);
        self.task = Some(id.to_owned());
        if let Ok(mut pending) = self.health.pending.lock() {
            pending.retain(|_, old| now.saturating_duration_since(old.arrival) <= FOLLOW_FOR);
            if pending.len() >= MAX_PENDING
                && let Some(id) = pending
                    .iter()
                    .min_by_key(|(_, v)| v.arrival)
                    .map(|(id, _)| id.clone())
            {
                pending.remove(&id);
            }
            pending.insert(id.to_owned(), flight.clone());
        }
    }

    /// Legacy Rex can time out after opening a pane or return a successful
    /// response without its ID. Neither answer supplies a pane timestamp.
    // spec[impl health.delivery.outcomes]
    pub(super) fn rex_reply(
        &mut self,
        reply: &Result<crate::RexSpawnResult, String>,
        plan: &vapor_core::RoutePlan,
        needs_claim: bool,
    ) {
        if self.flight.is_none() {
            return;
        }
        match reply {
            Ok(pane) if pane.confirms(plan) => self.pane(),
            Ok(_) => self.lost_confirmation(),
            Err(error) if needs_claim || crate::rex_client::rex_no_answer_error(error) => {
                self.lost_confirmation();
            }
            Err(_) => {}
        }
    }

    fn lost_confirmation(&mut self) {
        self.lost = true;
    }

    fn pane(&mut self) {
        if let Some(flight) = &mut self.flight {
            flight.pane = Some(Instant::now());
        }
    }

    pub(super) async fn returned(mut self, error: Option<&DispatchError>) {
        let outcome = match error {
            Some(DispatchError::BadRequest(_)) => DispatchOutcome::Rejected,
            // A failure to persist the pane or permit registration can race
            // wrapper startup. Keep following until the wrapper reports.
            Some(DispatchError::Failed(_))
                if self.lost || self.flight.as_ref().is_some_and(|f| f.pane.is_some()) =>
            {
                DispatchOutcome::Unconfirmed
            }
            Some(DispatchError::Failed(_)) => DispatchOutcome::Failed,
            None => DispatchOutcome::Unconfirmed,
        };
        if let Some(save) = self.finish(outcome) {
            // The local client can annotate this operation as soon as it
            // receives the response. Keep that ordering off the async thread.
            let _ = crate::blocking::run(save).await;
        }
    }

    fn finish(
        &mut self,
        outcome: DispatchOutcome,
    ) -> Option<impl FnOnce() + Send + 'static + use<>> {
        let mut flight = self.flight.take()?;
        if let Some(task) = &self.task
            && let Ok(mut pending) = self.health.pending.lock()
            && let Some(entry) = pending.get_mut(task)
        {
            entry.returned = true;
            entry.pane = flight.pane;
            flight = entry.clone();
            if flight.attached.is_some() || flight.failed || outcome != DispatchOutcome::Unconfirmed
            {
                pending.remove(task);
            }
        }
        let task = self.task.take();
        let now = Instant::now();
        Some(move || flight.save(task.as_deref(), outcome, now))
    }
}

impl Drop for Dispatch<'_> {
    fn drop(&mut self) {
        if let Some(save) = self.finish(DispatchOutcome::Unconfirmed) {
            self.health.writes.submit(save);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fixture(std::path::PathBuf, Health);

    impl Fixture {
        fn new() -> Self {
            static COUNT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "vapor-dispatch-health-{}-{}",
                std::process::id(),
                COUNT.fetch_add(1, Ordering::Relaxed)
            ));
            let health = Health::default();
            let local = Development::in_state(&root);
            local.configure(true).unwrap();
            assert!(health.local.set(local).is_ok());
            Self(root, health)
        }
        fn current(&self) -> vapor_store::local_health::Window {
            self.1
                .local
                .get()
                .unwrap()
                .report(Scope::default())
                .unwrap()
                .current
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn wrapper_can_win_the_race_with_rex_and_a_lookup_never_double_counts() {
        let fixture = Fixture::new();
        let health = &fixture.1;
        for (task, early) in [("early", true), ("late", false)] {
            let mut dispatch = health.dispatch(None, true).await;
            dispatch.spawning(task);
            let attach = || {
                health.complete(
                    task,
                    Some(Attachment {
                        at: Instant::now(),
                        session: "local".into(),
                        harness: None,
                    }),
                )
            };
            if early {
                attach();
            }
            dispatch.pane();
            dispatch.returned(None).await;
            if !early {
                attach();
            }
            attach();
        }
        let mut replay = health.dispatch(None, true).await;
        replay.replay();
        replay.returned(None).await;
        health.dispatch(None, false).await.returned(None).await;
        let current = fixture.current();
        assert_eq!(current.observations, 2);
        assert_eq!(current.dispatches.attached, 2);
        assert_eq!(current.dispatches.wrapper_ms.count, 2);
        assert_eq!(current.dispatches.first_model_output_lower_ms.count, 0);
        assert_eq!(current.dispatches.pane_ms.count, 2);
    }

    // spec[verify health.sample.evidence]
    #[tokio::test]
    async fn after_rex_opens_a_pane_a_bookkeeping_error_does_not_prove_launch_failure() {
        let fixture = Fixture::new();
        let health = &fixture.1;
        for task in ["started", "failed"] {
            let mut dispatch = health.dispatch(None, true).await;
            dispatch.spawning(task);
            dispatch.pane();
            dispatch
                .returned(Some(&DispatchError::Failed("saving pane".into())))
                .await;
        }
        assert_eq!(fixture.current().dispatches.unconfirmed, 2);
        health.complete(
            "started",
            Some(Attachment {
                at: Instant::now(),
                session: "local".into(),
                harness: None,
            }),
        );
        health.failed("failed");
        let current = fixture.current();
        assert_eq!(current.observations, 2);
        let d = current.dispatches;
        assert_eq!((d.attached, d.failed, d.unconfirmed), (1, 1, 0));
        assert_eq!(d.pane_ms.count, 2);
    }

    #[tokio::test]
    async fn refusal_lost_receipt_and_confirmed_launch_failure_have_different_denominators() {
        let fixture = Fixture::new();
        let health = &fixture.1;
        health
            .dispatch(None, true)
            .await
            .returned(Some(&DispatchError::BadRequest("invalid".into())))
            .await;
        for task in ["unknown", "failed"] {
            let mut dispatch = health.dispatch(None, true).await;
            dispatch.spawning(task);
            dispatch.returned(None).await;
        }
        let mut lost = health.dispatch(None, true).await;
        lost.spawning("lost");
        lost.lost_confirmation();
        lost.returned(Some(&DispatchError::Failed("no receipt".into())))
            .await;
        assert_eq!(fixture.current().dispatches.unconfirmed, 3);
        health.complete(
            "lost",
            Some(Attachment {
                at: Instant::now(),
                session: "local".into(),
                harness: None,
            }),
        );
        health.failed("failed");
        let d = fixture.current().dispatches;
        assert_eq!((d.rejected, d.unconfirmed, d.failed), (1, 1, 1));
        assert_eq!(d.failure.denominator, 2);
    }
}
