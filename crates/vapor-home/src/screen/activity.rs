// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A snapshot establishes a baseline. Only a change while the person watches can add light.

use super::{LiveNeeds, Screen};
use crate::layout::{Region, What};
use crate::motion::Cue;
use crate::paint::Painter;
use crate::view::{Form, Tone, Which};
use crate::{queue, tiles};
use vapor_proto::home::{Home, Live, Need, NeedKind, OUTPUT_WINDOW, PullState, Secs, SessionState};

#[derive(Default)]
pub(super) struct Activity {
    selected: Option<Selected>,
    request: Option<Cue>,
}

struct Selected {
    id: String,
    latest: Secs,
    received: Option<Secs>,
    working: bool,
    cue: Option<Cue>,
}

pub(super) fn interrupts(live: &[Live]) -> bool {
    live.iter().any(|item| {
        matches!(
            item,
            Live::Changing(_)
                | Live::Pull {
                    state: PullState::Failed | PullState::Conflicting,
                    ..
                }
        )
    })
}

impl Activity {
    pub(super) fn requests(&mut self, ms: u64, before: &[Need], after: &[Need]) {
        let mut blocking = after.iter().filter(|need| queue::stops(need)).peekable();
        if blocking.peek().is_none() {
            self.request = None;
        } else if blocking.any(|n| {
            !before
                .iter()
                .any(|old| old.id == n.id && old.since == n.since)
        }) {
            self.request = Some(Cue::Request(ms));
        }
    }

    fn observe(&mut self, home: &Home, id: Option<&str>, now: Secs, ms: u64) -> Option<Cue> {
        self.request = self.request.filter(|cue| cue.active(ms));
        let Some(session) = id.and_then(|id| home.session(id)) else {
            self.selected = None;
            return self.request;
        };
        let live = home.live(&session.id);
        let (at, count) = tiles::reported(session, live);
        let report = (count > 0).then_some(at);
        let working = session.state == SessionState::Working && !session.cut_off;
        if self.selected.as_ref().is_none_or(|s| s.id != session.id) {
            self.selected = Some(Selected {
                id: session.id.clone(),
                // After a Look the daemon sends retained output again, even if
                // the snapshot arrived empty. Require a later second of output.
                latest: now,
                received: report,
                working,
                cue: None,
            });
            return self.request;
        }
        let selected = self.selected.as_mut()?;
        let was_working = std::mem::replace(&mut selected.working, working);
        let valid = count > 0 && at <= now;
        let changed = std::mem::replace(&mut selected.received, report) != report;
        let newer = changed && valid && at > selected.latest;
        if valid {
            selected.latest = selected.latest.max(at);
        }
        let needs = || {
            home.needs
                .iter()
                .filter(|n| n.session.as_ref() == Some(&session.id))
        };
        let interrupted = needs().any(|need| queue::stops(need) || need.failed) || interrupts(live);
        let previous = selected.cue.filter(|cue| cue.active(ms));
        selected.cue = if self.request.is_some() || interrupted || session.cut_off {
            None
        } else if session.state == SessionState::Done
            && session.turn_end.is_none()
            && needs().any(|need| need.kind == NeedKind::Review)
        {
            if was_working {
                Some(Cue::Review(ms))
            } else {
                previous.filter(|cue| matches!(cue, Cue::Review(_)))
            }
        } else if working
            && valid
            && at == selected.latest
            && now.saturating_sub(at) < OUTPUT_WINDOW
        {
            // Count changes also occur when older tokens roll out of the window. Only
            // a newer timestamp can start one more pass. A burst queues at most one.
            let fresh = newer && now.saturating_sub(at) <= 3;
            match previous {
                Some(Cue::Output { start, until }) => {
                    let cycle = ms - ms.saturating_sub(start) % Cue::PASS;
                    let until = if fresh { cycle + 2 * Cue::PASS } else { until };
                    Some(Cue::Output { start, until })
                }
                _ if fresh => Some(Cue::Output {
                    start: ms,
                    until: ms + Cue::PASS,
                }),
                _ => None,
            }
        } else {
            None
        };
        self.request.or(selected.cue)
    }
}

impl Screen {
    pub(crate) fn set_motion(&mut self, enabled: bool) {
        self.activity = Activity::default();
        self.replies.voice.set_motion(enabled);
        for part in &mut self.parts {
            part.set_motion(enabled);
        }
        self.stale = true;
    }

    pub(crate) fn paint(&mut self, painter: &mut Painter, rows: u16, ms: u64) -> String {
        self.prepare();
        let cue = if painter.theme.moves()
            && painter.theme.shades().is_some()
            && !self.elsewhere
            && self.connected()
            && self.live_needs != LiveNeeds::Waiting
            && !self.reviewing()
            && !self.searching
            && !self.is_busy()
            && self.help.is_none()
            && self.panel.is_none()
        {
            let row = self.frame.rows.iter().find(|row| {
                row.marked
                    && row.which == Which::Sessions
                    && row.region != Region::Side
                    && row.form == Form::Row
                    && row.cursor.is_none()
                    && row
                        .spots
                        .iter()
                        .any(|s| matches!(&s.what, What::Words(_, Tone::Title)))
                    && !row
                        .spots
                        .iter()
                        .any(|s| matches!(&s.what, What::Words(_, Tone::Match)))
            });
            self.activity
                .observe(&self.home, row.map(|r| r.key.as_str()), self.now, ms)
        } else {
            self.activity = Activity::default();
            None
        };
        painter.draw_with(&self.frame, rows, ms, cue)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample::{self, NOW};
    use vapor_proto::home::{Changing, Now};

    fn working() -> Home {
        let mut home = sample::busy();
        home.sessions.truncate(1);
        home.sessions[0].updated = NOW - 20;
        home.needs.clear();
        home.live = vec![Now {
            id: home.sessions[0].id.clone(),
            live: Vec::new(),
        }];
        home
    }

    // [sessions.live] [screen.fast]
    #[test]
    fn only_new_measured_output_can_extend_a_pass() {
        let mut home = working();
        let id = home.sessions[0].id.clone();
        let mut activity = Activity::default();
        let mut observe = |ms: u64, at, count| {
            home.live[0].live = vec![Live::Output { at, count }];
            activity.observe(&home, Some(&id), NOW - 1 + (ms + 900) / 1_000, ms)
        };
        assert_eq!(observe(0, NOW - 21, 200), None);
        assert_eq!(observe(1, NOW - 4, 200), None);
        assert_eq!(observe(2, NOW - 1, 0), None);
        assert_eq!(observe(3, NOW + 5, 200), None);
        let pass = Cue::Output {
            start: 100,
            until: 2_900,
        };
        assert_eq!(observe(100, NOW, 200), Some(pass));
        assert_eq!(observe(400, NOW, 198), Some(pass));
        let two = Cue::Output {
            start: 100,
            until: 5_700,
        };
        assert_eq!(observe(1_100, NOW + 1, 301), Some(two));
        assert_eq!(observe(2_200, NOW + 2, 360), Some(two));
        assert_eq!(observe(4_400, NOW + 2, 300), Some(two));
        assert_eq!(observe(5_700, NOW + 2, 260), None);
        assert_eq!(observe(5_800, NOW + 1, 2), None);
    }

    // [sessions.live] [screen.fast]
    #[test]
    fn a_late_look_or_a_tick_cannot_replay_output() {
        let mut home = working();
        let id = home.sessions[0].id.clone();
        let mut activity = Activity::default();
        assert_eq!(activity.observe(&home, Some(&id), NOW, 0), None);
        let mut see = |at, now| {
            home.live[0].live = vec![Live::Output { at, count: 250 }];
            activity.observe(&home, Some(&id), now, (now - NOW) * 1_000)
        };
        assert_eq!(see(NOW - 1, NOW), None);
        assert_eq!(see(NOW, NOW), None);
        assert_eq!(see(NOW + 2, NOW), None);
        assert_eq!(see(NOW + 2, NOW + 2), None);
        assert_eq!(see(NOW + 3, NOW + 7), None);
        assert!(matches!(see(NOW + 8, NOW + 8), Some(Cue::Output { .. })));
        assert_eq!(see(NOW + 8, NOW + 18), None);
    }

    // [sessions.live] [screen.fast]
    #[test]
    fn a_request_interrupts_output_and_a_result_plays_only_once() {
        let mut home = working();
        let id = home.sessions[0].id.clone();
        let mut activity = Activity::default();
        let see =
            |activity: &mut Activity, home: &Home, ms| activity.observe(home, Some(&id), NOW, ms);
        let report = Live::Output { at: NOW, count: 50 };
        home.live[0].live = vec![report.clone()];
        assert_eq!(see(&mut activity, &home, 0), None);
        home.live[0].live.clear();
        assert_eq!(see(&mut activity, &home, 10), None);
        home.live[0].live = vec![report.clone()];
        assert_eq!(see(&mut activity, &home, 20), None);
        home.live[0].live.push(Live::Changing(Changing::Switching));
        assert_eq!(see(&mut activity, &home, 30), None);

        home.live[0].live = vec![Live::Doing("Editing file".into())];
        let mut activity = Activity::default();
        assert_eq!(activity.observe(&home, Some(&id), NOW - 1, 40), None);
        home.live[0].live.push(report);
        assert!(matches!(
            see(&mut activity, &home, 50),
            Some(Cue::Output { .. })
        ));
        let mut need = sample::busy().needs.remove(0);
        need.session = Some(id.clone());
        need.kind = NeedKind::Permission;
        need.failed = false;
        home.needs = vec![need];
        activity.requests(60, &[], &home.needs);
        assert_eq!(see(&mut activity, &home, 60), Some(Cue::Request(60)));
        activity.requests(300, &home.needs, &home.needs);
        assert_eq!(see(&mut activity, &home, 460), None);
        home.needs[0].kind = NeedKind::Review;
        home.sessions[0].state = SessionState::Done;
        assert_eq!(see(&mut activity, &home, 500), Some(Cue::Review(500)));
        assert_eq!(see(&mut activity, &home, 900), None);
        assert_eq!(activity.observe(&home, None, NOW, 920), None);
        assert_eq!(see(&mut activity, &home, 950), None);
    }
}
