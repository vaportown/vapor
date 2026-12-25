// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One pass of slow shared work at a time, for everyone who asks.
//!
//! A usage pass starts a process per harness and can take a minute on a busy machine.
//! Run inside the request that asked for it, a pass is dropped half done when that client
//! stops waiting, the next request starts over, and under load none ever finishes. Here
//! the pass belongs to the daemon: a request starts one or joins the one in flight, waits
//! as long as it likes, and the pass runs to its end either way.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;
use vapor_store::locks::Mutex;

use tokio::sync::watch;

/// What a caller of [`SharedPass::join`] saw before it stopped waiting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Joined {
    /// A pass that started after the call finished.
    Finished,
    /// That pass failed.
    Failed(String),
    /// The wait ended first. The pass goes on and finishes without the caller.
    StillRunning,
}

/// Failures kept for callers that have yet to read theirs. A caller reads its own as soon
/// as it wakes, so only passes that end back to back can be waiting here together.
const FAILURES_KEPT: usize = 8;

/// What a caller is told when its pass panicked.
const STOPPED_EARLY: &str = "the pass stopped before it finished";

#[derive(Clone, Default)]
pub(crate) struct SharedPass {
    inner: Arc<Inner>,
}

struct Inner {
    flight: Mutex<Flight>,
    finished: watch::Sender<u64>,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            flight: Mutex::default(),
            finished: watch::channel(0).0,
        }
    }
}

#[derive(Default)]
struct Flight {
    running: bool,
    /// Someone asked while a pass was running: run one more when it ends.
    again: bool,
    finished: u64,
    /// The passes that failed lately, by number, and why. One slot would not do: the next
    /// pass can end before a caller of the failed one has read it.
    failures: VecDeque<(u64, String)>,
}

impl Flight {
    /// Counts one pass as ended and returns its number.
    fn land(&mut self, result: Result<(), String>) -> u64 {
        self.finished += 1;
        if let Err(why) = result {
            if self.failures.len() == FAILURES_KEPT {
                self.failures.pop_front();
            }
            self.failures.push_back((self.finished, why));
        }
        self.finished
    }
}

impl SharedPass {
    /// Waits up to `wait` for a pass that starts after this call. With none running,
    /// `pass` starts one. With one running, one more is queued behind it, however many
    /// callers ask meanwhile: what the running pass read may be older than the call.
    pub(crate) async fn join<F, Fut>(&self, wait: Duration, pass: F) -> Joined
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), String>> + Send + 'static,
    {
        let target = {
            let mut flight = self.flight();
            if flight.running {
                flight.again = true;
                flight.finished + 2
            } else {
                flight.running = true;
                let this = self.clone();
                crate::spawn_background(async move { this.run(pass).await });
                flight.finished + 1
            }
        };
        let mut finished = self.inner.finished.subscribe();
        if tokio::time::timeout(wait, finished.wait_for(|n| *n >= target))
            .await
            .is_err()
        {
            return Joined::StillRunning;
        }
        match self.flight().failures.iter().find(|(n, _)| *n == target) {
            Some((_, why)) => Joined::Failed(why.clone()),
            None => Joined::Finished,
        }
    }

    async fn run<F, Fut>(self, pass: F)
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<(), String>>,
    {
        // A pass that panics takes this task with it. Its callers, and those queued for
        // the pass after it, are told it failed, and `running` is cleared so the next
        // caller starts a pass. Left as they were, they would wait out their whole
        // deadline for a pass number that is never reached.
        struct Landing<'a>(&'a SharedPass, bool);
        impl Drop for Landing<'_> {
            fn drop(&mut self) {
                if self.1 {
                    let mut flight = self.0.flight();
                    flight.running = false;
                    let mut n = flight.land(Err(STOPPED_EARLY.into()));
                    if std::mem::take(&mut flight.again) {
                        n = flight.land(Err(STOPPED_EARLY.into()));
                    }
                    self.0.inner.finished.send_replace(n);
                }
            }
        }
        let mut unwinding = Landing(&self, true);
        loop {
            let result = pass().await;
            let mut flight = self.flight();
            let n = flight.land(result);
            self.inner.finished.send_replace(n);
            if !flight.again {
                // Cleared under the same lock a caller takes to decide whether to start.
                flight.running = false;
                unwinding.1 = false;
                return;
            }
            flight.again = false;
        }
    }

    #[cfg(test)]
    pub(crate) fn has_begun(&self) -> bool {
        let flight = self.flight();
        flight.running || flight.finished > 0
    }

    fn flight(&self) -> vapor_store::locks::MutexGuard<'_, Flight> {
        self.inner.flight.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Semaphore;

    const LONG: Duration = Duration::from_secs(3600);

    /// A pass that counts its starts and ends only when the test lets it.
    #[derive(Clone, Default)]
    struct Gated {
        started: Arc<AtomicUsize>,
        most_at_once: Arc<AtomicUsize>,
        running: Arc<AtomicUsize>,
        gate: Arc<SemaphoreGate>,
    }

    struct SemaphoreGate(Semaphore);
    impl Default for SemaphoreGate {
        fn default() -> Self {
            Self(Semaphore::new(0))
        }
    }

    impl Gated {
        fn pass(
            &self,
        ) -> impl Fn() -> std::pin::Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
        + Send
        + Sync
        + 'static {
            let this = self.clone();
            move || {
                let this = this.clone();
                Box::pin(async move {
                    this.started.fetch_add(1, Ordering::SeqCst);
                    let now = this.running.fetch_add(1, Ordering::SeqCst) + 1;
                    this.most_at_once.fetch_max(now, Ordering::SeqCst);
                    this.gate.0.acquire().await.unwrap().forget();
                    this.running.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                })
            }
        }
        fn finish_one(&self) {
            self.gate.0.add_permits(1);
        }
        fn started(&self) -> usize {
            self.started.load(Ordering::SeqCst)
        }
    }

    async fn until(what: impl Fn() -> bool) {
        while !what() {
            tokio::task::yield_now().await;
        }
    }

    /// The fault this module fixes: a caller that gives up must not end the pass.
    #[tokio::test(start_paused = true)]
    async fn a_caller_that_stops_waiting_does_not_stop_the_pass() {
        let shared = SharedPass::default();
        let work = Gated::default();

        let joined = shared.join(Duration::from_secs(30), work.pass()).await;
        assert_eq!(joined, Joined::StillRunning);
        assert_eq!(work.started(), 1);

        // Nobody is waiting. The pass ends all the same, and the next caller starts one.
        work.finish_one();
        until(|| !shared.flight().running).await;
        assert_eq!(shared.flight().finished, 1);

        work.finish_one();
        assert_eq!(shared.join(LONG, work.pass()).await, Joined::Finished);
        assert_eq!(work.started(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn callers_during_a_pass_share_one_more_pass() {
        let shared = SharedPass::default();
        let work = Gated::default();

        let first = tokio::spawn({
            let (shared, pass) = (shared.clone(), work.pass());
            async move { shared.join(LONG, pass).await }
        });
        until(|| work.started() == 1).await;

        // Five callers arrive while the first pass runs.
        let late: Vec<_> = (0..5)
            .map(|_| {
                let (shared, pass) = (shared.clone(), work.pass());
                tokio::spawn(async move { shared.join(LONG, pass).await })
            })
            .collect();
        until(|| shared.inner.finished.receiver_count() == 6).await;
        assert!(shared.flight().again);

        // The first pass ends: its caller is answered, the late ones are not yet.
        work.finish_one();
        assert_eq!(first.await.unwrap(), Joined::Finished);
        until(|| work.started() == 2).await;
        assert!(late.iter().all(|caller| !caller.is_finished()));

        // One more pass answers all five. Nothing ran side by side, and nothing runs after.
        work.finish_one();
        for caller in late {
            assert_eq!(caller.await.unwrap(), Joined::Finished);
        }
        until(|| !shared.flight().running).await;
        assert_eq!(work.started(), 2);
        assert_eq!(work.most_at_once.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_pass_is_reported_to_its_callers_and_the_next_pass_runs() {
        let shared = SharedPass::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let pass = {
            let calls = calls.clone();
            move || {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                async move {
                    if n == 0 {
                        Err("pool file is read-only".to_string())
                    } else {
                        Ok(())
                    }
                }
            }
        };
        assert_eq!(
            shared.join(LONG, pass.clone()).await,
            Joined::Failed("pool file is read-only".into())
        );
        assert_eq!(shared.join(LONG, pass).await, Joined::Finished);
    }

    /// The pass after a failed one can end before the failed one's caller reads its
    /// answer. That caller is told of the failure, not of the later pass.
    #[tokio::test(start_paused = true)]
    async fn a_failure_is_reported_after_a_later_pass_ended() {
        let shared = SharedPass::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Semaphore::new(0));
        let pass = {
            let (calls, gate) = (calls.clone(), gate.clone());
            move || {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                let gate = gate.clone();
                async move {
                    if n == 0 {
                        gate.acquire().await.unwrap().forget();
                        return Err("pool file is read-only".to_string());
                    }
                    Ok(())
                }
            }
        };
        let first = tokio::spawn({
            let (shared, pass) = (shared.clone(), pass.clone());
            async move { shared.join(LONG, pass).await }
        });
        until(|| calls.load(Ordering::SeqCst) == 1).await;
        let second = tokio::spawn({
            let (shared, pass) = (shared.clone(), pass.clone());
            async move { shared.join(LONG, pass).await }
        });
        until(|| shared.flight().again).await;

        // The second pass has nothing to wait for, so both end before either caller runs.
        gate.add_permits(1);
        assert_eq!(
            first.await.unwrap(),
            Joined::Failed("pool file is read-only".into())
        );
        assert_eq!(second.await.unwrap(), Joined::Finished);
        assert_eq!(shared.flight().finished, 2);
    }

    /// A pass that panics fails its caller and the callers queued behind it at once, and
    /// the next caller starts a pass. None of them waits out its deadline.
    #[tokio::test(start_paused = true)]
    async fn a_pass_that_panics_fails_its_callers_and_does_not_block_the_next() {
        let shared = SharedPass::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Semaphore::new(0));
        let pass = {
            let (calls, gate) = (calls.clone(), gate.clone());
            move || {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                let gate = gate.clone();
                async move {
                    if n == 0 {
                        gate.acquire().await.unwrap().forget();
                    }
                    assert!(n > 0, "first pass panics");
                    Ok(())
                }
            }
        };
        let starter = tokio::spawn({
            let (shared, pass) = (shared.clone(), pass.clone());
            async move { shared.join(LONG, pass).await }
        });
        until(|| calls.load(Ordering::SeqCst) == 1).await;
        let queued = tokio::spawn({
            let (shared, pass) = (shared.clone(), pass.clone());
            async move { shared.join(LONG, pass).await }
        });
        until(|| shared.flight().again).await;

        let before = tokio::time::Instant::now();
        gate.add_permits(1);
        assert_eq!(starter.await.unwrap(), Joined::Failed(STOPPED_EARLY.into()));
        assert_eq!(queued.await.unwrap(), Joined::Failed(STOPPED_EARLY.into()));
        assert_eq!(before.elapsed(), Duration::ZERO);

        assert_eq!(shared.join(LONG, pass).await, Joined::Finished);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
