// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! [sessions.open] The pointer and the reply field share one reading position.
//! Only the session being read keeps wrapped text in memory.

use super::*;
use vapor_proto::home::{Chapter, Moment, MomentKind, Recent};
use vapor_proto::work::{Card, Subject};

#[derive(Default)]
pub(super) struct Document {
    pub id: String,
    pub page: Page,
    pub offset: usize,
    pub height: usize,
    pub rows: Vec<Line>,
    manual: bool,
    turn: usize,
    latest: usize,
    stamp: Option<(u64, u64, Page, u16)>,
    chapters: Vec<Chapter>,
    work: Vec<Card>,
}

impl Document {
    pub fn select(&mut self, page: Page) {
        self.page = page;
        self.manual = false;
    }

    pub fn chapters_above(&self) -> bool {
        self.page == Page::Latest && self.offset > 0 && !self.chapters.is_empty()
    }

    pub fn scroll(&mut self, by: isize) {
        self.manual = true;
        self.offset = self
            .offset
            .saturating_add_signed(by)
            .min(self.rows.len().saturating_sub(self.height));
    }

    pub fn fit(&mut self, height: usize) {
        let end = self.rows.len().saturating_sub(self.height);
        if self.manual && self.offset > 0 && self.offset == end {
            self.offset = self.rows.len().saturating_sub(height);
        }
        self.height = height;
        if !self.manual {
            // Leave a short question above the answer. A long question is one
            // scroll away and never pushes a new answer below the fold.
            self.offset = if self.latest - self.turn <= height / 3 {
                self.turn
            } else {
                self.latest
            };
        }
        self.offset = self.offset.min(self.rows.len().saturating_sub(height));
    }

    fn section(&mut self, title: &str) {
        if !self.rows.is_empty() {
            self.rows.push(Line::new("content", Vec::new()));
        }
        self.rows.push(words(Tone::Name, title));
    }

    fn literal(&mut self, text: &str, width: usize) {
        self.rows.extend(
            wrap(text, width, 0)
                .into_iter()
                .map(|s| words(Tone::Text, s)),
        );
    }

    fn message(&mut self, label: &str, m: &Moment, cx: &Cx) {
        let when = tiles::time(m.at, cx.now, cx.utc_offset);
        let width = usize::from(cx.width);
        let clipped = m.text.ends_with('…') && m.text.chars().count() == Recent::PREVIEW + 1;
        let prefix = if clipped { "Excerpt · " } else { "" };
        self.section(&format!("{prefix}{label} · {when}"));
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
        self.rows.clear();
        self.turn = 0;
        self.latest = 0;
        let width = usize::from(cx.width);
        match page {
            Page::Latest => {
                let mut chapters: Vec<_> = self.chapters.iter().collect();
                chapters.sort_by_key(|c| c.number);
                for c in chapters {
                    if !self.rows.is_empty() {
                        self.rows.push(Line::new("content", Vec::new()));
                    }
                    self.turn = self.rows.len();
                    self.latest = self.turn;
                    let when = tiles::time(c.at, cx.now, cx.utc_offset);
                    let label = format!("Chapter {} · {when}", c.number);
                    self.rows.push(words(Tone::Dim, label));
                    self.rows.extend(
                        wrap(&c.title, width, 0)
                            .into_iter()
                            .map(|s| words(Tone::Title, s)),
                    );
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
                    self.rows.push(words(Tone::Dim, message));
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
                self.rows.extend(
                    crate::work::summary(&self.work, width, tab)
                        .into_iter()
                        .map(|(tone, text)| words(tone, text)),
                );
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
                    self.rows
                        .push(words(Tone::Dim, "Reading earlier messages…"));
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
                self.rows.extend(
                    crate::work::details(&self.work, width)
                        .into_iter()
                        .map(|(tone, text)| words(tone, text)),
                );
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
                    self.rows
                        .push(words(Tone::Dim, "No recorded activity yet."));
                }
            }
        }
    }
}

fn words(tone: Tone, text: impl Into<String>) -> Line {
    Line::new("content", vec![Piece::new(tone, text)])
}
