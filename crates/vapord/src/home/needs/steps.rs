// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Steps that the person takes in another window: one that waits in Vapor Browser, and the
//! sign-in of a login. The answer opens that window, and only for the item that was on screen.
//! It never ends the item. Whoever waits for the step takes the item back when it is done, or
//! writes into it why it failed.

use super::{Need, NeedKind, No, Refusal, Reply, changed, pause_key, say, wire};
use crate::claude_login::{self, RENEW_ACTION, default_browser, renew_now};
use crate::home::usage::{act, items};
use crate::resets::sign_in;
use crate::slot_switch;
use crate::state::{DaemonState, Raised};
use std::collections::BTreeMap;
use std::sync::Arc;
use vapor_notify::Need as Asks;
use vapor_proto::home::{Answer, Given, HomeReply, LoginAct};
use vapor_proto::{AccountId, ProviderKind, TaskRecord};
use vapor_providers::browser::SignInProgress;
use vapor_store::locks::{Mutex, MutexGuard};
use vapor_store::notifications::NotificationRow;

/// Opens the window where the step waits.
const OPEN: &str = "open";
/// The client's own sign-in in a pane. It uses the browser that the person has anyway.
const SIGN_IN: &str = "sign_in";
const CANCEL: &str = "cancel_sign_in";

const AWAY: &str = "Vapor Browser didn't come forward. Go to its window, or open the session.";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Only the worker that opened the page can show or close it. The queue
/// sends requests to that worker without receiving a URL or a tab ID.
#[derive(Default)]
pub(crate) struct SignIns(Mutex<BTreeMap<String, Arc<Mutex<Attempt>>>>);

impl std::fmt::Debug for SignIns {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignIns").finish_non_exhaustive()
    }
}

struct Window {
    revision: String,
    message: String,
    code_field: bool,
    until: u64,
    again: bool,
    cancel: bool,
}

impl Window {
    fn version(&self, row: &NotificationRow) -> String {
        format!("{}:{}", row.life.updated.millis(), self.revision)
    }
}

#[derive(Default)]
struct Attempt {
    window: Option<Window>,
    forgotten: bool,
}

fn attempt(state: &DaemonState, key: &str) -> Option<Arc<Mutex<Attempt>>> {
    lock(&state.home_signal().sign_ins.0).get(key).cloned()
}

fn with_window<R>(
    state: &DaemonState,
    key: &str,
    use_window: impl FnOnce(&mut Window) -> R,
) -> Option<R> {
    let active = attempt(state, key)?;
    lock(&active).window.as_mut().map(use_window)
}

/// One worker per request from before the first browser call through
/// confirmation by the client. Only a waiting page offers actions.
pub(crate) struct SignIn {
    state: DaemonState,
    key: String,
    active: Arc<Mutex<Attempt>>,
}

impl SignIn {
    pub(crate) fn begin(state: &DaemonState, key: String) -> Option<Arc<Self>> {
        let mut sign_ins = lock(&state.home_signal().sign_ins.0);
        let std::collections::btree_map::Entry::Vacant(slot) = sign_ins.entry(key.clone()) else {
            return None;
        };
        let active = slot.insert(Default::default()).clone();
        Some(Arc::new(Self {
            state: state.clone(),
            key,
            active,
        }))
    }

    pub(crate) fn running(state: &DaemonState, key: &str) -> bool {
        attempt(state, key).is_some()
    }

    /// Order removal against both the first prompt and the final write.
    /// A late callback cannot recreate a forgotten login's notification.
    pub(crate) fn forget(state: &DaemonState, key: &str) {
        if let Some(active) = attempt(state, key) {
            let mut active = lock(&active);
            active.forgotten = true;
            active.window = None;
        }
    }

    pub(crate) fn if_current<R>(&self, write: impl FnOnce() -> R) -> Option<R> {
        let active = lock(&self.active);
        (!active.forgotten).then(write)
    }

    pub(crate) fn has_request(state: &DaemonState, key: &str) -> bool {
        state.vapor_store().is_ok_and(|db| {
            db.unresolved_notification(key)
                .is_ok_and(|row| row.is_some())
        })
    }

    pub(crate) fn show(&self, page: SignInProgress, missing: impl FnOnce()) {
        let mut active = lock(&self.active);
        if active.forgotten {
            return;
        }
        if let Some(window) = &mut active.window {
            // [queue.changed] A redirect can change the offered action, but
            // can't extend the login or discard an action already accepted.
            if window.cancel
                || (window.message == page.message && window.code_field == page.code_field)
            {
                return;
            }
            window.revision = crate::rex_link::random();
            window.message = page.message;
            window.code_field = page.code_field;
        } else {
            active.window = Some(Window {
                revision: crate::rex_link::random(),
                message: page.message,
                code_field: page.code_field,
                until: DaemonState::now_secs().saturating_add(page.remaining.as_secs()),
                again: false,
                cancel: false,
            });
        }
        if !Self::has_request(&self.state, &self.key) {
            missing();
        }
        drop(active);
        crate::home::touch(&self.state);
    }

    pub(crate) fn closed(&self) {
        if lock(&self.active).window.take().is_some() {
            crate::home::touch(&self.state);
        }
    }

    pub(crate) fn again(&self) -> bool {
        lock(&self.active)
            .window
            .as_mut()
            .is_some_and(|w| !w.cancel && std::mem::take(&mut w.again))
    }

    pub(crate) fn reopen(state: &DaemonState, key: &str) -> bool {
        with_window(state, key, |window| {
            window.again = !window.cancel;
            window.again
        })
        .unwrap_or(false)
    }

    pub(crate) fn cancelled(&self) -> bool {
        let active = lock(&self.active);
        active.forgotten || active.window.as_ref().is_some_and(|w| w.cancel)
    }
}

impl Drop for SignIn {
    fn drop(&mut self) {
        lock(&self.state.home_signal().sign_ins.0).remove(&self.key);
        self.closed();
    }
}

#[derive(Clone, Copy)]
enum Step<'a> {
    /// The agent in this session waits for the person in Vapor Browser.
    Browser(&'a str),
    /// Vapor renews the sign-in of this Claude login in Vapor Browser.
    Renew(&'a str),
    /// The person signs in to claude.ai to check this login's free resets.
    ClaudePage(&'a str),
    /// A turn ended because this login's sign-in did.
    SignIn(&'a str),
    /// Antigravity's place on this machine goes to this login.
    Switch(&'a str),
}

fn of(row: &NotificationRow) -> Option<Step<'_>> {
    if let Some(session) = row.content.refs.session.as_deref() {
        let waits = row.key == pause_key(session, Asks::Handoff);
        return waits.then_some(Step::Browser(session));
    }
    let login = |prefix| row.key.strip_prefix(prefix);
    let renew =
        login(claude_login::KEY_PREFIX)
            .filter(|&id| {
                row.content.origin.signal == "daemon"
                    && row.content.refs.harness.as_deref() == Some(id)
                    && row.content.request.as_ref().is_some_and(|ask| {
                        ask.actions.iter().any(|action| action.id == RENEW_ACTION)
                    })
            })
            .map(Step::Renew);
    renew
        .or_else(|| sign_in::offered(row).map(Step::ClaudePage))
        .or_else(|| login(items::SIGN_IN).map(Step::SignIn))
        .or_else(|| login(slot_switch::KEY_PREFIX).map(Step::Switch))
}

fn opens(id: &str, label: &str) -> Answer {
    Answer {
        opens: true,
        ..say(id, label)
    }
}

/// Gives an item with a step the answers that open its window.
pub(super) fn offer(
    state: &DaemonState,
    row: &NotificationRow,
    task: Option<&TaskRecord>,
    need: &mut Need,
) {
    let Some(step) = of(row) else {
        return;
    };
    if with_window(state, &row.key, |active| {
        need.seen = active.version(row);
        need.text.clone_from(&active.message);
        need.until = Some(active.until);
        let open = if active.code_field {
            "Enter code…"
        } else {
            "Open browser"
        };
        need.reply = wire::Reply::One {
            answers: vec![opens(OPEN, open), say(CANCEL, "Cancel sign-in")],
        };
    })
    .is_some()
    {
        return;
    }
    let mut answers = match std::mem::replace(&mut need.reply, wire::Reply::Pane) {
        wire::Reply::One { answers } => answers,
        _ => Vec::new(),
    };
    match step {
        Step::Browser(_) => {
            let Some(waits) = task.and_then(|task| state.browser_step(task)) else {
                return;
            };
            (need.seen, need.text, need.since) = waits;
            need.kind = NeedKind::SignIn;
            answers = vec![opens(OPEN, "Open browser")];
        }
        Step::Renew(login) => {
            mark(&mut answers);
            // The client's own sign-in also works after a service restart
            // when there's no worker or failure history in memory.
            if let Some(at) = answers.iter().position(|a| a.id == RENEW_ACTION) {
                let ask = claude_login::sign_in_yourself(&AccountId(login.into()));
                need.text = need.text.trim_end_matches(&ask).trim_end().to_owned();
                answers.insert(at + 1, opens(SIGN_IN, "Use Claude Code…"));
            }
        }
        Step::SignIn(_) => mark(&mut answers),
        Step::ClaudePage(_) => {
            need.kind = NeedKind::SignIn;
            answers.insert(0, opens(OPEN, sign_in::LABEL));
        }
        Step::Switch(_) => answers.insert(0, opens(OPEN, "Sign in")),
    }
    need.reply = wire::Reply::One { answers };
}

/// Both records of a sign-in offer it under the same name.
fn mark(answers: &mut [Answer]) {
    for answer in answers {
        answer.opens = answer.id == RENEW_ACTION;
    }
}

/// Opens the window, or returns nothing when the answer is about something else.
pub(super) async fn start(
    state: &DaemonState,
    row: &NotificationRow,
    seen: &str,
    answer: &Given,
) -> Option<Reply> {
    let Given::One(answer) = answer else {
        return None;
    };
    let current = row.life.updated.millis().to_string() == seen;
    let login = |id: &str| AccountId(id.into());
    let step = of(row)?;
    if let Some(reply) = with_window(state, &row.key, |active| {
        if active.version(row) != seen || state.allow_subscriptions().is_err() || active.cancel {
            return Err(changed());
        }
        match answer.as_str() {
            OPEN => active.again = true,
            CANCEL => active.cancel = true,
            _ => return Err(changed()),
        }
        Ok(HomeReply::Done)
    }) {
        return Some(reply);
    }
    Some(match (step, answer.as_str()) {
        (Step::Browser(session), OPEN) => raise(state, session, seen).await,
        (_, CANCEL) => Err(changed()),
        (_, OPEN | SIGN_IN | RENEW_ACTION) if !current => Err(changed()),
        (_, OPEN | SIGN_IN | RENEW_ACTION) if state.allow_subscriptions().is_err() => {
            Err(changed())
        }
        (Step::Renew(id), RENEW_ACTION) => {
            renew_now(state, &login(id), default_browser());
            Ok(HomeReply::Done)
        }
        (Step::ClaudePage(id), OPEN) => {
            let id = login(id);
            if !state.account(&id).await.is_some_and(|row| {
                row.provider == ProviderKind::Claude
                    && crate::trail::local_enrollment(&row, state.host_id())
            }) {
                Err(changed())
            } else if sign_in::open(state, &id, row).await {
                Ok(HomeReply::Done)
            } else {
                Err(No::new(Refusal::Failed, sign_in::instructions(&id)))
            }
        }
        (Step::Renew(id), SIGN_IN) | (Step::SignIn(id), RENEW_ACTION) => {
            act(state, id.into(), LoginAct::SignIn).await
        }
        (Step::Switch(id), OPEN) => {
            slot_switch::switch_now(state, &login(id));
            Ok(HomeReply::Done)
        }
        _ => return None,
    })
}

async fn raise(state: &DaemonState, session: &str, step: &str) -> Reply {
    let task = state.get_task(session).ok_or_else(changed)?;
    match state.raise_browser_step(&task, step).await {
        Raised::Yes => Ok(HomeReply::Done),
        Raised::Changed => Err(changed()),
        Raised::No => Err(No::new(Refusal::Failed, AWAY)),
    }
}

#[cfg(test)]
#[path = "steps_tests.rs"]
mod tests;
