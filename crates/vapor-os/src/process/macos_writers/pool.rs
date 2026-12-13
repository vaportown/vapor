// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A libproc call may wait inside the kernel. Let the terminal abandon a
//! probe without creating a new thread for every stalled call.

use super::WriterScan;
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Instant;

const WORKERS: usize = 2;
const QUEUE: usize = 8;
type Job = Box<dyn FnOnce() + Send>;
type Pool = mpsc::SyncSender<Job>;

fn start() -> Option<Pool> {
    let (tx, rx) = mpsc::sync_channel::<Job>(QUEUE);
    let jobs = Arc::new(Mutex::new(rx));
    for _ in 0..WORKERS {
        let jobs = Arc::clone(&jobs);
        std::thread::Builder::new()
            .name("vapor-writer".into())
            .spawn(move || {
                loop {
                    let job = {
                        let Ok(rx) = jobs.lock() else { break };
                        let Ok(job) = rx.recv() else { break };
                        job
                    };
                    job();
                }
            })
            .ok()?;
    }
    Some(tx)
}

pub(super) fn run(
    deadline: Instant,
    probe: impl FnOnce() -> WriterScan + Send + 'static,
) -> WriterScan {
    static POOL: OnceLock<Option<Pool>> = OnceLock::new();
    let Some(pool) = POOL.get_or_init(start) else {
        return WriterScan::Incomplete;
    };
    match submit(pool, deadline, probe) {
        Some(answer) => wait(answer, deadline),
        None => WriterScan::Incomplete,
    }
}

fn submit(
    pool: &Pool,
    deadline: Instant,
    probe: impl FnOnce() -> WriterScan + Send + 'static,
) -> Option<mpsc::Receiver<WriterScan>> {
    let (reply, answer) = mpsc::sync_channel(1);
    let job = move || {
        if Instant::now() < deadline {
            let _ = reply.try_send(probe());
        }
    };
    pool.try_send(Box::new(job)).ok()?;
    Some(answer)
}

fn wait(answer: mpsc::Receiver<WriterScan>, deadline: Instant) -> WriterScan {
    match answer.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(files) if Instant::now() < deadline => files,
        _ => WriterScan::Incomplete,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_blocked_process_read_cannot_hold_the_caller() {
        let pool = start().unwrap();
        let safety = Duration::from_secs(5);
        let deadline = Instant::now() + safety;
        let (started, ready) = mpsc::channel();
        let mut release = Vec::new();
        let mut answers = Vec::new();
        for _ in 0..WORKERS {
            let (gate, blocked) = mpsc::channel::<()>();
            release.push(gate);
            let started = started.clone();
            answers.push(
                submit(&pool, deadline, move || {
                    started.send(std::thread::current().id()).unwrap();
                    let _ = blocked.recv_timeout(safety);
                    WriterScan::Complete(vec!["late".into()])
                })
                .unwrap(),
            );
        }
        let ids: Vec<_> = (0..WORKERS)
            .map(|_| ready.recv_timeout(safety).unwrap())
            .collect();
        assert_ne!(ids[0], ids[1]);
        // Both calls are in flight. Reduce the caller's remaining time only
        // after the workers have entered the simulated blocking call.
        let cutoff = Instant::now() + Duration::from_millis(2);
        for answer in answers {
            assert_eq!(wait(answer, cutoff), WriterScan::Incomplete);
        }
        let stale: Vec<_> = (0..QUEUE)
            .map(|_| {
                submit(&pool, cutoff, || {
                    WriterScan::Complete(vec!["expired".into()])
                })
                .unwrap()
            })
            .collect();
        assert!(submit(&pool, deadline, || WriterScan::Incomplete).is_none());
        // Free only one worker. It must drain all expired jobs without probing.
        release.pop();
        for answer in stale {
            assert_eq!(
                answer.recv_timeout(safety),
                Err(mpsc::RecvTimeoutError::Disconnected)
            );
        }
        let fresh = submit(&pool, deadline, move || {
            assert!(ids.contains(&std::thread::current().id()));
            WriterScan::Complete(vec!["fresh".into()])
        })
        .unwrap();
        assert_eq!(
            wait(fresh, deadline),
            WriterScan::Complete(vec!["fresh".into()])
        );
    }

    #[test]
    fn a_reply_waiting_beyond_the_deadline_is_discarded() {
        let (tx, rx) = mpsc::sync_channel(1);
        tx.send(WriterScan::Complete(vec!["late".into()])).unwrap();
        assert_eq!(wait(rx, Instant::now()), WriterScan::Incomplete);
    }
}
