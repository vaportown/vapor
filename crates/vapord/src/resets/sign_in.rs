// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A person can open the missing browser profile directly from the reset warning.

use super::*;
use vapor_store::notifications::NotificationRow;

pub(crate) const LABEL: &str = "Open Claude";
const AGAIN: &str = "After signing in, choose Read again in Vapor’s Usage list.";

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

/// Hand over the new tab without reading it. Close it ourselves only if
/// the handoff fails.
pub(crate) async fn open(state: &DaemonState, id: &AccountId) -> bool {
    let Some(profile) = profile(id).map(str::to_owned) else {
        return false;
    };
    let factory = state.reset_browser();
    let opened = crate::blocking::run(move || {
        let browser = factory?();
        let until = browser.now() + PERSON_WITHIN;
        let tab = browser.open_tab(USAGE_PAGE, &profile, until).ok()?;
        if browser.show_window(&tab, true, Some(AGAIN), until).is_err() {
            browser.close_tab(&tab);
            return None;
        }
        Some(())
    })
    .await;
    matches!(opened, Ok(Some(())))
}
