// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! All blocking daemon jobs use one Tokio task representation in the shipped binary.
use std::any::Any;
use tokio::task::{JoinError, JoinHandle};

type Output = Box<dyn Any + Send>;
type Job = Box<dyn FnOnce() -> Output + Send>;

/// Submits immediately, with the same panic, cancellation and detach semantics as a Tokio join handle.
pub(crate) fn run<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> impl Future<Output = Result<T, JoinError>> {
    let handle = submit(Box::new(move || Box::new(work())));
    async move {
        let value = handle.await?;
        // The same T is used to construct and recover this private job's result.
        Ok(*value.downcast::<T>().expect("blocking job result type"))
    }
}

/// One receiver per outstanding local health write, including jobs that have
/// not started. Tokio may discard queued blocking jobs at runtime shutdown.
/// Keep no job handles or observation data here.
#[derive(Default)]
pub(crate) struct HealthWrites(tokio::sync::watch::Sender<()>);

impl HealthWrites {
    pub(crate) fn submit(&self, work: impl FnOnce() + Send + 'static) {
        // Guards can also be dropped outside the runtime during teardown.
        if tokio::runtime::Handle::try_current().is_ok() {
            let pending = self.0.subscribe();
            drop(run(move || {
                work();
                drop(pending);
            }));
        }
    }

    /// Called after the servers finish, never on the approval or dispatch path.
    /// Allow a 500 ms database retry and some scheduling time, once for all jobs.
    pub(crate) async fn drain(&self) -> bool {
        tokio::time::timeout(std::time::Duration::from_millis(750), self.0.closed())
            .await
            .is_ok()
    }
}

#[inline(never)]
fn submit(job: Job) -> JoinHandle<Output> {
    tokio::task::spawn_blocking(job)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn shutdown_counts_a_health_write_before_its_worker_starts() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let writes = HealthWrites::default();
            let (release, wait) = std::sync::mpsc::channel();
            let (ready, started) = tokio::sync::oneshot::channel();
            let blocker = run(move || {
                ready.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(4)).unwrap();
            });
            tokio::time::timeout(Duration::from_secs(2), started)
                .await
                .unwrap()
                .unwrap();
            let (done, mut finished) = tokio::sync::oneshot::channel();
            writes.submit(move || done.send(()).unwrap());
            let drain = writes.drain();
            tokio::pin!(drain);
            assert!(futures_util::poll!(&mut drain).is_pending());
            release.send(()).unwrap();
            assert!(drain.await);
            finished.try_recv().unwrap();
            tokio::time::timeout(Duration::from_secs(2), blocker)
                .await
                .unwrap()
                .unwrap();
        });
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_health_writes_share_one_shutdown_deadline() {
        let writes = HealthWrites::default();
        let pending = [writes.0.subscribe(), writes.0.subscribe()];
        let start = tokio::time::Instant::now();
        assert!(!writes.drain().await);
        assert_eq!(start.elapsed(), Duration::from_millis(750));
        drop(pending);
        assert!(writes.drain().await);
        assert_eq!(start.elapsed(), Duration::from_millis(750));
    }
}
