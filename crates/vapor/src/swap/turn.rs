// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Sessions that reach a limit together start their next clients one after the other.

use std::fs::{File, TryLockError};
use std::path::Path;
use std::time::{Duration, Instant};
use vapor_os::private_file::{self, Create};

/// A session waits no longer than this for the others. One of them can hang.
const LONGEST_WAIT: Duration = Duration::from_secs(45);

/// Whoever typed this recently looks at the pane, and waits for no other session.
pub(super) const AT_THE_PANE: Duration = Duration::from_secs(60);

/// Held from the search for a login until the next client is in the pane. Ten clients that
/// start at once are all late, and a late one counts as failed.
pub(super) struct Turn(Option<File>);

impl Turn {
    /// Waits for the session that holds `file`, as long as this one `wants` to move. A file
    /// that can't be locked keeps nobody from moving.
    pub(super) fn wait(file: &Path, wants: impl Fn() -> bool) -> Self {
        let Ok(lock) = private_file::open(file, Create::OpenOrCreate) else {
            return Self(None);
        };
        let until = Instant::now() + LONGEST_WAIT;
        loop {
            match lock.try_lock() {
                Ok(()) => return Self(Some(lock)),
                Err(TryLockError::WouldBlock) if wants() && Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(50));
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
        let first = Turn::wait(&file, || panic!("nobody is before the first"));
        let (waits, waiting) = mpsc::channel();
        let second = std::thread::spawn({
            let file = file.clone();
            move || Turn::wait(&file, || waits.send(()).is_ok())
        });
        waiting.recv().expect("the second started beside the first");
        assert!(Turn::wait(&file, || false).0.is_none());
        drop(first);
        assert!(second.join().unwrap().0.is_some());
    }

    #[test]
    fn a_missing_folder_keeps_nobody_from_moving() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("missing/next-client.lock");
        assert!(Turn::wait(&file, || true).0.is_none());
    }
}
