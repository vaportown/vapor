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
use vapor_notify::Need as Asks;
use vapor_proto::home::{Answer, Given, HomeReply, LoginAct};
use vapor_proto::{AccountId, ProviderKind, TaskRecord};
use vapor_store::notifications::NotificationRow;

/// Opens the window where the step waits.
const OPEN: &str = "open";
/// The client's own sign-in in a pane. It uses the browser that the person has anyway.
const SIGN_IN: &str = "sign_in";

const AWAY: &str = "Vapor Browser didn't come forward. Go to its window, or open the session.";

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
    let renew = login(claude_login::KEY_PREFIX).map(Step::Renew);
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
            let login = AccountId(login.into());
            if state.claude_logins().failed(&login) {
                // The words say where to find it, for those who read them somewhere else.
                let ask = claude_login::sign_in_yourself(&login);
                need.text = need.text.trim_end_matches(&ask).trim_end().to_owned();
                answers.insert(1, opens(SIGN_IN, "Sign in again…"));
            }
        }
        Step::SignIn(_) => mark(&mut answers),
        Step::ClaudePage(_) => answers.insert(0, opens(OPEN, sign_in::LABEL)),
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
    Some(match (of(row)?, answer.as_str()) {
        (Step::Browser(session), OPEN) => raise(state, session, seen).await,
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
            } else if sign_in::open(state, &id).await {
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
