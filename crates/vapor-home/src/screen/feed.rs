// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.live] Let text arrive at the usual pace. Move whole sessions
//! together, and only when nobody is reading further down the column.

use super::*;
use crate::tiles;
use crate::view::Ground;
use std::cmp::Reverse;
use vapor_proto::home::{MomentKind, Place, Session};

const DWELL: u64 = 4_000;
pub(super) const LATEST: &str = "feed.latest";

#[derive(Default, Debug)]
pub(super) struct Feed {
    order: Vec<String>,
    // None follows new arrivals. Some(0) keeps the top card in place even if
    // the last session above a scrolled page went away.
    offset: Option<usize>,
    page: usize,
    next_move: u64,
    due: Option<u64>,
    keep_until: Option<u64>,
    latest: bool,
}

impl Feed {
    pub(super) fn showing(&self) -> bool {
        self.page != 0
    }

    pub(super) fn visible(&self) -> impl Iterator<Item = &String> {
        self.order
            .iter()
            .skip(self.offset.unwrap_or_default())
            .take(self.page)
    }

    pub(super) fn hide(&mut self) {
        self.page = 0;
        self.due = None;
    }

    pub(super) fn wake_at(&self) -> Option<u64> {
        self.due.or(self.keep_until)
    }

    pub(super) fn wake(&mut self, ms: u64) -> bool {
        let expired = |at: &mut u64| *at <= ms;
        let moved = self.due.take_if(expired).is_some();
        self.keep_until.take_if(expired).is_some() || moved
    }

    pub(super) fn keep(&mut self, ms: u64) {
        self.keep_until = Some(ms.saturating_add(DWELL));
    }

    pub(super) fn scroll(&mut self, by: isize) {
        let offset = self
            .offset
            .unwrap_or_default()
            .saturating_add_signed(by)
            .min(self.order.len().saturating_sub(self.page));
        self.latest = by < 0 && offset == 0;
        self.offset = (offset > 0).then_some(offset);
    }

    pub(super) fn turn(&mut self, down: bool) {
        let page = self.page as isize;
        self.scroll(if down { page } else { -page });
    }

    fn arrange(&mut self, times: HashMap<&str, Secs>, ms: u64, hovering: bool) -> bool {
        // Retire closed sessions even during a hold. Losing an earlier card
        // shouldn't move the one at the top of a scrolled page.
        if let Some(offset) = &mut self.offset {
            *offset = self
                .order
                .iter()
                .take(*offset)
                .filter(|id| times.contains_key(id.as_str()))
                .count();
        }
        self.order.retain(|id| times.contains_key(id.as_str()));
        let mut newest: Vec<_> = times.into_iter().collect();
        newest.sort_unstable_by_key(|&(id, at)| (Reverse(at), id));
        let latest = std::mem::take(&mut self.latest);
        if self
            .order
            .iter()
            .map(String::as_str)
            .eq(newest.iter().map(|&(id, _)| id))
        {
            return false;
        }
        let held = hovering || self.offset.is_some();
        if self.order.is_empty() || latest || (!held && ms >= self.next_move) {
            self.offset = None;
            self.order = newest.into_iter().map(|(id, _)| id.to_owned()).collect();
            self.next_move = ms.saturating_add(DWELL);
            return false;
        }
        if !held {
            self.due = Some(self.next_move);
        }
        held
    }
}

fn eligible(session: &Session) -> bool {
    sessions::readable(session) && session.mission.is_none() && session.place != Place::Nowhere
}

/// A low tile receives output reports even before its transcript is requested.
/// Use event times, never the arrival time of a delayed transcript or a rate change.
fn activity(session: &Session, home: &Home) -> Secs {
    let at = tiles::reported(session, home.live(&session.id)).0;
    home.recent(&session.id)
        .and_then(|recent| recent.moments.last())
        .map_or(at, |moment| at.max(moment.at))
}

impl Screen {
    fn feed_room(&self) -> Option<usize> {
        let room = self.high().saturating_sub(self.head_rows() + 1);
        (self.known
            && self.columns.side.is_some()
            && room >= 12
            && self.focus == Which::Prompt
            && !self.board
            && self.home.needs.is_empty()
            && !self.parts[Which::Sessions as usize].open())
        .then_some(usize::from(room))
    }

    pub(super) fn over_feed(&self) -> bool {
        self.pointer
            .is_some_and(|(col, _)| self.columns.region(col) == Region::Side)
    }

    pub(super) fn release_hover(&mut self) {
        // A request can have controls in its preview. Allow the pointer to
        // travel from its row to those controls without replacing them.
        if self.side.pointed.is_none()
            || self.home.sessions.is_empty()
            || (self.pointer.is_some_and(|(col, _)| {
                col >= self.columns.main.end() && self.columns.region(col) != Region::Tiles
            }) && !matches!(self.side.shown, Some((Which::Sessions, _))))
        {
            return;
        }
        // Remember the exit even if the column is short, a request is open,
        // or only one session is running. The old preview can stay in
        // `kept` until there is room for the feed.
        self.side.pointed = None;
        // Cross the gaps between tiles without flashing the feed between them.
        let crossing = self
            .pointer
            .is_some_and(|(col, _)| self.columns.region(col) == Region::Tiles);
        self.side.feed.keep_until = crossing.then(|| self.ms.saturating_add(HOLD));
        self.stale = true;
    }

    pub(super) fn draw_feed(&mut self, margins: Margins) -> bool {
        let Some(room) = self.feed_room() else {
            return false;
        };
        if self.side.feed.keep_until.is_some() {
            return false;
        }
        let bottom = self.high().saturating_sub(1);
        let part = &self.parts[Which::Sessions as usize];
        let cx = self.cx(Which::Sessions);
        let times: HashMap<_, _> = self
            .home
            .sessions
            .iter()
            .filter(|s| eligible(s))
            .map(|s| (s.id.as_str(), activity(s, &self.home)))
            .collect();
        if times.len() < 2 {
            self.side.feed = Feed::default();
            return false;
        }
        let hovering = self.over_feed();
        let feed = &mut self.side.feed;
        let pending = feed.arrange(times, self.ms, hovering);
        let count = feed.order.len();
        feed.page = (room / 8).max(2).min(count);
        feed.offset = feed.offset.map(|at| at.min(count - feed.page));
        let offset = feed.offset.unwrap_or_default();
        let start = offset + 1;
        let end = offset + feed.page;
        let mut right = Vec::new();
        if feed.offset.is_some() || pending {
            right.push(Token::new(Tone::Title, "↑ Latest").tap(LATEST));
        } else {
            right.push(Token::new(Tone::Dim, "Click to reply").or(1, ""));
        }
        if feed.page < count {
            right.push(Token::new(Tone::Dim, format!("{start}–{end} of {count}")));
        }
        let head = Head {
            name: "Updates",
            right,
            ..Head::of(Which::Sessions)
        };
        let mut lines = head.rows(margins.width, self.tall, false);
        let cx = Cx {
            width: margins.width,
            rows: 1,
            focused: false,
            ..cx
        };
        for (index, id) in feed.visible().enumerate() {
            let height = (room / feed.page + usize::from(index < room % feed.page)).min(12);
            let session = self.home.session(id).unwrap();
            let mut card = part.tile(id, &self.home, &cx);
            fill(&mut card, session, &self.home, &cx, height - 1);
            card.resize(height - 1, Line::blank());
            lines.extend(tiles::whole(session, card, height - 1));
            lines.push(Line::blank());
        }
        self.side.pointed = None;
        self.side.shown = None;
        self.side.detail = false;
        self.side.kept = None;
        self.frame.beside(
            margins,
            0..bottom,
            Which::Sessions,
            lines,
            &mut Scroll::default(),
        );
        self.shade();
        true
    }
}

/// Only words from the current exchange belong under the title. In particular,
/// a new question must not read as if the previous answer was about it.
fn fill(card: &mut Vec<Line>, session: &Session, home: &Home, cx: &Cx, height: usize) {
    let width = cx.width.saturating_sub(2);
    let moments = tiles::past(session, home.recent(&session.id));
    let message = moments.iter().rfind(|m| {
        matches!(
            m.kind,
            MomentKind::Asked | MomentKind::Said | MomentKind::Update
        )
    });
    // Until the transcript arrives, let the Landing subtitle use the space
    // below it for the rest of the watches instead of repeating the summary.
    let watches_only = message.is_none() && tiles::has_landing_summary(session);
    let (label, body) = match message {
        Some(m) if m.kind == MomentKind::Asked => ("You asked", m.text.as_str()),
        Some(m) if m.kind == MomentKind::Update => ("Update", m.text.as_str()),
        Some(m) => ("Answer", m.text.as_str()),
        None if watches_only => ("", ""),
        None => ("Summary", session.summary.as_str()),
    };
    let tag = (!body.is_empty()).then(|| Token::new(Tone::Dim, label));
    card.push(Line {
        indent: 2,
        ..fit::line(
            tiles::identity(session, home, cx),
            tag.into_iter().collect(),
            width,
        )
    });
    if matches!(
        session.state,
        SessionState::NeedsYou | SessionState::WaitingForUsage { .. }
    ) || session.turn_end.is_some()
    {
        let rows = if watches_only {
            height.saturating_sub(card.len())
        } else {
            1
        };
        card.extend(tiles::subtitle(session, home, cx, rows, Tone::Dim));
    } else if let Some(line) = crate::doing::above(session, home, width) {
        card.push(Line { indent: 2, ..line });
    }
    let room = height.saturating_sub(card.len());
    let width = usize::from(width.saturating_sub(1));
    let lines = if message.is_some_and(|m| m.kind == MomentKind::Asked) {
        tiles::begin(body, width, room, 0)
            .into_iter()
            .map(|(word, join)| tiles::row(vec![Piece::new(Tone::Text, word)]).joined(join))
            .collect()
    } else {
        tiles::prose(body, width, room, Tone::Text)
    };
    card.extend(lines.into_iter().map(|line| Line {
        ground: Ground::Soft,
        ..line
    }));
}
