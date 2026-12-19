// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Check for replies and live activity between draws. The terminal thread
//! owns all input, including editor handoff.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

#[derive(Debug, Default)]
struct Progress {
    waiting: AtomicUsize,
    changed: AtomicBool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Replies(Arc<Progress>);

struct Pending(Arc<Progress>);

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.changed.store(true, Ordering::Release);
        self.0.waiting.fetch_sub(1, Ordering::Release);
    }
}

impl crate::TuiState {
    /// Move this guard into a worker and drop it after sending its answer.
    pub fn pending_reply(&self) -> impl Drop + Send + 'static + use<> {
        self.replies.0.waiting.fetch_add(1, Ordering::Relaxed);
        Pending(self.replies.0.clone())
    }

    fn watch_feed(&self, connected: bool) -> bool {
        use vapor_proto::TaskState;

        connected
            && self
                .tasks
                .iter()
                .any(|task| matches!(task.state, TaskState::Launching | TaskState::Working))
    }

    // spec[impl session.live.freshness]
    pub(super) fn poll_input(
        &self,
        guard: &crate::TerminalGuard,
        timeout: Duration,
        feed_ready: &impl Fn() -> Option<bool>,
    ) -> std::io::Result<bool> {
        self.replies.poll(
            timeout,
            self.watch_feed(feed_ready().is_some()),
            || feed_ready() == Some(true),
            |wait| guard.poll(wait),
        )
    }
}

impl Replies {
    fn wait(&self, left: Duration, live: bool) -> Duration {
        let waiting = self.0.waiting.load(Ordering::Acquire);
        if self.0.changed.swap(false, Ordering::AcqRel) {
            Duration::ZERO
        } else if live || waiting > 0 {
            left.min(Duration::from_millis(16))
        } else {
            left
        }
    }

    fn poll(
        &self,
        timeout: Duration,
        live: bool,
        feed_ready: impl Fn() -> bool,
        mut poll_input: impl FnMut(Duration) -> std::io::Result<bool>,
    ) -> std::io::Result<bool> {
        let start = Instant::now();
        loop {
            let left = timeout.saturating_sub(start.elapsed());
            let wait = self.wait(left, live);
            // Always drain real input first, even on a reply or voice deadline.
            let input = poll_input(wait)?;
            // Limit feed-driven redraws to one per input slice even when
            // the producer fills the queue faster than frames can paint.
            if input || wait.is_zero() || wait == left || (live && feed_ready()) {
                return Ok(input);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_replies_coalesce_and_restore_idle_polling() {
        let state = crate::TuiState::new(
            Default::default(),
            crate::GraphicsMode::UnicodeTruecolor,
            "",
            "",
        );
        let idle = Duration::from_millis(250);
        assert_eq!(state.replies.wait(idle, false), idle);
        let first = state.pending_reply();
        let second = state.pending_reply();
        assert_eq!(state.replies.wait(idle, false), Duration::from_millis(16));
        assert_eq!(
            state.replies.wait(Duration::from_millis(3), false),
            Duration::from_millis(3)
        );
        drop(first);
        assert_eq!(state.replies.wait(idle, false), Duration::ZERO);
        assert!(state.replies.wait(idle, false) < idle);
        drop(second);
        drop(state.pending_reply());
        assert_eq!(state.replies.wait(idle, false), Duration::ZERO);
        assert_eq!(state.replies.wait(idle, false), idle);
    }

    #[test]
    fn idle_and_disconnected_sessions_keep_the_full_input_wait() {
        use vapor_proto::TaskState::*;

        let mut state = crate::TuiState::new(
            Default::default(),
            crate::GraphicsMode::UnicodeTruecolor,
            "",
            "",
        );
        assert!(!state.watch_feed(true));
        state.tasks.push(serde_json::from_value(serde_json::json!({
            "id":"demo", "state":"working", "provider":"codex", "title":"Sample", "project":"Demo",
            "prompt":"Read", "cwd":"/demo", "rex_session":"test", "headline":"Reading",
            "created_at_secs":1, "updated_at_secs":1,
        })).unwrap());
        for status in [Launching, Working, Waiting, Idle, Exited, Failed] {
            state.tasks[0].state = status;
            assert_eq!(
                state.watch_feed(true),
                matches!(status, Launching | Working)
            );
            assert!(!state.watch_feed(false));
        }
    }

    // spec[verify session.live.freshness]
    #[test]
    fn live_polls_wake_for_queued_frames_and_keys_but_not_for_empty_slices() {
        let replies = Replies::default();
        let tick = Duration::from_millis(250);
        let slice = Duration::from_millis(16);
        let probes = std::cell::Cell::new(0);
        let mut waits = Vec::new();
        let input = replies
            .poll(
                tick,
                true,
                || {
                    probes.set(probes.get() + 1);
                    probes.get() == 3
                },
                |wait| {
                    waits.push(wait);
                    Ok(false)
                },
            )
            .unwrap();
        assert!(!input);
        assert_eq!(waits, vec![slice; 3]);
        assert!(
            replies
                .poll(tick, true, || panic!("input goes first"), |_| Ok(true))
                .unwrap()
        );
        assert_eq!(
            replies.wait(Duration::from_millis(3), true),
            Duration::from_millis(3)
        );
        assert_eq!(replies.wait(tick, false), tick);
    }
}
