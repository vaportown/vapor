// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keep the computer awake during work, and on the charger while a reset is near.
//! The system drops the request when the daemon ends.

use crate::home::sessions::{reset_times, state_of};
use crate::home::{self, No, Reply};
use crate::state::DaemonState;
use std::time::Duration;
use vapor_os::keep_awake::{IdleInhibitor, Power};
use vapor_proto::home::{HomeReply, Refusal, Secs, SessionState, Wake, WakeMode, WakeSupport};
use vapor_store::locks::Mutex;

/// All screens share this request. Closing a popover or losing a feed
/// cannot drop it. A service restart always returns to automatic behavior.
#[derive(Debug, Default)]
pub(crate) struct Manual(Mutex<Option<(WakeMode, IdleInhibitor)>>);

fn support() -> WakeSupport {
    if IdleInhibitor::DISPLAY {
        WakeSupport::Display
    } else if IdleInhibitor::SUPPORTED {
        WakeSupport::System
    } else {
        WakeSupport::Unavailable
    }
}

fn status<G>(held: Option<&(WakeMode, G)>, support: WakeSupport) -> Wake {
    Wake {
        mode: held.map_or(WakeMode::Automatic, |(mode, _)| *mode),
        support,
    }
}

impl Manual {
    pub(crate) fn read(&self) -> Wake {
        status(
            self.0.lock().unwrap_or_else(|e| e.into_inner()).as_ref(),
            support(),
        )
    }

    fn lost(&self) -> bool {
        let mut held = self.0.lock().unwrap_or_else(|e| e.into_inner());
        held.take_if(|(_, guard)| !guard.is_held()).is_some()
    }
}

fn change<G>(
    held: &mut Option<(WakeMode, G)>,
    from: WakeMode,
    to: WakeMode,
    support: WakeSupport,
    acquire: impl FnOnce(WakeMode) -> std::io::Result<G>,
) -> Reply {
    let current = status(held.as_ref(), support);
    if current.mode != from || !current.allows(to) {
        return Err(No::new(
            Refusal::Changed,
            "Check the current Keep awake switch and try again.",
        ));
    }
    // Keep the previous request until the replacement succeeds.
    *held = match to {
        WakeMode::Automatic => None,
        _ => Some((
            to,
            acquire(to).map_err(|_| {
                No::new(
                    Refusal::Failed,
                    "The system refused the sleep request. Check power settings and try again.",
                )
            })?,
        )),
    };
    Ok(HomeReply::Done)
}

pub(crate) async fn set(state: &DaemonState, from: WakeMode, to: WakeMode) -> Reply {
    let state = state.clone();
    crate::blocking::run(move || {
        let manual = &state.home_signal().manual;
        let mut held = manual.0.lock().unwrap_or_else(|e| e.into_inner());
        let reply = change(&mut held, from, to, support(), |mode| match mode {
            WakeMode::Unlocked => IdleInhibitor::with_display(),
            _ => IdleInhibitor::acquire(),
        })?;
        drop(held);
        // Update every feed even if the requesting screen has disconnected.
        home::touch(&state);
        Ok(reply)
    })
    .await
    .map_err(|_| No::new(Refusal::Failed, "Could not change Keep awake. Try again."))?
}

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
            // Both reading the meters and asking the system can take a moment.
            let reader = state.clone();
            let looked = crate::blocking::run(move || {
                if reader.home_signal().manual.lost() {
                    home::touch(&reader);
                }
                let wanted = request(&reader, DaemonState::now_secs());
                if wanted.is_some_and(|power| !power.available()) {
                    return Awake::default();
                }
                awake.look(wanted, IdleInhibitor::acquire_on, IdleInhibitor::is_held);
                awake
            });
            awake = match looked.await {
                Ok(awake) => awake,
                Err(_) => return,
            };
        }
    });
}

/// Work takes precedence over a wait, including on battery.
pub(crate) fn request(state: &DaemonState, now: Secs) -> Option<Power> {
    if crate::missions::turns(state) > 0 {
        return Some(Power::Any);
    }
    let tasks = state.watched_tasks().ok()?;
    if tasks
        .iter()
        .any(|task| state_of(task) == SessionState::Working)
    {
        return Some(Power::Any);
    }
    reset_times(state, &tasks)
        .any(|at| (1..=5 * 3600).contains(&at.saturating_sub(now)))
        .then_some(Power::External)
}

/// The request to the system, or none while the computer may sleep.
struct Awake<G> {
    held: Option<(Power, G)>,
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
        wanted: Option<Power>,
        acquire: impl FnOnce(Power) -> std::io::Result<G>,
        is_held: impl FnOnce(&mut G) -> bool,
    ) {
        self.quiet = if wanted.is_some() {
            0
        } else {
            self.quiet.saturating_add(1)
        };
        if self.quiet >= QUIET {
            self.held = None;
            return;
        }
        // Bridge a short pause with the same request. Change it immediately when
        // work gives way to a wait, so it cannot keep a Mac awake on battery.
        let Some(power) = wanted.or_else(|| self.held.as_ref().map(|(power, _)| *power)) else {
            return;
        };
        if !self
            .held
            .as_mut()
            .is_some_and(|(held, guard)| *held == power && is_held(guard))
        {
            let asked = acquire(power);
            // Once is enough. The next look tries again.
            if let Err(error) = &asked
                && !std::mem::replace(&mut self.failed, true)
            {
                eprintln!("vapord: this computer may sleep while a session works: {error}");
            }
            self.failed = asked.is_err();
            self.held = asked.ok().map(|guard| (power, guard));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::io;

    // [screen.foot]
    #[test]
    fn a_manual_request_changes_only_from_the_mode_that_was_shown() {
        use WakeMode::{Automatic, Awake, Unlocked};
        use WakeSupport::{Display, System};
        let mut held = None;
        let mut set = |from, to, support, fail| {
            let result = change(&mut held, from, to, support, |mode| {
                if fail {
                    Err(io::ErrorKind::PermissionDenied.into())
                } else {
                    Ok(mode)
                }
            });
            (result.is_ok(), held)
        };
        assert_eq!(set(Automatic, Unlocked, Display, false), (false, None));
        assert_eq!(set(Automatic, Awake, Display, true), (false, None));
        let awake = Some((Awake, Awake));
        assert_eq!(set(Automatic, Awake, Display, false), (true, awake));
        assert_eq!(set(Awake, Unlocked, System, false), (false, awake));
        assert_eq!(set(Awake, Unlocked, Display, true), (false, awake));
        let both = Some((Unlocked, Unlocked));
        assert_eq!(set(Awake, Unlocked, Display, false), (true, both));
        assert_eq!(set(Awake, Automatic, Display, false), (false, both));
        assert_eq!(set(Unlocked, Awake, Display, false), (true, awake));
        assert_eq!(set(Awake, Unlocked, Display, false), (true, both));
        assert_eq!(set(Unlocked, Automatic, Display, true), (true, None));
    }

    #[test]
    fn the_request_stays_through_a_short_rest_and_ends_with_the_work() {
        let asked = Cell::new(0);
        let mut awake = Awake::default();
        let mut look = |works: bool, alive| {
            let acquire = |_| {
                asked.set(asked.get() + 1);
                Ok(())
            };
            awake.look(works.then_some(Power::Any), acquire, |_| alive);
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
    fn waiting_replaces_the_work_request_and_keeps_the_computer_awake_through_the_reset() {
        use Power::{Any, External};
        let mut awake = Awake::default();
        let mut look = |reason| {
            awake.look(reason, Ok, |_| true);
            awake.held.map(|(_, guard)| guard)
        };
        assert_eq!(look(Some(Any)), Some(Any));
        assert_eq!(look(Some(External)), Some(External));
        for _ in 0..QUIET {
            assert_eq!(look(Some(External)), Some(External));
        }
        assert_eq!(look(None), Some(External), "the client has time to resume");
        assert_eq!(look(Some(Any)), Some(Any));
        assert_eq!(look(Some(External)), Some(External));
        for _ in 1..QUIET {
            assert_eq!(look(None), Some(External));
        }
        assert_eq!(look(None), None);
    }

    #[test]
    fn a_refused_request_is_made_again_at_the_next_look() {
        let mut awake = Awake::default();
        let no = |_| Err::<(), _>(io::Error::other("no"));
        awake.look(Some(Power::Any), |_| Ok(()), |_| true);
        awake.look(Some(Power::External), no, |_| true);
        assert!(
            awake.held.is_none() && awake.failed,
            "release the work request"
        );
        awake.look(Some(Power::External), |_| Ok(()), |_| true);
        assert!(awake.held.is_some() && !awake.failed);
    }
}
