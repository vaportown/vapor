// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Starts the daemon again when it stands still.
//!
//! The sessions, the logins, and the store are each behind a lock. If two threads wait for each
//! other there, every request waits behind them for good, and nobody inside the process can end
//! that. A new start reads everything back from the store. The sessions themselves go on
//! meanwhile.

use crate::state::DaemonState;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread::Builder;
use std::time::Duration;
use tokio::runtime::Handle;

/// How long to wait between two looks.
const REST: Duration = Duration::from_secs(10);

/// A disk or a whole computer can be slow for a while. After a minute it is something else.
const PATIENCE: Duration = Duration::from_secs(60);

/// How often the watch wakes up while it waits for one look.
const STEPS: u32 = 7;

/// What a look asks for, one after the other.
const PARTS: [&str; 4] = ["sessions", "store", "logins", "requests"];

/// Watches this daemon until it ends. Call it inside the runtime that answers the requests.
pub(crate) fn watch(state: &DaemonState) {
    keep((REST, PATIENCE), looks(state), |part| {
        eprintln!(
            "vapord: the {part} gave no answer for {} seconds, so the daemon starts again",
            PATIENCE.as_secs()
        );
        crate::update::end_when_stopped();
        vapor_os::keep_awake::IdleInhibitor::bridge();
        // This only comes back when it couldn't. A service manager does it then.
        let _ = crate::update::restart_process();
        std::process::exit(i32::from(crate::update::RESTART_EXIT));
    });
}

/// A look waits for every part in turn, as a request would. It says whether the daemon is still
/// there.
fn looks(state: &DaemonState) -> impl Fn(&AtomicUsize) -> bool + Send + use<> {
    let (state, runtime) = (state.weak(), Handle::current());
    move |part| {
        let Some(state) = state() else {
            return false;
        };
        part.store(0, Ordering::Relaxed);
        state.with_tasks(|_| ());
        part.store(1, Ordering::Relaxed);
        let _ = state.vapor_store().map(|db| db.last_snooze());
        part.store(2, Ordering::Relaxed);
        runtime.block_on(state.accounts());
        // A thread that answers requests has to be free.
        part.store(3, Ordering::Relaxed);
        let _ = runtime.block_on(runtime.spawn(async {}));
        true
    }
}

/// Looks again and again. Once a look takes longer than `patience`, `end` gets the part that
/// didn't answer.
fn keep(
    (rest, patience): (Duration, Duration),
    look: impl Fn(&AtomicUsize) -> bool + Send + 'static,
    end: impl FnOnce(&str) + Send + 'static,
) {
    let part = Arc::new(AtomicUsize::new(0));
    let (answered, answers) = channel();
    let asked = part.clone();
    let looker = move || {
        while look(&asked) && answered.send(()).is_ok() {
            std::thread::sleep(rest);
        }
    };
    let watcher = move || {
        // In small steps: if the whole process stood still for a while, as in a debugger, only
        // one of them is over, and the next look answers.
        let mut quiet = 0;
        while quiet < STEPS {
            match answers.recv_timeout((rest + patience) / STEPS) {
                Ok(()) => quiet = 0,
                Err(RecvTimeoutError::Timeout) => quiet += 1,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        end(PARTS[part.load(Ordering::Relaxed)]);
    };
    let _ = Builder::new().name("look".into()).spawn(looker);
    let _ = Builder::new().name("standstill".into()).spawn(watcher);
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOON: Duration = Duration::from_millis(1);
    const LONG: Duration = Duration::from_secs(20);

    fn daemon() -> DaemonState {
        DaemonState::new(vapor_core::RoutingPolicy::default(), None, None)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_daemon_that_stands_still_starts_again() {
        let state = daemon();
        let held = state.hold_tasks();
        let (ended, end) = channel();
        keep((SOON, 50 * SOON), looks(&state), move |part| {
            let _ = ended.send(part.to_owned());
        });
        let part = end.recv_timeout(LONG);
        drop(held);
        assert_eq!(part.as_deref(), Ok("sessions"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_look_asks_for_every_part() {
        let state = daemon();
        let look = looks(&state);
        let part = AtomicUsize::new(0);
        let there = std::thread::scope(|s| s.spawn(|| look(&part)).join().unwrap());
        assert_eq!((there, part.into_inner()), (true, PARTS.len() - 1));
    }

    #[test]
    fn a_daemon_that_answers_goes_on() {
        let (ended, end) = channel();
        let looks = AtomicUsize::new(0);
        let look = move |_: &AtomicUsize| looks.fetch_add(1, Ordering::Relaxed) < 20;
        keep((SOON, LONG), look, move |_| {
            let _ = ended.send(());
        });
        // The watch is over with the daemon, and nobody asked for a new start.
        assert!(end.recv().is_err());
    }
}
