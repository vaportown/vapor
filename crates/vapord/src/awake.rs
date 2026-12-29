// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Keep the computer awake during work, and on the charger while a reset is near.
//! The system drops the request when the daemon ends. For the time until the next daemon asks,
//! one that starts again leaves another: see [`IdleInhibitor::bridge`].

use crate::home::sessions::{reset_times, state_of};
use crate::home::{self, No, Reply};
use crate::state::DaemonState;
use std::io;
use std::time::Duration;
use vapor_os::keep_awake::{IdleInhibitor, Power};
use vapor_proto::home::{HomeReply, Refusal, Secs, SessionState, Wake, WakeMode, WakeSupport};
use vapor_store::locks::{Mutex, MutexGuard};

/// All screens share this choice. Closing a popover or losing a feed cannot drop it, and
/// `settings.json` keeps it for the next daemon.
#[derive(Debug, Default)]
pub(crate) struct Manual(Mutex<Choice<IdleInhibitor>>);

/// What the person chose, and the system's request for it.
#[derive(Debug)]
struct Choice<G> {
    mode: WakeMode,
    /// None while the mode is automatic, and while the system refuses it.
    guard: Option<G>,
    /// The log says once that the system refuses.
    refused: bool,
}

impl<G> Default for Choice<G> {
    fn default() -> Self {
        Self {
            mode: WakeMode::Automatic,
            guard: None,
            refused: false,
        }
    }
}

impl<G> Choice<G> {
    /// A switch is on only while the system honors it.
    fn shown(&self) -> WakeMode {
        match self.guard {
            Some(_) => self.mode,
            None => WakeMode::Automatic,
        }
    }

    /// A choice without a request, as after a start.
    fn missing(&self) -> Option<WakeMode> {
        (self.shown() != self.mode).then_some(self.mode)
    }
}

fn lock<G>(manual: &Mutex<Choice<G>>) -> MutexGuard<'_, Choice<G>> {
    manual.lock().unwrap_or_else(|e| e.into_inner())
}

fn support() -> WakeSupport {
    if IdleInhibitor::DISPLAY {
        WakeSupport::Display
    } else if IdleInhibitor::SUPPORTED {
        WakeSupport::System
    } else {
        WakeSupport::Unavailable
    }
}

/// The file can come from another computer, such as a Mac that also keeps its display on.
fn fits(saved: WakeMode, support: WakeSupport) -> WakeMode {
    match (saved, support) {
        (_, WakeSupport::Unavailable) => WakeMode::Automatic,
        (WakeMode::Unlocked, WakeSupport::System) => WakeMode::Awake,
        _ => saved,
    }
}

impl Manual {
    pub(crate) fn read(&self) -> Wake {
        Wake {
            mode: lock(&self.0).shown(),
            support: support(),
        }
    }
}

fn ask(mode: WakeMode) -> io::Result<IdleInhibitor> {
    match mode {
        WakeMode::Unlocked => IdleInhibitor::with_display(),
        _ => IdleInhibitor::acquire(),
    }
}

fn change<G>(
    choice: &mut Choice<G>,
    from: WakeMode,
    to: WakeMode,
    support: WakeSupport,
    ask: impl FnOnce(WakeMode) -> io::Result<G>,
) -> Result<(), No> {
    let current = Wake {
        mode: choice.shown(),
        support,
    };
    if current.mode != from || !current.allows(to) {
        return Err(No::new(
            Refusal::Changed,
            "Check the current Keep awake switch and try again.",
        ));
    }
    // Keep the previous request until the replacement succeeds.
    let guard = match to {
        WakeMode::Automatic => None,
        _ => Some(ask(to).map_err(|_| {
            No::new(
                Refusal::Failed,
                "The system refused the sleep request. Check power settings and try again.",
            )
        })?),
    };
    *choice = Choice {
        mode: to,
        guard,
        refused: false,
    };
    Ok(())
}

/// Asks the system for a choice that has no request: after a start, or when the system ended
/// it. Returns whether a switch may look different.
fn renew<G>(
    manual: &Mutex<Choice<G>>,
    ask: impl FnOnce(WakeMode) -> io::Result<G>,
    is_held: impl FnOnce(&mut G) -> bool,
) -> bool {
    let mut choice = lock(manual);
    let lost = choice.guard.take_if(|guard| !is_held(guard)).is_some();
    let Some(mode) = choice.missing() else {
        return false;
    };
    // The system can take seconds to refuse. Every feed reads the switches in that time.
    drop(choice);
    let asked = ask(mode);
    let granted = asked.is_ok();
    let mut choice = lock(manual);
    // The person may have changed the switch by now. Their request holds, and this one ends.
    if choice.missing() == Some(mode) {
        // Once is enough. The next look tries again.
        if let Err(error) = &asked
            && !choice.refused
        {
            eprintln!("vapord: the system refused Keep awake: {error}");
        }
        choice.refused = asked.is_err();
        choice.guard = asked.ok();
    }
    lost || granted
}

pub(crate) async fn set(state: &DaemonState, from: WakeMode, to: WakeMode) -> Reply {
    let state = state.clone();
    // Update every feed and the file even if the requesting screen has disconnected.
    crate::spawn_background(async move {
        let asking = state.clone();
        crate::blocking::run(move || {
            let mut choice = lock(&asking.home_signal().manual.0);
            change(&mut choice, from, to, support(), ask)
        })
        .await
        .map_err(|_| failed())??;
        home::touch(&state);
        // The switch has its effect even when the file can't be saved.
        crate::settings::save_wake(&state, |state| lock(&state.home_signal().manual.0).mode)
            .await
            .map_err(|No(_, say)| {
                let say = format!("Vapor may forget this when it restarts. {say}");
                No::new(Refusal::Unsaved, say)
            })?;
        Ok(HomeReply::Done)
    })
    .await
    .map_err(|_| failed())?
}

fn failed() -> No {
    No::new(Refusal::Failed, "Could not change Keep awake. Try again.")
}

/// Whoever starts some work has just touched the computer, so there is no hurry to notice it.
const LOOK: Duration = Duration::from_secs(20);

/// The computer may sleep after this many looks without work. Work often goes on a moment
/// after it stops: a queued message is sent, or a manager reads what its worker did. A
/// computer that nobody touched for an hour would fall asleep in that moment.
const QUIET: u8 = 4;

pub(crate) fn start(state: &DaemonState) {
    let state = state.clone();
    IdleInhibitor::end_leftovers();
    // The first look asks the system for it.
    lock(&state.home_signal().manual.0).mode = fits(crate::settings::wake(&state), support());
    crate::spawn_background(async move {
        let mut ticker = tokio::time::interval(LOOK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut awake = Awake::default();
        while !state.event_log().is_closing() {
            ticker.tick().await;
            // Both reading the meters and asking the system can take a moment.
            let reader = state.clone();
            let looked = crate::blocking::run(move || {
                let manual = &reader.home_signal().manual.0;
                let chosen = |mode| ask(mode)?.confirmed();
                if renew(manual, chosen, IdleInhibitor::is_held) {
                    home::touch(&reader);
                }
                let wanted = request(&reader, DaemonState::now_secs());
                if wanted.is_some_and(|power| !power.available()) {
                    return Awake::default();
                }
                let acquire = |power| IdleInhibitor::acquire_on(power)?.confirmed();
                awake.look(wanted, acquire, IdleInhibitor::is_held);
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
        acquire: impl FnOnce(Power) -> io::Result<G>,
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
    use std::rc::Rc;

    // [screen.foot]
    #[test]
    fn a_manual_request_changes_only_from_the_mode_that_was_shown() {
        use WakeMode::{Automatic, Awake, Unlocked};
        use WakeSupport::{Display, System};
        let mut choice = Choice::default();
        let mut set = |from, to, support, fail| {
            let result = change(&mut choice, from, to, support, |mode| {
                if fail {
                    Err(io::ErrorKind::PermissionDenied.into())
                } else {
                    Ok(mode)
                }
            });
            (
                result.is_ok(),
                choice.guard.map(|guard| (choice.mode, guard)),
            )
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

    fn saved<G>(mode: WakeMode) -> Mutex<Choice<G>> {
        Mutex::new(Choice {
            mode,
            ..Choice::default()
        })
    }

    // [screen.foot]
    #[test]
    fn a_saved_choice_is_requested_again_until_the_system_agrees() {
        use WakeMode::{Automatic, Awake, Unlocked};
        for mode in [Awake, Unlocked] {
            let manual = saved(mode);
            let asked = Cell::new(0);
            let looked = |agrees, alive| {
                let changed = renew(
                    &manual,
                    |wanted| {
                        assert_eq!(wanted, mode);
                        asked.set(asked.get() + 1);
                        if agrees {
                            Ok(())
                        } else {
                            Err(io::Error::other("no"))
                        }
                    },
                    |()| alive,
                );
                (changed, lock(&manual).shown(), asked.get())
            };
            assert_eq!(looked(false, true), (false, Automatic, 1), "refused");
            assert_eq!(looked(true, true), (true, mode, 2));
            assert_eq!(looked(true, true), (false, mode, 2), "one is enough");
            assert_eq!(looked(true, false), (true, mode, 3), "the system ended it");
            assert_eq!(looked(false, false), (true, Automatic, 4), "a switch tells");
            assert_eq!(looked(true, true), (true, mode, 5));
        }
        let off = saved::<()>(Automatic);
        assert!(!renew(&off, |_| panic!("nobody chose it"), |()| true));
    }

    // [screen.foot] The lock is free while the system answers.
    #[test]
    fn a_choice_made_while_the_system_answers_wins() {
        use WakeMode::{Automatic, Awake, Unlocked};
        for steps in [&[Awake][..], &[Awake, Unlocked], &[Awake, Automatic]] {
            let manual = saved(Unlocked);
            let late = Rc::new(());
            let ask = |_| {
                let mut from = Automatic;
                for &to in steps {
                    let grant = |_| Ok(Rc::new(()));
                    let display = WakeSupport::Display;
                    change(&mut lock(&manual), from, to, display, grant).unwrap();
                    from = to;
                }
                Ok(late.clone())
            };
            renew(&manual, ask, |_| true);
            assert_eq!(lock(&manual).shown(), *steps.last().unwrap());
            assert_eq!(Rc::strong_count(&late), 1, "the late request ended");
        }
    }

    // [screen.foot]
    #[test]
    fn a_choice_from_another_computer_keeps_what_this_one_can_do() {
        use WakeMode::{Automatic, Awake, Unlocked};
        use WakeSupport::{Display, System, Unavailable};
        for (support, unlocked, awake) in [
            (Display, Unlocked, Awake),
            (System, Awake, Awake),
            (Unavailable, Automatic, Automatic),
        ] {
            assert_eq!(fits(Unlocked, support), unlocked);
            assert_eq!(fits(Awake, support), awake);
            assert_eq!(fits(Automatic, support), Automatic);
        }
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
