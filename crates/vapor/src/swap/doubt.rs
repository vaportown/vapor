// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A client draws only what changes. After one control that the screen model doesn't know, or
//! one lost piece of output, Vapor's picture stays wrong for good, and no question or limit is
//! read from it any more. What the client says about itself shows that, and another size makes
//! it draw everything again.

use super::*;
use vapor_proto::ScreenDoubt;

/// The least time between two redraws of one session.
const APART: Duration = Duration::from_secs(10);
/// How long a redraw has to repair the picture.
const REPAIRS_WITHIN: Duration = Duration::from_secs(5);

/// A contradiction, and the state of the client that it belongs to.
type Doubt = (ScreenDoubt, u64);

#[derive(Default)]
pub(super) struct Doubts {
    since: Option<(Doubt, Instant)>,
    /// The client has drawn its screen again for these.
    asked: Vec<Doubt>,
    last: Option<Instant>,
    /// The last redraw, until it is known whether it helped.
    open: Option<Doubt>,
    /// [`VtScreen::unread_moves`] when a state of the client was last read from the picture.
    moves: u64,
    /// The same when the last redraw was reported, with the name of the control.
    named: u64,
    /// When the record is read next, and the limit that it told of last.
    record: Option<(Instant, Option<u64>)>,
}

impl Doubts {
    /// Takes in what the picture contradicts now. Returns the last redraw once it is known
    /// whether it helped.
    fn note(&mut self, doubt: Option<Doubt>, now: Instant) -> Option<(ScreenDoubt, bool)> {
        if self.since.map(|(doubt, _)| doubt) != doubt {
            self.since = doubt.map(|doubt| (doubt, now));
        }
        let open = self.open?;
        let helped = doubt != Some(open);
        let late = self
            .last
            .is_none_or(|at| now.duration_since(at) >= REPAIRS_WITHIN);
        (helped || late).then(|| {
            self.open = None;
            (open.0, helped)
        })
    }

    /// Whether the client has to draw its screen again: once for each doubt that lasts.
    fn due(&mut self, settle: Duration, now: Instant) -> bool {
        let Some((doubt, since)) = self.since else {
            return false;
        };
        let due = now.duration_since(since) >= settle
            && !self.asked.contains(&doubt)
            && self.last.is_none_or(|at| now.duration_since(at) >= APART);
        if due {
            self.asked.retain(|(why, _)| *why != doubt.0);
            self.asked.push(doubt);
            self.open = Some(doubt);
            self.last = Some(now);
        }
        due
    }
}

impl ScreenView {
    // A wrong picture can look like a menu too, so one without a name doesn't count.
    fn shows_question(&self) -> bool {
        self.dialog.is_some()
            || self.startup.is_some()
            || self.approval.is_some()
            || self.folder_question.is_some()
            || self.account_copy.is_some()
            || self.model_change
            || self.side_question
    }
}

impl LivePty {
    /// What the client or its record says and the picture of its screen doesn't show.
    pub(super) fn doubt(
        &mut self,
        view: &ScreenView,
        limit: impl FnOnce(&Self) -> Option<u64>,
        now: Instant,
    ) -> Option<Doubt> {
        let reported = self.reported.as_ref();
        // The client says why it waits. Any other title can be all that the picture kept of a
        // question.
        let opened = matches!(view.panel, Some(ClaudePanel::Opened(_)))
            && reported.is_some_and(ReportedStatuses::unnamed_dialog);
        let asks = view.shows_question()
            || opened
            || is_limit_state(view.classification).is_some()
            || self.stop_screen.get().is_some();
        let works = at_work(view.classification);
        let moves = self.screen.unread_moves();
        if asks || works || view.at_empty_prompt {
            self.doubts.moves = moves;
        }
        let says = self.reported.as_ref().and_then(ReportedStatuses::activity);
        let state = self.reported.as_ref().map_or(0, |reports| reports.changes);
        match says {
            Some(SessionActivity::NeedsYou) if !asks && !self.turn_over() => {
                return Some((ScreenDoubt::Dialog, state));
            }
            Some(SessionActivity::Idle) if works => return Some((ScreenDoubt::Ended, state)),
            Some(SessionActivity::Working) => return None,
            _ if asks || works || view.at_empty_prompt => return None,
            _ => {}
        }
        // Reading the record costs more than a look at the screen.
        let limit = match self.doubts.record {
            Some((next, limit)) if now < next => limit,
            _ => {
                let limit = limit(self);
                self.doubts.record = Some((now + Duration::from_secs(1), limit));
                limit
            }
        };
        let control =
            (self.doubts.moves != moves).then_some((ScreenDoubt::Control, self.doubts.moves));
        limit.map(|at| (ScreenDoubt::Limit, at)).or(control)
    }

    /// Gives a client that draws its screen again its whole `size` back, once it is time.
    pub(super) fn regains(&mut self, size: TermSize) -> bool {
        let due = self.redraw_restore.is_some_and(|at| Instant::now() >= at);
        if due {
            self.redraw_restore = None;
            self.look_ends(Instant::now());
            self.resize(size);
        }
        due
    }
}

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    /// Has the client draw its whole screen again when it contradicts Vapor's picture of it.
    /// No half frame may stand in between, and no keys of the person, who doesn't see the next
    /// client before it takes over. Returns whether it does.
    pub(super) fn look_again(
        &self,
        client: &mut LivePty,
        view: &ScreenView,
        person: Option<&InputRouter>,
        limit: impl FnOnce(&LivePty) -> Option<u64>,
    ) -> bool {
        if !client.screen.frame_complete()
            || !client.screen.drawn_since_resize()
            || !client.output_current()
            || client.looks.on()
        {
            return false;
        }
        let now = Instant::now();
        // A question on the shorter screen can be answered before the size returns.
        // Only a recognized question settles a missing dialog here. Wait for the
        // full size to judge any other change or request another redraw.
        let doubt = if client.redraw_restore.is_some() {
            if !matches!(client.doubts.open, Some((ScreenDoubt::Dialog, _)))
                || !view.shows_question()
            {
                return false;
            }
            None
        } else {
            client.doubt(view, limit, now)
        };
        if let Some((why, helped)) = client.doubts.note(doubt, now) {
            let moves = client.screen.unread_moves();
            let known = std::mem::replace(&mut client.doubts.named, moves) == moves;
            let control = client.screen.unread_control().filter(|_| !known);
            self.emit_event(PoolEvent::ScreenRedrawn(vapor_proto::ScreenRedrawn {
                session_id: self.config.session_id.clone(),
                account_id: client.account.id.clone(),
                provider: client.provider,
                why,
                control: control.map(|control| control.to_string()),
                helped,
                at_secs: now_secs(),
            }));
        }
        if client.redraw_restore.is_some() {
            return false;
        }
        let quiet = Duration::from_millis(INBOX_PERSON_QUIET_MS);
        let typing = person.is_some_and(|router| {
            router.has_draft() || router.since_last_typed().is_some_and(|ago| ago < quiet)
        });
        if typing || !client.doubts.due(self.config.pace.idle_settle, now) {
            return false;
        }
        client.force_redraw(self.size.get());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_doubt_that_lasts_asks_once_and_tells_whether_it_helped() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let settle = Duration::from_secs(1);
        let mut doubts = Doubts::default();
        let first = (ScreenDoubt::Dialog, 1);
        // One that passes by itself asks for nothing.
        assert_eq!(doubts.note(Some(first), at(0)), None);
        assert!(!doubts.due(settle, at(0)));
        assert_eq!(doubts.note(None, at(1)), None);
        assert!(!doubts.due(settle, at(1)));
        // One that lasts asks once, however long it lasts.
        assert_eq!(doubts.note(Some(first), at(2)), None);
        assert!(doubts.due(settle, at(3)));
        assert!(!doubts.due(settle, at(3)));
        assert_eq!(doubts.note(Some(first), at(4)), None);
        assert_eq!(
            doubts.note(Some(first), at(9)),
            Some((ScreenDoubt::Dialog, false))
        );
        assert_eq!(doubts.note(Some(first), at(10)), None);
        assert!(!doubts.due(settle, at(60)));
        // The next state of the client counts again, and two redraws stand apart.
        let next = (ScreenDoubt::Dialog, 2);
        assert_eq!(doubts.note(Some(next), at(61)), None);
        assert!(doubts.due(settle, at(62)));
        assert_eq!(doubts.note(None, at(63)), Some((ScreenDoubt::Dialog, true)));
        let ended = (ScreenDoubt::Ended, 3);
        assert_eq!(doubts.note(Some(ended), at(64)), None);
        assert!(!doubts.due(settle, at(66)));
        assert!(doubts.due(settle, at(72)));
    }
}
