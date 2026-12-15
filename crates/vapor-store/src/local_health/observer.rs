// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{Development, Permit, Sample, Scope, build, capture::now};
use crate::sqlite_ffi::{Fault, with_fault};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// A session keeps one writer away from the PTY. Only typed samples and
/// lookup keys cross the bounded queue. Full queues never block delivery.
pub struct Observer {
    permit: Permit,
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

// Competing sessions can finish reviews together. Only the background
// writer waits. Count time in the queue so draining a full queue cannot
// spend a fresh lock wait on each entry. Even an old entry gets one try.
// spec[impl health.review.outcomes]
pub(super) fn write_queued(
    mut append: impl FnMut() -> Result<bool, String>,
    elapsed: impl Fn() -> Duration,
    mut pause: impl FnMut(Duration),
) {
    const LIMIT: Duration = Duration::from_millis(150);
    let mut step = Duration::from_millis(1);
    while let Err(error) = with_fault(&mut append) {
        let left = LIMIT.saturating_sub(elapsed());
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
                    );
                }
            })
            .ok()?;
        Some(Observer {
            permit,
            sender: Some(sender),
            worker: Some(worker),
        })
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
