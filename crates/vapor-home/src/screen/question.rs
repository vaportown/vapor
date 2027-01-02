// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.first] Open only the queued question the person can see.
//! The shortcut changes the active editor in Codex. Don't follow a
//! hover, reach into a hidden pane, or retry an unconfirmed shortcut.

use super::*;
use std::collections::HashMap;
use vapor_proto::home::{Given, REVEAL_QUESTION};

#[derive(Default)]
pub(super) struct Reveal {
    waiting: Option<Visible>,
    // Keep the last attempt in each session across a gap in its feed.
    // The person can always retry it with the button.
    tried: HashMap<String, Attempt>,
}

struct Attempt {
    notification: Option<String>,
    seen: String,
}

struct Visible {
    version: (String, String),
    place: (u16, u16),
    due: Option<u64>,
}

impl Reveal {
    pub(super) fn wake_at(&self) -> Option<u64> {
        self.waiting.as_ref()?.due
    }

    pub(super) fn cancel(&mut self) {
        self.waiting = None;
    }

    pub(super) fn tried(&self, n: &Need) -> bool {
        n.session
            .as_ref()
            .and_then(|s| self.tried.get(s))
            .is_some_and(|a| a.notification.as_ref() == Some(&n.id) || n.seen == a.seen)
    }

    pub(super) fn retain(&mut self, home: &Home) {
        if self.tried.is_empty() {
            return;
        }
        // A notification can outlive its editor. Once the editor has
        // arrived, a new question can reuse the notification, but the
        // old version must never open twice.
        for n in &home.needs {
            if let Some(session) = &n.session
                && let Some(a) = self.tried.get_mut(session)
                && queue::codex_question(n)
                && n.kind == NeedKind::Question
                && !n.queued_question()
            {
                a.notification = None;
            }
        }
        self.tried.retain(|session, _| {
            home.session(session).is_some()
                || home
                    .needs
                    .iter()
                    .any(|n| n.session.as_ref() == Some(session))
        });
    }
}

impl Screen {
    pub(super) fn track_reveal(&mut self, request: &HomeRequest) {
        if let HomeRequest::Answer {
            need,
            seen,
            given: Given::One(id),
        } = request
            && vapor_proto::home::question_control(seen, id)
            && let Some(session) = self
                .home
                .needs
                .iter()
                .find(|n| n.id == *need && n.seen == *seen)
                .and_then(|n| n.session.as_ref())
        {
            // Only the latest editor action on this version can end
            // the wait. A retry can use a different navigation button.
            self.asked.retain(|_, a| {
                !matches!(&a.request, HomeRequest::Answer {
                    need: prior, seen: version, given: Given::One(button),
                } if prior == need && version == seen
                    && vapor_proto::home::question_control(version, button))
            });
            if id != REVEAL_QUESTION {
                return;
            }
            self.reveal.tried.insert(
                session.clone(),
                Attempt {
                    notification: Some(need.clone()),
                    seen: seen.clone(),
                },
            );
            self.reveal.cancel();
        }
    }

    fn can_reveal(&self) -> bool {
        self.live_needs != LiveNeeds::Waiting
            && self.connected()
            && !self.missed
            && !self.elsewhere
            && self.held.is_empty()
            && !self.more_comes
            && self.paste_notice.is_none()
            && !self.selection.is_down()
            && !self.selection.reads()
            && self.help.is_none()
            && self.links.is_none()
            && self.inbox.is_none()
            && !self.replies.open()
            && !self.quitting
            && (self.focus == Which::Queue
                || self.focus == Which::Prompt && !self.parts[Which::Prompt as usize].has_draft())
            && !self.is_busy()
            && !self.searching
            && !self.starting()
    }

    pub(super) fn question_shown(&mut self, ms: u64) {
        if self.home.needs.is_empty() || !self.can_reveal() {
            self.reveal.cancel();
            return;
        }
        let visible = self.home.needs.iter().find_map(|need| {
            if !need.queued_question() || self.reveal.tried(need) {
                return None;
            }
            let button = queue::reveal_button(need, self.now)?;
            self.frame
                .rows
                .iter()
                .filter(|r| r.which == Which::Queue && r.region == Region::Main)
                .find_map(|r| {
                    r.spots
                        .iter()
                        .find(|s| s.tap.as_ref() == Some(&button))
                        .map(|s| (need, (s.x, r.y)))
                })
        });
        let Some((need, place)) = visible else {
            self.reveal.cancel();
            return;
        };
        if self
            .reveal
            .waiting
            .as_ref()
            .is_none_or(|w| w.place != place || !queue::is(need, &w.version))
        {
            self.reveal.waiting = Some(Visible {
                version: queue::version(need),
                place,
                due: Some(ms.saturating_add(HOLD)),
            });
        }
    }

    pub(super) fn try_reveal(&mut self) {
        // A queued repaint can move or cover the button. Let the next
        // completed frame confirm its place before spending the timer.
        if self.stale {
            return;
        }
        let Some(due) = self.reveal.wake_at().filter(|due| self.ms >= *due) else {
            return;
        };
        if !self.can_reveal() || self.ms - due > 1000 {
            self.reveal.cancel();
            return;
        }
        let Some(w) = &mut self.reveal.waiting else {
            return;
        };
        // Don't poll a button the person has moved away from.
        w.due = None;
        let version = w.version.clone();
        self.open_question(&version);
    }

    pub(super) fn open_question(&mut self, version: &(String, String)) {
        let cx = self.cx(Which::Queue);
        if let Some(request) =
            self.parts[Which::Queue as usize].reveal_question(version, &self.home, &cx)
        {
            self.ask(Which::Queue, request);
            (self.by_daemon, self.stale) = (true, true);
        }
    }
}
