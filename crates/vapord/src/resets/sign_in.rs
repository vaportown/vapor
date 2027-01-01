// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A person can open the missing browser profile directly from the reset warning.

use super::*;
use vapor_providers::browser::{SignInError, SignInWindow};
use vapor_store::notifications::NotificationRow;

pub(crate) const LABEL: &str = "Open Claude";
const AGAIN: &str = "Enter any code on Claude’s page. Then choose Read again in Usage.";

/// Only offer a command for plain Claude profile names, including the IDs Vapor assigns.
fn profile(id: &AccountId) -> Option<&str> {
    let name = id.0.strip_prefix("claude:")?;
    (!name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    .then_some(&id.0)
}

/// For the command line, and for a browser that closed before the handoff.
pub(crate) fn instructions(id: &AccountId) -> String {
    let why = Problem::SignedOut;
    match profile(id) {
        Some(name) => format!("{why}. Run `vapor-browser login {name} {USAGE_PAGE}`. {AGAIN}"),
        None => format!("{why}. Look at {USAGE_PAGE}."),
    }
}

pub(super) fn warning(id: &AccountId, title: String) -> Content {
    let Some(name) = profile(id) else {
        return item(Some(id), title, instructions(id), None);
    };
    let body = format!("{}. Open the {name} profile. {AGAIN}", Problem::SignedOut);
    with_action(Some(id), title, body, Some(("open", LABEL)))
}

/// The same key may later ask whether to claim a reset. Only the sign-in
/// warning offers to open the browser.
pub(crate) fn offered(row: &NotificationRow) -> Option<&str> {
    let id = row.key.strip_prefix(ASK)?;
    let content = &row.content;
    let request = content.request.as_ref()?;
    (content.origin.signal == "daemon"
        && content.refs.harness.as_deref() == Some(id)
        && request.actions.iter().any(|a| a.id == "open"))
    .then_some(id)
}

/// Only presses for this login wait for one another.
#[derive(Default)]
pub(super) struct Page(tokio::sync::Mutex<Option<(String, SignInWindow)>>);

/// A repeated press continues in the same tab, even after a redirect.
/// Once handed over, the page belongs to the person.
pub(crate) async fn open(state: &DaemonState, id: &AccountId, warning: &NotificationRow) -> bool {
    let Some(profile) = profile(id).map(str::to_owned) else {
        return false;
    };
    let page = lock(&state.resets().sign_ins)
        .entry(id.clone())
        .or_default()
        .clone();
    let mut waiting = page.0.lock().await;
    let current = state
        .vapor_store()
        .ok()
        .and_then(|db| db.unresolved_notification(&warning.key).ok().flatten());
    if !current.is_some_and(|row| {
        row.id == warning.id && row.life.updated == warning.life.updated && offered(&row).is_some()
    }) {
        return false;
    }
    let previous = waiting.take().filter(|(item, _)| item == &warning.id);
    let factory = state.reset_browser();
    let opened = crate::blocking::run(move || {
        let browser = factory?();
        let until = browser.now() + PERSON_WITHIN;
        if let Some((_, mut page)) = previous {
            match page.reopen(browser.as_ref(), until) {
                Ok(()) => return Some((page, true)),
                // A transient failure is no reason to start a second login.
                Err(SignInError::Unavailable) => return Some((page, false)),
                Err(SignInError::Gone | SignInError::Cancelled) => {}
            }
        }
        let tab = browser.open_tab(USAGE_PAGE, &profile, until).ok()?;
        match SignInWindow::show(browser.as_ref(), &tab, &profile, AGAIN, true, until) {
            Ok(page) => Some((page, true)),
            Err(error) => {
                if error != SignInError::Gone
                    && browser.sign_in_state(&tab, &profile, None, until).is_ok()
                {
                    browser.close_tab(&tab);
                }
                None
            }
        }
    })
    .await;
    if let Ok(Some((page, shown))) = opened {
        *waiting = Some((warning.id.clone(), page));
        shown
    } else {
        false
    }
}
