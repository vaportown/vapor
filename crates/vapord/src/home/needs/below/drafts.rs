// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The poll carries only question identifiers until the person opens a draft.
//! A reply goes to that reader once. Neither the feed nor the notification
//! record carries the words or the selected options.

use super::{Below, Held};
use crate::home::needs::{No, OTHER, Reply, changed, menus, say, touch, wire};
use crate::state::DaemonState;
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::oneshot;
use vapor_proto::below::{Draft, Fetch, Writing, pane_draft, pane_version};
use wire::{HomeReply, Need, NeedKind};

pub(super) struct Edit {
    who: Writing,
    // The version on Home names the original question and this edit.
    seen: String,
    read: Option<Read>,
}

struct Read {
    request: u64,
    send: oneshot::Sender<HomeReply>,
    sent: bool,
}

fn writable(need: &Need) -> bool {
    need.kind == NeedKind::Question
        && match &need.reply {
            wire::Reply::Text => true,
            wire::Reply::One { answers } | wire::Reply::Several { answers } => {
                answers.iter().any(|a| a.id == OTHER)
            }
            wire::Reply::Pane => false,
        }
}

impl Edit {
    fn matches(&self, id: &str, seen: &str) -> bool {
        self.who.need == id && self.seen == seen
    }

    fn show(&self, need: &mut Need) {
        let button = say(wire::EDIT_DRAFT, "Edit draft…");
        match &mut need.reply {
            wire::Reply::Text => {
                need.reply = wire::Reply::One {
                    answers: vec![button],
                }
            }
            wire::Reply::One { answers } | wire::Reply::Several { answers } => {
                let Some(write) = answers.iter_mut().find(|a| a.id == OTHER) else {
                    return;
                };
                *write = button;
            }
            wire::Reply::Pane => return,
        }
        if let Some(decision) = &mut need.decision {
            decision.original = Some(need.seen.clone());
        }
        need.seen.clone_from(&self.seen);
    }

    fn receive(&mut self, need: &Need, draft: Draft) {
        let Some(reader) = self.read.take_if(|r| r.sent && r.request == draft.request) else {
            return;
        };
        if !vapor_core::question::shareable(&draft.text.0) {
            return;
        }
        let picks = draft.picks;
        if !picks.is_empty() {
            let wire::Reply::Several { answers } = &need.reply else {
                return;
            };
            if !vapor_notify::question::valid_picks(&picks, answers.len())
                || !picks
                    .iter()
                    .all(|i| answers.get(*i).is_some_and(|a| a.id.parse() == Ok(*i)))
            {
                return;
            }
        }
        let _ = reader.send.send(HomeReply::PaneDraft {
            text: draft.text,
            picks,
        });
    }
}

impl Held<'_> {
    /// [queue.changed] Reconcile the wrapper's report with the daemon's
    /// own list. A renewal may arrive while Home waits for its copy.
    pub(super) fn drafts(
        &self,
        state: &DaemonState,
        needs: &[Need],
        writing: &[Writing],
        draft: Option<Draft>,
    ) -> Option<Fetch> {
        // A wrapper cannot choose the destination for an edit. Keep
        // exactly one report, for the current version of its own field.
        let mut reports = HashMap::new();
        for who in writing {
            reports
                .entry(who.need.as_str())
                .and_modify(|slot| *slot = None)
                .or_insert(Some(who));
        }
        let fields: HashMap<_, _> = needs
            .iter()
            .filter(|n| writable(n) && n.session.as_deref() == Some(self.session))
            .filter_map(|n| {
                let who = reports.get(n.id.as_str()).copied().flatten()?;
                (who.seen == n.seen).then_some((n.id.as_str(), (n, who)))
            })
            .collect();
        let mut sessions = self.below.lock();
        let row = sessions
            .rows
            .get_mut(self.session)
            .filter(|r| r.request == self.request)?;
        let before = row.edits.len();
        row.edits.retain(|edit| {
            fields
                .get(edit.who.need.as_str())
                .is_some_and(|(_, who)| **who == edit.who)
        });
        let mut changed = std::mem::take(&mut row.reset) || before != row.edits.len();
        for (need, who) in fields.into_values() {
            if !row.edits.iter().any(|e| e.who.need == need.id)
                && let Some(nonce) = menus::registration()
            {
                row.edits.push(Edit {
                    who: who.clone(),
                    seen: pane_version(nonce, need),
                    read: None,
                });
                changed = true;
            }
        }
        if let Some(draft) = draft
            && let Some(edit) = row
                .edits
                .iter_mut()
                .find(|e| e.read.as_ref().is_some_and(|r| r.request == draft.request))
            && let Some(need) = needs.iter().find(|n| n.id == edit.who.need)
        {
            edit.receive(need, draft);
        }
        let fetch = row.edits.iter_mut().find_map(|edit| {
            let read = edit
                .read
                .as_mut()
                .filter(|r| !r.sent && !r.send.is_closed())?;
            read.sent = true;
            Some(Fetch {
                writing: edit.who.clone(),
                request: read.request,
            })
        });
        drop(sessions);
        if changed {
            touch(state);
        }
        fetch
    }
}

impl Below {
    pub(in crate::home::needs) fn forget(&self, session: &str) {
        let mut sessions = self.lock();
        sessions.rows.remove(session);
        sessions.opened.remove(session);
    }

    pub(in crate::home::needs) fn offer(&self, needs: &mut [Need]) {
        let sessions = self.lock();
        for need in needs.iter_mut().filter(|n| writable(n)) {
            if let Some(session) = need.session.as_ref()
                && let Some(row) = sessions.rows.get(session).filter(|r| r.count())
                && let Some(edit) = row
                    .edits
                    .iter()
                    .find(|e| e.who.need == need.id && e.who.seen == need.seen)
            {
                edit.show(need);
            }
        }
    }

    /// [queue.answer-once] Resolve the version before going through the
    /// usual answer path. Neither this lookup nor a fetch submits anything.
    pub(in crate::home::needs) fn original(&self, id: &str, seen: String) -> Result<String, No> {
        if !pane_draft(&seen) {
            return Ok(seen);
        }
        self.lock()
            .rows
            .values()
            .filter(|r| r.count())
            .flat_map(|r| &r.edits)
            .find(|e| e.matches(id, &seen))
            .map(|e| e.who.seen.clone())
            .ok_or_else(changed)
    }

    fn fetch(&self, id: &str, seen: &str) -> Result<oneshot::Receiver<HomeReply>, No> {
        let mut sessions = self.lock();
        sessions.last += 1;
        let request = sessions.last;
        let edit = sessions
            .rows
            .values_mut()
            .filter(|r| r.count())
            .flat_map(|r| &mut r.edits)
            .find(|e| e.matches(id, seen))
            .ok_or_else(changed)?;
        if edit.read.as_ref().is_some_and(|r| !r.send.is_closed()) {
            return Err(changed());
        }
        let (send, rx) = oneshot::channel();
        edit.read = Some(Read {
            request,
            send,
            sent: false,
        });
        Ok(rx)
    }

    pub(in crate::home::needs) async fn read_draft(
        &self,
        state: &DaemonState,
        id: &str,
        seen: &str,
    ) -> Reply {
        let rx = self.fetch(id, seen)?;
        touch(state);
        let wait = Duration::from_millis(vapor_notify::question::LIFETIME_MS);
        let copy = tokio::time::timeout(wait, rx)
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(changed)?;
        self.original(id, seen.to_owned())?;
        Ok(copy)
    }
}
