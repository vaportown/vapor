// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{Development, Permit, Sample, Scope, build, capture::now};
use crate::sqlite_ffi::{Fault, with_fault};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// A session keeps one writer away from the PTY. Only typed samples and
/// lookup keys cross the bounded queue. Full queues never block delivery.
pub struct Observer {
    permit: Permit,
    closing: Arc<OnceLock<Instant>>,
    sender: Option<SyncSender<Entry>>,
    worker: Option<JoinHandle<()>>,
}

struct Entry {
    sample: Sample,
    operation: Option<String>,
    harness: Option<String>,
    model: Option<String>,
    client: Option<String>,
    time: u64,
    queued: Instant,
}

pub(super) enum WriteKind<'a> {
    Other,
    SessionDecision {
        queued: Instant,
        closing: &'a OnceLock<Instant>,
    },
    NativeApproval,
}

// Time in the queue counts toward the write limit. On shutdown, cap
// approvals, switches and recovery observations at the same deadline. A retry already in progress
// can use the remaining drain time, even if it started before shutdown.
// spec[impl health.review.outcomes]
pub(super) fn write_queued(
    mut append: impl FnMut() -> Result<bool, String>,
    elapsed: impl Fn() -> Duration,
    mut pause: impl FnMut(Duration),
    kind: WriteKind<'_>,
) {
    const DRAIN: Duration = Duration::from_millis(150);
    const DECISION: Duration = Duration::from_millis(500);
    let mut step = Duration::from_millis(1);
    while let Err(error) = with_fault(&mut append) {
        let limit = match kind {
            WriteKind::NativeApproval => DECISION,
            WriteKind::SessionDecision { queued, closing } => {
                closing.get().map_or(DECISION, |at| {
                    DECISION.min(at.saturating_duration_since(queued) + DRAIN)
                })
            }
            WriteKind::Other => DRAIN,
        };
        let left = limit.saturating_sub(elapsed());
        if error.fault != Some(Fault::Busy) || left.is_zero() {
            break;
        }
        pause(step.min(left));
        step = (step * 2).min(Duration::from_millis(4));
    }
}

impl Observer {
    pub fn permit(&self) -> Permit {
        self.permit.clone()
    }

    pub fn for_session(session: String) -> Option<Self> {
        Development::local()?.observe(session)
    }

    pub fn record(&self, scope: Scope<'_>, sample: Sample, operation: Option<&str>) {
        if let Some(sender) = &self.sender {
            let _ = sender.try_send(Entry {
                sample,
                operation: operation.map(String::from),
                harness: scope.harness.map(String::from),
                model: scope.model.map(String::from),
                client: scope.client.map(String::from),
                time: now(),
                queued: Instant::now(),
            });
        }
    }
}

impl Development {
    pub fn observe(&self, session: String) -> Option<Observer> {
        let writer = self.writer().ok()??;
        let permit = writer.permit(self);
        let (sender, receiver) = sync_channel::<Entry>(64);
        let closing = Arc::new(OnceLock::new());
        let stop = closing.clone();
        let worker = thread::Builder::new()
            .name("health".into())
            .spawn(move || {
                let build = build();
                for entry in receiver {
                    let scope = Scope {
                        session: Some(&session),
                        mission: None,
                        harness: entry.harness.as_deref(),
                        model: entry.model.as_deref(),
                        client: entry.client.as_deref(),
                    };
                    write_queued(
                        || {
                            writer.append(
                                scope,
                                &entry.sample,
                                entry.operation.as_deref(),
                                &build,
                                entry.time,
                            )
                        },
                        || entry.queued.elapsed(),
                        thread::sleep,
                        match entry.sample {
                            Sample::Approval { .. }
                            | Sample::Switch { .. }
                            | Sample::Recovery(_) => WriteKind::SessionDecision {
                                queued: entry.queued,
                                closing: &stop,
                            },
                            _ => WriteKind::Other,
                        },
                    );
                }
            })
            .ok()?;
        Some(Observer {
            permit,
            closing,
            sender: Some(sender),
            worker: Some(worker),
        })
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        self.closing.get_or_init(Instant::now);
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
