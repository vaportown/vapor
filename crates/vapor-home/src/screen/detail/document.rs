// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! [sessions.open] The pointer and the reply field share one reading position.
//! Only the session being read keeps wrapped text in memory.

use super::*;
use crate::view::Ground;
use vapor_proto::home::{Chapter, Moment, MomentKind, Recent};
use vapor_proto::work::{Card, Subject};

/// Store the text once. Run boundaries replace a String per word, and row
/// boundaries replace a Line and its allocations for every offscreen row.
#[derive(Default)]
pub(super) struct Rows {
    text: String,
    runs: Vec<(usize, Tone)>,
    ends: Vec<(usize, u16, Ground)>,
}

impl Rows {
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    pub fn span(&mut self, tone: Tone, text: &str) {
        self.text.push_str(text);
        self.runs.push((self.text.len(), tone));
    }

    pub fn finish(&mut self, indent: u16, ground: Ground) {
        self.ends.push((self.runs.len(), indent, ground));
    }

    fn push(&mut self, tone: Tone, text: &str) {
        self.span(tone, text);
        self.finish(0, Ground::None);
    }

    pub fn line(&self, index: usize) -> Line {
        let (end, indent, ground) = self.ends[index];
        let first = if index == 0 {
            0
        } else {
            self.ends[index - 1].0
        };
        let mut start = if first == 0 {
            0
        } else {
            self.runs[first - 1].0
        };
        let left = self.runs[first..end]
            .iter()
            .map(|&(to, tone)| {
                let piece = Piece::new(tone, &self.text[start..to]);
                start = to;
                piece
            })
            .collect();
        Line {
            indent,
            ground,
            ..Line::new("content", left)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Anchor {
    Start,
    End,
    Chapter(u32),
    Message(MomentKind, Secs),
}

#[derive(Default)]
pub(super) struct Document {
    pub id: String,
    pub page: Page,
    pub offset: usize,
    pub height: usize,
    pub rows: Rows,
    sections: Vec<(Anchor, usize)>,
    position: Option<(Anchor, usize)>,
    turn: usize,
    latest: usize,
    stamp: Option<(u64, u64, Page, u16)>,
    chapters: Vec<Chapter>,
    work: Vec<Card>,
}

impl Document {
    pub fn select(&mut self, page: Page) {
        self.page = page;
        self.position = None;
    }

    pub fn chapters_above(&self) -> bool {
        self.page == Page::Latest && self.offset > 0 && !self.chapters.is_empty()
    }

    pub fn scroll(&mut self, by: isize) {
        let end = self.rows.len().saturating_sub(self.height);
        let next = self.offset.saturating_add_signed(by).min(end);
        if next == self.offset {
            return;
        }
        self.offset = next;
        // A full question or a new chapter can arrive above the words on
        // screen. Keep the distance into the section the person scrolled to.
        self.position = Some(if next == end {
            (Anchor::End, 0)
        } else if let Some(&(anchor, start)) =
            self.sections.iter().rev().find(|(_, row)| *row <= next)
        {
            (anchor, next - start)
        } else {
            (Anchor::Start, next)
        });
    }

    pub fn fit(&mut self, height: usize) {
        self.height = height;
        let end = self.rows.len().saturating_sub(height);
        let selected = self.position.and_then(|(anchor, delta)| match anchor {
            Anchor::End => Some(end),
            Anchor::Start => Some(delta),
            // Several tool calls can share a second. Keep the nearest match.
            _ => self
                .sections
                .iter()
                .filter(|(key, _)| *key == anchor)
                .map(|(_, start)| start + delta)
                .min_by_key(|row| self.offset.abs_diff(*row)),
        });
        // Leave a short question above the answer. A long question is one
        // scroll away and never pushes a new answer below the fold.
        let latest = if self.latest - self.turn <= height / 3 {
            self.turn
        } else {
            self.latest
        };
        if selected.is_none() {
            self.position = None;
        }
        self.offset = selected.unwrap_or(latest).min(end);
    }

    fn section(&mut self, title: &str) {
        if !self.rows.is_empty() {
            self.rows.finish(0, Ground::None);
        }
        self.rows.push(Tone::Name, title);
    }

    fn literal(&mut self, text: &str, width: usize) {
        for line in wrap(text, width, 0) {
            self.rows.push(Tone::Text, &line);
        }
    }

    fn message(&mut self, label: &str, m: &Moment, cx: &Cx) {
        let when = tiles::time(m.at, cx.now, cx.utc_offset);
        let width = usize::from(cx.width);
        let clipped = m.text.ends_with('…') && m.text.chars().count() == Recent::PREVIEW + 1;
        let prefix = if clipped { "Excerpt · " } else { "" };
        self.section(&format!("{prefix}{label} · {when}"));
        self.sections
            .push((Anchor::Message(m.kind, m.at), self.rows.len() - 1));
        if matches!(
            m.kind,
            MomentKind::Asked | MomentKind::Said | MomentKind::Update
        ) {
            markdown::render(&mut self.rows, &m.text, width);
        } else {
            self.literal(&m.text, width);
        }
    }

    pub fn read(&mut self, session: &Session, home: &Home, cx: &Cx) {
        if self.id != session.id {
            *self = Self {
                id: session.id.clone(),
                ..Self::default()
            };
        }
        let recent = home.recent(&session.id);
        let moments = tiles::past(session, recent);
        let said = moments.iter().rposition(|m| m.kind == MomentKind::Said);
        let asked = moments.iter().rposition(|m| m.kind == MomentKind::Asked);
        let waiting = matches!(
            session.state,
            SessionState::NeedsYou | SessionState::WaitingForUsage { .. }
        );
        let page = self.page;
        // Changes to another session must not rewrap a long answer. A chapter or
        // review can arrive with no change to the transcript's sequence number.
        let version = if waiting || said.is_none() || page == Page::History {
            home.version
        } else {
            0
        };
        let stamp = (version, recent.map_or(0, |r| r.seq), page, cx.width);
        let work = home.work.iter().filter(|card| {
            page != Page::History
                && matches!(&card.owner, Subject::Session(id) if id == &session.id)
        });
        let chapters = home
            .chapters
            .iter()
            .filter(|c| page == Page::Latest && c.session == session.id);
        if self.stamp == Some(stamp)
            && self.work.iter().eq(work.clone())
            && self.chapters.iter().eq(chapters.clone())
        {
            return;
        }
        self.stamp = Some(stamp);
        self.work.clear();
        self.work.extend(work.cloned());
        self.chapters.clear();
        self.chapters.extend(chapters.cloned());
        self.rows = Rows::default();
        self.sections.clear();
        self.turn = 0;
        self.latest = 0;
        let width = usize::from(cx.width);
        match page {
            Page::Latest => {
                let mut chapters: Vec<_> = self.chapters.iter().collect();
                chapters.sort_by_key(|c| c.number);
                for c in chapters {
                    if !self.rows.is_empty() {
                        self.rows.finish(0, Ground::None);
                    }
                    self.turn = self.rows.len();
                    self.latest = self.turn;
                    let when = tiles::time(c.at, cx.now, cx.utc_offset);
                    let label = format!("Chapter {} · {when}", c.number);
                    self.sections
                        .push((Anchor::Chapter(c.number), self.rows.len()));
                    self.rows.push(Tone::Dim, &label);
                    for line in wrap(&c.title, width, 0) {
                        self.rows.push(Tone::Match, &line);
                    }
                    markdown::render(&mut self.rows, &c.summary, width);
                }
                // The current exchange follows the summaries in reading order.
                // The agent can send several answers, or a request can still be pending.
                if said.is_none()
                    && !waiting
                    && !session.summary.is_empty()
                    && !self.chapters.iter().any(|c| c.summary == session.summary)
                {
                    self.latest = self.rows.len() + usize::from(!self.rows.is_empty());
                    self.section("Summary");
                    markdown::render(&mut self.rows, &session.summary, width);
                }
                let mut turn = false;
                let last = asked.max(said);
                let update = moments
                    .iter()
                    .rposition(|m| m.kind == MomentKind::Update)
                    .filter(|index| Some(*index) > last);
                for (index, m) in moments.iter().enumerate() {
                    let label = if Some(index) == asked {
                        "You asked"
                    } else if Some(index) == said {
                        if asked > said {
                            "Previous answer"
                        } else {
                            "Latest answer"
                        }
                    } else if Some(index) == update {
                        "Latest update"
                    } else {
                        continue;
                    };
                    self.latest = self.rows.len() + usize::from(!self.rows.is_empty());
                    if !turn || Some(index) == asked {
                        self.turn = self.latest;
                        turn = true;
                    }
                    self.message(label, m, cx);
                }
                if !turn && !waiting && session.summary.is_empty() {
                    let message = match session.state {
                        _ if recent.is_some_and(|r| r.more) => "Reading earlier messages…",
                        SessionState::Working => "Waiting for an answer.",
                        _ => "No answer to show yet.",
                    };
                    self.latest = self.rows.len();
                    self.rows.push(Tone::Dim, message);
                }
                if waiting {
                    self.latest = self.rows.len() + usize::from(!self.rows.is_empty());
                    self.section(draw::status(session));
                    if let Some(need) = tiles::need(session, home) {
                        self.literal(&need.text, width);
                        if let Some(detail) = &need.detail {
                            self.literal(detail, width);
                        }
                    } else {
                        self.literal(&tiles::doing(session, home, cx), width);
                    }
                }
                let tab = if cx.width < 35 { "Log" } else { "Activity" };
                for (tone, line) in crate::work::summary(&self.work, width, tab) {
                    self.rows.push(tone, &line);
                }
            }
            Page::History => {
                self.section("Session");
                self.literal(&session.title, width);
                self.literal(&session.folder, width);
                if let Some(branch) = &session.branch {
                    self.literal(branch, width);
                }
                if session.state != SessionState::NeedsYou && !session.summary.is_empty() {
                    self.section("Summary");
                    markdown::render(&mut self.rows, &session.summary, width);
                }
                if recent.is_some_and(|r| r.more) {
                    self.rows.push(Tone::Dim, "Reading earlier messages…");
                }
                for m in moments {
                    match m.kind {
                        MomentKind::Asked => self.message("You", m, cx),
                        MomentKind::Said => self.message("Answer", m, cx),
                        _ => {}
                    }
                }
            }
            Page::Activity => {
                for (tone, line) in crate::work::details(&self.work, width) {
                    self.rows.push(tone, &line);
                }
                for m in moments {
                    let label = match m.kind {
                        MomentKind::Said | MomentKind::Asked => continue,
                        MomentKind::Update => "Update",
                        MomentKind::ReasoningSummary => "Thinking summary",
                        MomentKind::Agent => "Agent",
                        MomentKind::Edited => "Edit",
                        MomentKind::Ran => "Command",
                        MomentKind::Read => "Read",
                        MomentKind::Used => "Tool",
                    };
                    self.latest = self.rows.len() + usize::from(!self.rows.is_empty());
                    self.turn = self.latest;
                    self.message(label, m, cx);
                    for line in &m.lines {
                        self.literal(&line.text, width);
                    }
                }
                if self.rows.is_empty() {
                    self.rows.push(Tone::Dim, "No recorded activity yet.");
                }
            }
        }
    }
}
