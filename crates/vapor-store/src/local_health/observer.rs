// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{Development, Permit, Sample, Scope, build, capture::now};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::{self, JoinHandle};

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
                    let _ = writer.append(
                        scope,
                        &entry.sample,
                        entry.operation.as_deref(),
                        &build,
                        entry.time,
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
