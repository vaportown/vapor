// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Sessions that reach a limit together start their next clients one after the other.

use std::fs::{File, TryLockError};
use std::path::Path;
use std::time::{Duration, Instant};
use vapor_os::private_file::{self, Create};

/// A session waits no longer than this for the others. One of them can hang.
const LONGEST_WAIT: Duration = Duration::from_secs(45);

/// Held from the search for a login until the next client is in the pane. Ten clients that
/// start at once are all late, and a late one counts as failed.
pub(super) struct Turn(Option<File>);

/// How often a session looks whether its turn has come. The one that a person used last looks
/// most often, so it comes next. Nobody types in a mission's workers, and they come last.
pub(super) fn pause(last_key: Option<Duration>) -> Duration {
    Duration::from_millis(match last_key.map(|ago| ago.as_secs() / 60) {
        Some(0..10) => 50,
        Some(10..120) => 200,
        Some(_) => 500,
        None => 1_000,
    })
}

impl Turn {
    /// Waits for the session that holds `file`, as long as this one `wants` to move, and looks
    /// after each `pause`. A file that can't be locked keeps nobody from moving.
    pub(super) fn wait(file: &Path, pause: Duration, wants: impl Fn() -> bool) -> Self {
        let Ok(lock) = private_file::open(file, Create::OpenOrCreate) else {
            return Self(None);
        };
        let until = Instant::now() + LONGEST_WAIT;
        loop {
            match lock.try_lock() {
                Ok(()) => return Self(Some(lock)),
                Err(TryLockError::WouldBlock) if wants() && Instant::now() < until => {
                    std::thread::sleep(pause);
                }
                Err(_) => return Self(None),
            }
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        // A client that is about to start shares the open file for a moment.
        if let Some(lock) = &self.0 {
            let _ = lock.unlock();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn a_session_waits_for_the_one_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("next-client.lock");
        let pause = pause(Some(Duration::ZERO));
        let first = Turn::wait(&file, pause, || panic!("nobody is before the first"));
        let (waits, waiting) = mpsc::channel();
        let second = std::thread::spawn({
            let file = file.clone();
            move || Turn::wait(&file, pause, || waits.send(()).is_ok())
        });
        waiting.recv().expect("the second started beside the first");
        assert!(Turn::wait(&file, pause, || false).0.is_none());
        drop(first);
        assert!(second.join().unwrap().0.is_some());
    }

    #[test]
    fn a_missing_folder_keeps_nobody_from_moving() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("missing/next-client.lock");
        assert!(Turn::wait(&file, Duration::ZERO, || true).0.is_none());
    }

    #[test]
    fn the_session_that_was_used_last_comes_next() {
        let minutes = |n: u64| Some(Duration::from_secs(n * 60));
        let pauses = [minutes(1), minutes(30), minutes(300), None].map(pause);
        assert!(pauses.is_sorted_by(|a, b| a < b), "{pauses:?}");
    }
}
