// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keeps the computer awake while a session or a mission's manager works.
//!
//! It holds off only the sleep that comes when nobody touches the computer, also on battery.
//! Closing the lid still puts a laptop to sleep. When the daemon ends in any way, the system
//! drops the request.

use crate::home::sessions::state_of;
use crate::state::DaemonState;
use std::time::Duration;
use vapor_os::keep_awake::IdleInhibitor;
use vapor_proto::home::SessionState;

/// Whoever starts some work has just touched the computer, so there is no hurry to notice it.
const LOOK: Duration = Duration::from_secs(20);

/// The computer may sleep after this many looks without work. Work often goes on a moment
/// after it stops: a queued message is sent, or a manager reads what its worker did. A
/// computer that nobody touched for an hour would fall asleep in that moment.
const QUIET: u8 = 4;

pub(crate) fn start(state: &DaemonState) {
    let state = state.clone();
    crate::spawn_background(async move {
        let mut ticker = tokio::time::interval(LOOK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut awake = Awake::default();
        while !state.event_log().is_closing() {
            ticker.tick().await;
            let works = works(&state);
            // The system can take a moment to answer.
            let looked = crate::blocking::run(move || {
                awake.look(works, IdleInhibitor::acquire, IdleInhibitor::is_held);
                awake
            });
            awake = match looked.await {
                Ok(awake) => awake,
                Err(_) => return,
            };
        }
    });
}

/// Whether anything on this computer works now, without waiting for a person.
fn works(state: &DaemonState) -> bool {
    crate::missions::turns(state) > 0
        || state.watched_tasks().is_ok_and(|tasks| {
            tasks
                .iter()
                .any(|task| state_of(task) == SessionState::Working)
        })
}

/// The request to the system, or none while the computer may sleep.
struct Awake<G> {
    held: Option<G>,
    /// Looks in a row that found no work.
    quiet: u8,
    failed: bool,
}

impl<G> Default for Awake<G> {
    fn default() -> Self {
        Self {
            held: None,
            quiet: QUIET,
            failed: false,
        }
    }
}

impl<G> Awake<G> {
    fn look(
        &mut self,
        works: bool,
        acquire: impl FnOnce() -> std::io::Result<G>,
        is_held: impl FnOnce(&mut G) -> bool,
    ) {
        self.quiet = if works {
            0
        } else {
            self.quiet.saturating_add(1)
        };
        if self.quiet >= QUIET {
            self.held = None;
        } else if !self.held.as_mut().is_some_and(is_held) {
            let asked = acquire();
            // Once is enough. The next look tries again.
            if let Err(error) = &asked
                && !std::mem::replace(&mut self.failed, true)
            {
                eprintln!("vapord: this computer may sleep while a session works: {error}");
            }
            self.failed = asked.is_err();
            self.held = asked.ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::io;

    #[test]
    fn the_request_stays_through_a_short_rest_and_ends_with_the_work() {
        let asked = Cell::new(0);
        let mut awake = Awake::default();
        let mut look = |works, alive| {
            let acquire = || {
                asked.set(asked.get() + 1);
                Ok(())
            };
            awake.look(works, acquire, |_| alive);
            (awake.held.is_some(), asked.get())
        };
        assert_eq!(look(false, true), (false, 0), "nothing worked yet");
        assert_eq!(look(true, true), (true, 1));
        assert_eq!(look(true, true), (true, 1), "one request is enough");
        for _ in 1..QUIET {
            assert_eq!(look(false, true), (true, 1), "a short rest");
        }
        assert_eq!(look(true, true), (true, 1), "the rest starts again");
        for _ in 1..QUIET {
            look(false, true);
        }
        assert_eq!(look(false, true), (false, 1));
        assert_eq!(look(true, true), (true, 2));
        assert_eq!(look(true, false), (true, 3), "somebody ended the request");
    }

    #[test]
    fn a_refused_request_is_made_again_at_the_next_look() {
        let mut awake = Awake::default();
        let no = || Err::<(), _>(io::Error::other("no"));
        awake.look(true, no, |_| true);
        assert!(awake.held.is_none() && awake.failed);
        awake.look(true, || Ok(()), |_| true);
        assert!(awake.held.is_some() && !awake.failed);
    }
}
