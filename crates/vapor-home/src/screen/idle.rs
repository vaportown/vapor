// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.first] Try once for a newly arrived request. The screen knows about
//! drafts and its own input. Only the daemon can check the foreground chat.

use super::*;
use vapor_proto::home::IDLE_MS;
use vapor_proto::settings::Setting;

#[derive(Default)]
pub(super) struct Idle {
    waiting: Option<(u64, String, String)>,
    sent: Option<u64>,
    quiet_until: u64,
}

impl Idle {
    pub(super) fn observe(&mut self, ms: u64, old: &[Need], new: &[Need]) {
        if let Some((_, id, seen)) = &self.waiting
            && !new.iter().any(|n| n.id == *id && n.seen == *seen)
        {
            self.waiting = None;
        }
        if self.waiting.is_some() || self.sent.is_some() || ms < self.quiet_until {
            return;
        }
        let fresh = new.iter().find(|n| {
            n.session.is_some()
                && !n.waiting_for_info()
                && matches!(n.kind, NeedKind::Question | NeedKind::Permission)
                && n.reply != Reply::Pane
                && !old.iter().any(|prev| prev.id == n.id)
        });
        if let Some(n) = fresh {
            self.waiting = Some((ms.saturating_add(IDLE_MS), n.id.clone(), n.seen.clone()));
        }
    }

    pub(super) fn cancel(&mut self) {
        self.waiting = None;
        self.sent = None;
    }

    pub(super) fn input(&mut self, input: &Input) {
        match input {
            Input::Ink(_) | Input::Paper(_) | Input::Pictures | Input::NewColors => (),
            // A focus report from Rex can beat the answer to ShowNeed.
            Input::Focus(true) => self.waiting = None,
            _ => self.cancel(),
        }
    }

    pub(super) fn wake_at(&self) -> Option<u64> {
        self.waiting.as_ref().map(|w| w.0)
    }
}

impl Screen {
    fn can_show_need(&self, id: &str, seen: &str) -> bool {
        self.away.is_none()
            && !self.missed
            && self.held.is_empty()
            && self.help.is_none()
            && self.inbox.is_none()
            && !self.replies.open()
            && self.links.is_none()
            && self.paste_notice.is_none()
            && !self.searching
            && !self.quitting
            && matches!(
                self.focus,
                Which::Prompt | Which::Sessions | Which::Missions
            )
            && self.home.settings.confirmed
            && self
                .home
                .settings
                .row(Setting::FocusNeeds)
                .is_some_and(|s| s.on)
            && !self
                .parts
                .iter()
                .any(|part| part.is_busy() || part.has_draft())
            && self.home.needs.iter().any(|n| {
                n.id == id && n.seen == seen && n.reply != Reply::Pane && !n.waiting_for_info()
            })
    }

    pub(super) fn try_show_need(&mut self) {
        let Some((due, need, seen)) = self.idle.waiting.take_if(|w| w.0 <= self.ms) else {
            return;
        };
        // An old timer after wake or reconnect must never take the person away.
        if self.ms - due > 1000 || !self.can_show_need(&need, &seen) {
            return;
        }
        let Some(block) = self.block.clone() else {
            return;
        };
        let Some(vapor_proto::home::Place::Rex { group, .. }) = self
            .home
            .needs
            .iter()
            .find(|n| n.id == need)
            .and_then(|n| self.home.session(n.session.as_deref()?))
            .map(|s| &s.place)
        else {
            return;
        };
        self.ask(
            Which::Queue,
            HomeRequest::ShowNeed {
                group: group.clone(),
                block,
                need,
                seen,
            },
        );
        self.idle.sent = Some(self.asked_so_far);
    }

    pub(super) fn need_shown(&mut self, number: u64, id: &str, seen: &str, reply: HomeReply) {
        if self.idle.sent != Some(number) {
            return;
        }
        self.idle.sent = None;
        if !matches!(reply, HomeReply::Shown { .. }) || !self.can_show_need(id, seen) {
            return;
        }
        self.idle.quiet_until = self.ms.saturating_add(60_000);
        self.focus_request(id);
    }

    /// Return without choosing an answer or putting the cursor in a draft.
    pub(super) fn focus_request(&mut self, id: &str) {
        self.side.pointed = None;
        self.scroll.follow();
        self.set_fold(Which::Queue, false);
        self.move_to(Which::Queue);
        let cx = self.cx(Which::Queue);
        self.parts[Which::Queue as usize].go_to(id, &self.home, &cx);
        self.unread = Some(Since::Pending);
        (self.by_daemon, self.stale) = (true, true);
    }
}
