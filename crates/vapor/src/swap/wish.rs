// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A session is the same in every client: the strongest model there, the same level, and
//! Ultra as it was. What it is stays in the words of the client that it was opened with, so
//! the way back leads to the same model at the same level.

use super::PtySessionRunner;
use super::running::Kept;
use vapor_core::contracts::PoolTransport;
use vapor_core::strength;
use vapor_proto::AccountRecord;
use vapor_proto::dispatch::Started;
use vapor_proto::settings::Quality;
use vapor_providers::model_cache::{self, Lists};

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    /// What the session last ran in its own client, else what it was started with. Nothing
    /// when nobody said.
    fn at_home(&self) -> Option<Started> {
        self.picked().or_else(|| {
            let home = self.config.provider;
            let kept = self.kept.borrow().get(&home).cloned().unwrap_or_default();
            kept.or(Kept::of(home, &self.config.extra_args)).wish(home)
        })
    }

    /// Notes what the session goes on as on this login, when it comes from another client.
    pub(super) fn take_along(&self, login: &AccountRecord, lists: &Lists) {
        let kind = login.provider;
        let wish = match self.at_home() {
            Some(_) if kind == self.config.provider => return,
            Some(wish) => Some(wish),
            // The release before this one handed over a session without what it ran at home.
            None => {
                let kept = self.kept.borrow();
                kept.iter().find_map(|(kind, kept)| kept.wish(*kind))
            }
        };
        let offer = |family| lists.offer(&login.id, family);
        // A level that nobody knows is no reason to go on with less.
        let given = wish.and_then(|wish| {
            let offered = |family| offer(family).map(|offer| offer.efforts);
            let client = model_cache::client(kind);
            let found = strength::counterpart(&wish, client, Quality::Best, offered)?;
            let mut args = offer(found.runs.family)?.args(&found.runs);
            Kept::switch_on(None, &found.runs, &mut args);
            Some(Kept::of(kind, &args))
        });
        if let Some(given) = given {
            let mut kept = self.kept.borrow_mut();
            let kept = kept.entry(kind).or_default();
            kept.stand_for(given, kind, &login.id, lists);
        }
    }
}
