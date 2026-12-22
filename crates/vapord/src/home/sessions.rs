// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Sessions in Rex's order, with their chapters.

use super::{No, Reply};
use crate::state::DaemonState;
use vapor_proto::home::{
    Chapter, Client, Group, HomeReply, LoginState, Refusal, SUMMARY_FUEL, Session, Summaries, Usage,
};

pub(crate) fn read(_state: &DaemonState) -> (Vec<Group>, Vec<Session>, Vec<Chapter>) {
    (Vec::new(), Vec::new(), Vec::new())
}

pub(crate) async fn find_closed(_state: &DaemonState, _words: String) -> Reply {
    Err(No::not_built())
}

/// Nobody is asked before one of their logins could pay.
pub(crate) fn summaries(state: &DaemonState, usage: &Usage) -> Summaries {
    let could_pay = usage.logins.iter().any(|login| {
        let stopped = matches!(
            login.state,
            LoginState::SignedOut | LoginState::OnHold { .. }
        );
        login.client == Client::Claude && !stopped
    });
    let (host, now) = (&state.host_id().0, DaemonState::now_secs());
    let setting = state
        .vapor_store()
        .ok()
        .and_then(|db| db.auto_summary_status(host, now).ok());
    match setting {
        Some(setting) if setting.enabled => Summaries::On,
        // A no is stored too, so revision 0 means that nobody answered.
        Some(setting) if setting.revision() == 0 && could_pay => Summaries::NotAsked,
        _ => Summaries::Off,
    }
}

/// Stores the person's yes or no.
pub(crate) async fn set_summaries(state: &DaemonState, on: bool) -> Reply {
    let writer = state.clone();
    let stored = crate::blocking::run(move || {
        let db = writer.vapor_store().ok()?;
        let (host, now) = (&writer.host_id().0, DaemonState::now_secs());
        let (source, daily, turn) = match on {
            // The person may have chosen other limits or another model before.
            true if db.auto_summary_status(host, now).ok()?.enabled => return Some(()),
            true => ("all", u64::from(SUMMARY_FUEL), 2),
            false => ("off", 0, 0),
        };
        let stored = db.set_auto_summary(host, source, daily, turn, now);
        stored.ok().map(drop)
    });
    if let Ok(Some(())) = stored.await {
        super::touch(state);
        return Ok(HomeReply::Done);
    }
    Err(No::new(
        Refusal::Failed,
        "Vapor couldn't save that. Try again.",
    ))
}

#[cfg(test)]
#[path = "sessions_tests.rs"]
pub(super) mod tests;
