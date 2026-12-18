// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Presence: whether the person at this host is free to be interrupted.
//!
//! One sampler per daemon reads the host's signals through `vapor_os::presence`,
//! reduces them to one coarse state, and keeps the latest reading. `GET /v2/presence`
//! serves it to local programs, and with `until` and `wait` it answers once the state
//! reaches one of the named states. When a new state has held for [`SETTLE`] the
//! daemon records one `machine.presence.changed` event.
//!
//! A reading never holds the application, window, or process behind a state. The
//! route is mounted only on the Unix socket and the loopback listener, never for
//! Cloud Relay or a listener on another interface, and the event log it writes to is
//! not served through the relay.
//!
//! Seams for later work: an attention queue and `vapor ask` routing can follow
//! [`PresenceNotes::follow`]; Vapor Browser can call the route and keep its own probe
//! as a fallback.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{RawQuery, State as AxumState};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;
use tokio::sync::watch;
use vapor_events::presence::{
    CHANGED, Changed, IDLE_AFTER_MS, Reading, Signal, State, TYPING_WINDOW_MS,
};
use vapor_events::{Draft, Origin, Refs, Subject, Timestamp};
use vapor_os::presence::{DeviceFacts, FastFacts};

use crate::state::DaemonState;

/// How often the session, input, and displays are read.
const FAST_EVERY: Duration = Duration::from_millis(500);
/// How often the microphone, camera, screen sharing, and video are read.
const DEVICES_EVERY: Duration = Duration::from_secs(2);
/// A device reading older than this counts as unread: its system service stalled.
const DEVICES_STALE: Duration = Duration::from_secs(6);
/// How long a new state holds before the daemon records it as a change.
const SETTLE: Duration = Duration::from_secs(10);
/// The longest one request may wait for a state, in seconds.
pub(crate) const MAX_WAIT_SECS: u64 = 60;

/// The latest reading, which wakes waiting requests when it changes.
#[derive(Debug)]
pub(crate) struct PresenceNotes {
    current: watch::Sender<Reading>,
    started: AtomicBool,
}

impl Default for PresenceNotes {
    fn default() -> Self {
        let now = now();
        Self {
            current: watch::Sender::new(Reading {
                state: State::Unknown,
                since: now,
                sampled_at: now,
                unread: vec![Signal::Session],
            }),
            started: AtomicBool::new(false),
        }
    }
}

impl PresenceNotes {
    /// Wakes on every new reading.
    pub(crate) fn follow(&self) -> watch::Receiver<Reading> {
        self.current.subscribe()
    }

    pub(crate) fn publish(&self, reading: Reading) {
        self.current.send_if_modified(|current| {
            let changed = *current != reading;
            *current = reading;
            changed
        });
    }
}

fn now() -> Timestamp {
    Timestamp::from_millis(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX),
    )
}

/// Reduces one sample to a state and the signals it could not read. The first state
/// that holds wins, and while the session is readable, a signal that would make the
/// person busy counts as present when it is unread.
// spec[impl person.presence.precedence]
// spec[impl person.presence.unread-is-busy]
// spec[impl person.presence.unknown]
// spec[impl person.presence.away]
// spec[impl person.presence.on-call]
// spec[impl person.presence.sharing]
// spec[impl person.presence.watching]
// spec[impl person.presence.typing]
// spec[impl person.presence.idle]
pub(crate) fn classify(
    supported: bool,
    fast: &FastFacts,
    devices: &DeviceFacts,
) -> (State, Vec<Signal>) {
    if !supported || fast.gui != Some(true) {
        return (State::Unknown, vec![Signal::Session]);
    }
    let mut unread = Vec::new();
    if fast.locked.is_none() || fast.on_console.is_none() {
        unread.push(Signal::Session);
    }
    if fast.key_idle.is_none() || fast.input_idle.is_none() {
        unread.push(Signal::Input);
    }
    if fast.displays_online.is_none() || fast.displays_awake.is_none() {
        unread.push(Signal::Displays);
    }
    for (value, signal) in [
        (devices.microphone, Signal::Microphone),
        (devices.camera, Signal::Camera),
        (devices.screen_sharing, Signal::ScreenSharing),
        (devices.video, Signal::Video),
    ] {
        if value.is_none() {
            unread.push(signal);
        }
    }
    let busy = |value: Option<bool>| value != Some(false);
    let state = if fast.locked == Some(true)
        || fast.on_console == Some(false)
        || fast.displays_online == Some(0)
        || fast.displays_awake == Some(0)
    {
        State::Away
    } else if busy(devices.camera) || busy(devices.microphone) {
        State::OnCall
    } else if busy(devices.screen_sharing) {
        State::Sharing
    } else if busy(devices.video) {
        State::Watching
    } else if fast
        .key_idle
        .is_none_or(|idle| idle < Duration::from_millis(TYPING_WINDOW_MS))
    {
        State::Typing
    } else if fast
        .input_idle
        .is_some_and(|idle| idle >= Duration::from_millis(IDLE_AFTER_MS))
    {
        State::Idle
    } else {
        State::Available
    };
    (state, unread)
}

/// Turns samples into readings and decides when a change is recorded.
#[derive(Debug, Default)]
pub(crate) struct Tracker {
    current: Option<(State, Timestamp)>,
    recorded: Option<State>,
}

impl Tracker {
    /// The reading for this sample, and the change to record, if the state has held
    /// for [`SETTLE`] and differs from the last one recorded.
    // spec[impl person.presence.change-event]
    // spec[impl person.presence.settle]
    pub(crate) fn observe(
        &mut self,
        state: State,
        unread: Vec<Signal>,
        at: Timestamp,
    ) -> (Reading, Option<Changed>) {
        let since = match self.current {
            Some((current, since)) if current == state => since,
            _ => {
                self.current = Some((state, at));
                at
            }
        };
        let settled = at.millis().saturating_sub(since.millis()) >= SETTLE.as_millis() as u64;
        let change = (settled && self.recorded != Some(state)).then(|| {
            let previous = self.recorded.replace(state);
            Changed {
                state,
                since,
                previous,
            }
        });
        let reading = Reading {
            state,
            since,
            sampled_at: at,
            unread,
        };
        (reading, change)
    }
}

fn record(state: &DaemonState, change: &Changed) {
    let Ok(subject) = Subject::new("host", &state.host_id().0) else {
        return;
    };
    let Ok(data) = serde_json::to_value(change) else {
        return;
    };
    let draft = Draft {
        event_type: CHANGED,
        subject,
        refs: Refs::default(),
        time: Some(change.since),
        data,
    };
    crate::events_v2::append_drafts(
        state,
        vec![draft],
        Origin::INTERNAL,
        Some(&state.event_log().deadline()),
        None,
    );
}

/// Starts the sampler once per daemon. It stops when the daemon starts closing.
// spec[impl person.presence.one-reading]
pub(crate) fn start(state: &DaemonState) {
    if state.presence().started.swap(true, Ordering::SeqCst) {
        return;
    }
    let own = std::process::id();
    if !vapor_os::presence::SUPPORTED {
        let (unknown, unread) = classify(false, &FastFacts::default(), &DeviceFacts::default());
        let (reading, _) = Tracker::default().observe(unknown, unread, now());
        state.presence().publish(reading);
        return;
    }
    let devices: Arc<StdMutex<Option<(Instant, DeviceFacts)>>> = Arc::default();
    let slot = Arc::clone(&devices);
    // Without a desktop session the reading is unknown whatever the devices say,
    // so the device reader rests until a session appears.
    let in_session = Arc::new(AtomicBool::new(false));
    let session = Arc::clone(&in_session);
    let closing = state.clone();
    let spawned = std::thread::Builder::new()
        .name("presence-devices".into())
        .spawn(move || {
            while !closing.event_log().is_closing() {
                if session.load(Ordering::Relaxed) {
                    let facts = vapor_os::presence::devices(own);
                    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), facts));
                }
                std::thread::sleep(DEVICES_EVERY);
            }
        });
    if let Err(err) = spawned {
        eprintln!("vapord: presence could not start its device reader: {err}");
    }
    let state = state.clone();
    let spawned = std::thread::Builder::new()
        .name("presence".into())
        .spawn(move || {
            let mut tracker = Tracker::default();
            while !state.event_log().is_closing() {
                let fast = vapor_os::presence::fast();
                let gui = fast.gui == Some(true);
                in_session.store(gui, Ordering::Relaxed);
                let last = *devices.lock().unwrap_or_else(|e| e.into_inner());
                if gui && last.is_none() {
                    // The first device read is under way. Keep the reading
                    // unknown rather than count every device as busy.
                    std::thread::sleep(FAST_EVERY);
                    continue;
                }
                let device = last
                    .filter(|(at, _)| at.elapsed() <= DEVICES_STALE)
                    .map(|(_, facts)| facts)
                    .unwrap_or_default();
                let (sampled, unread) = classify(true, &fast, &device);
                let (reading, change) = tracker.observe(sampled, unread, now());
                state.presence().publish(reading);
                if let Some(change) = change {
                    record(&state, &change);
                }
                std::thread::sleep(FAST_EVERY);
            }
        });
    if let Err(err) = spawned {
        eprintln!("vapord: presence could not start its sampler: {err}");
    }
}

/// `GET /v2/presence[?until=STATE,...&wait=SECS]`, for local listeners only.
pub(crate) fn routes() -> Router<DaemonState> {
    Router::new().route("/presence", get(read))
}

fn bad(message: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": message.into() })),
    )
        .into_response()
}

/// The reading at once, or with `until` and `wait`, once its state is one of
/// `until` or the wait ends, whichever comes first.
// spec[impl person.presence.wait]
async fn read(AxumState(state): AxumState<DaemonState>, RawQuery(raw): RawQuery) -> Response {
    let mut until: Option<Vec<State>> = None;
    let mut wait: Option<u64> = None;
    let raw = raw.unwrap_or_default();
    let pairs: Vec<_> = raw.split('&').filter(|p| !p.is_empty()).collect();
    if pairs.len() > 2 {
        return bad("use at most until and wait");
    }
    for pair in pairs {
        match pair.split_once('=').unwrap_or((pair, "")) {
            ("until", value) if until.is_none() => {
                match State::parse_set(&value.replace("%2C", ",").replace("%2c", ",")) {
                    Ok(states) => until = Some(states),
                    Err(err) => return bad(err),
                }
            }
            ("wait", value) if wait.is_none() => match value.parse::<u64>() {
                Ok(secs) if secs <= MAX_WAIT_SECS => wait = Some(secs),
                _ => {
                    return bad(format!(
                        "wait is a whole number of seconds from 0 to {MAX_WAIT_SECS}"
                    ));
                }
            },
            (key, _) => return bad(format!("bad query {key:?}")),
        }
    }
    let wait = wait.unwrap_or(0);
    if wait > 0 && until.is_none() {
        return bad("wait needs until");
    }
    let mut follow = state.presence().follow();
    let reached = |reading: &Reading| {
        until
            .as_ref()
            .is_none_or(|states| states.contains(&reading.state))
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(wait);
    let mut closing = state.event_log().closing();
    loop {
        let reading = follow.borrow_and_update().clone();
        if reached(&reading) || tokio::time::Instant::now() >= deadline {
            return Json(reading).into_response();
        }
        tokio::select! {
            changed = follow.changed() => if changed.is_err() {
                return Json(reading).into_response();
            },
            _ = tokio::time::sleep_until(deadline) => {}
            _ = closing.wait_for(|closing| *closing) => {
                return Json(reading).into_response();
            }
        }
    }
}

#[cfg(test)]
mod tests;
