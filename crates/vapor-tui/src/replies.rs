// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A short input poll while a read is in flight, without an extra draw on
//! every poll. The terminal thread owns all input, including editor handoff.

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
}

impl Replies {
    fn wait(&self, left: Duration) -> Duration {
        let waiting = self.0.waiting.load(Ordering::Acquire);
        if self.0.changed.swap(false, Ordering::AcqRel) {
            Duration::ZERO
        } else if waiting > 0 {
            left.min(Duration::from_millis(16))
        } else {
            left
        }
    }

    pub(crate) fn poll(&self, timeout: Duration) -> std::io::Result<bool> {
        let start = Instant::now();
        loop {
            let left = timeout.saturating_sub(start.elapsed());
            let wait = self.wait(left);
            // Always drain real input first, even on a reply or voice deadline.
            let input = crossterm::event::poll(wait)?;
            if input || wait.is_zero() || wait == left {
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
        assert_eq!(state.replies.wait(idle), idle);
        let first = state.pending_reply();
        let second = state.pending_reply();
        assert_eq!(state.replies.wait(idle), Duration::from_millis(16));
        assert_eq!(
            state.replies.wait(Duration::from_millis(3)),
            Duration::from_millis(3)
        );
        drop(first);
        assert_eq!(state.replies.wait(idle), Duration::ZERO);
        assert!(state.replies.wait(idle) < idle);
        drop(second);
        drop(state.pending_reply());
        assert_eq!(state.replies.wait(idle), Duration::ZERO);
        assert_eq!(state.replies.wait(idle), idle);
    }
}
