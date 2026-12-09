//! One pass of slow shared work at a time, for everyone who asks.
//!
//! A usage pass starts a process per harness and can take a minute on a busy machine.
//! Run inside the request that asked for it, a pass is dropped half done when that client
//! stops waiting, the next request starts over, and under load none ever finishes. Here
//! the pass belongs to the daemon: a request starts one or joins the one in flight, waits
//! as long as it likes, and the pass runs to its end either way.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;

/// What a caller of [`SharedPass::join`] saw before it stopped waiting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Joined {
    /// A pass that started after the call finished.
    Finished,
    /// That pass failed.
    Failed(String),
    /// The wait ended first. The pass is still running and finishes without the caller.
    StillRunning,
}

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
    /// The pass that failed last, by its number, and why.
    failure: Option<(u64, String)>,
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
        match &self.flight().failure {
            Some((n, why)) if *n == target => Joined::Failed(why.clone()),
            _ => Joined::Finished,
        }
    }

    async fn run<F, Fut>(self, pass: F)
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<(), String>>,
    {
        // A pass that panics must not leave `running` set, or no pass would start again.
        struct Landing<'a>(&'a SharedPass, bool);
        impl Drop for Landing<'_> {
            fn drop(&mut self) {
                if self.1 {
                    let mut flight = self.0.flight();
                    flight.running = false;
                    flight.again = false;
                }
            }
        }
        let mut unwinding = Landing(&self, true);
        loop {
            let result = pass().await;
            let mut flight = self.flight();
            flight.finished += 1;
            let n = flight.finished;
            flight.failure = result.err().map(|why| (n, why));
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

    fn flight(&self) -> std::sync::MutexGuard<'_, Flight> {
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
        running: Arc<AtomicUsize>,
        most_at_once: Arc<AtomicUsize>,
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

        // Nobody is waiting. The pass still ends, and the next caller starts a new one.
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

    #[tokio::test(start_paused = true)]
    async fn a_pass_that_panics_does_not_block_the_next() {
        let shared = SharedPass::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let pass = {
            let calls = calls.clone();
            move || {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                async move {
                    assert!(n > 0, "first pass panics");
                    Ok(())
                }
            }
        };
        assert_eq!(
            shared.join(Duration::from_secs(1), pass.clone()).await,
            Joined::StillRunning
        );
        assert_eq!(shared.join(LONG, pass).await, Joined::Finished);
    }
    #[tokio::test(start_paused = true)]
    async fn review_panic_strands_queued_callers() {
        let shared = SharedPass::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Semaphore::new(0));
        let pass = {
            let (calls, gate) = (calls.clone(), gate.clone());
            move || {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                let gate = gate.clone();
                async move {
                    gate.acquire().await.unwrap().forget();
                    assert!(n > 0, "first pass panics");
                    Ok(())
                }
            }
        };
        let first = tokio::spawn({
            let (shared, pass) = (shared.clone(), pass.clone());
            async move { shared.join(Duration::from_secs(30), pass).await }
        });
        until(|| calls.load(Ordering::SeqCst) == 1).await;
        // queued caller during the pass that will panic
        let queued = tokio::spawn({
            let (shared, pass) = (shared.clone(), pass.clone());
            async move { shared.join(Duration::from_secs(30), pass).await }
        });
        until(|| shared.flight().again).await;
        gate.add_permits(1); // pass 1 panics
        until(|| !shared.flight().running).await;
        eprintln!("after panic: finished={} again={}", shared.flight().finished, shared.flight().again);
        // a fresh caller starts a pass strictly after `queued` called; it completes
        gate.add_permits(1);
        let t0 = tokio::time::Instant::now();
        assert_eq!(shared.join(LONG, pass.clone()).await, Joined::Finished);
        eprintln!("fresh caller finished after {:?}; passes started={}", t0.elapsed(), calls.load(Ordering::SeqCst));
        let q = queued.await.unwrap();
        let f = first.await.unwrap();
        eprintln!("queued={q:?} after {:?}; first={f:?}", t0.elapsed());
    }

    #[tokio::test(start_paused = true)]
    async fn review_failure_overwritten_by_next_pass() {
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
                        Err("pass one failed".to_string())
                    } else {
                        Ok(())
                    }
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
        gate.add_permits(1);
        eprintln!("first={:?} second={:?}", first.await.unwrap(), second.await.unwrap());
    }
}
