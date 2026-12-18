// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Read one selected conversation. Only an open reader can request its history.

mod timeline;

use super::{SessionSource, TuiAction, TuiState};
use crate::{
    document::{Document, row_starts, source_text},
    pointer::WidgetId,
    ui::{SEPARATOR, color, shortcut_rows_with_separator},
    wrapped::Wrapped,
};
use crossterm::event::KeyCode as Key;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use serde::Deserialize;
use std::{cell::RefCell, sync::Arc};
use vapor_proto::{
    chapters::{
        ChapterQuery, ChapterSummary, SessionSummaries, SessionSummary, TurnQuery, TurnSummary,
    },
    surface,
};

#[derive(Clone, Deserialize, PartialEq)]
struct Chapter {
    #[serde(flatten)]
    info: ChapterSummary,
    turns: Option<Vec<TurnSummary>>,
    #[serde(skip)]
    prior: Option<timeline::Prior>,
}

// Pending originals belong to the short-lived grid preview. Never keep them in the reader.
#[derive(Clone, Deserialize, PartialEq)]
struct History {
    state: String,
    host_id: String,
    task_id: String,
    session_id: Option<String>,
    trail_session_id: String,
    source: String,
    chapters: Vec<Chapter>,
    latest_turn: Option<TurnSummary>,
}

fn valid(text: &str, limit: usize) -> bool {
    !text.trim().is_empty() && text.chars().count() <= limit
}

impl SessionSource {
    pub(super) fn has_chapter_reference(&self) -> bool {
        // A Mission pass can bind the native conversation through receipts.
        // Only the daemon can attest to those files, after an explicit request.
        let pass = self
            .wrapper
            .as_ref()
            .and_then(|id| id.0.strip_prefix("mission-"));
        if pass.is_some_and(|id| id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit())) {
            return false;
        }
        self.native.as_ref().map_or(pass.is_some(), |native| {
            native["provider"] == self.provider.as_str()
                && native["id"]
                    .as_str()
                    .is_some_and(vapor_proto::is_conversation_id)
        })
    }
}

impl History {
    fn original(&self, turn: &TurnSummary) -> Option<TurnQuery> {
        if !vapor_proto::chapters::has_original(&turn.summary) {
            return None;
        }
        let query = TurnQuery {
            host_id: self.host_id.clone(),
            task_id: self.task_id.clone(),
            session_id: self.session_id.clone()?,
            trail_session_id: self.trail_session_id.clone(),
            turn: turn.turn,
            exchange_id: turn.exchange_id.clone(),
        };
        query.valid().then_some(query)
    }

    fn read(
        value: serde_json::Value,
        query: &ChapterQuery,
        source: &SessionSource,
        confirmed_trail: Option<&str>,
    ) -> Option<Self> {
        let mut value = value;
        let earlier = value.as_object_mut()?.remove("earlier");
        let mut history: Self = serde_json::from_value(value).ok()?;
        let provider = source.provider.as_str();
        let trail = &history.trail_session_id;
        if let Some(previous) = confirmed_trail {
            if previous != trail {
                return None;
            }
        } else if let Some(native) = &source.native {
            if vapor_app_core::presenter::trail_session_id(provider, native["id"].as_str()?)?
                != *trail
            {
                return None;
            }
        } else {
            // Only a Mission can supply the missing native binding through its receipts.
            if !vapor_proto::chapters::valid_trail_id(trail) || trail.split_once(':')?.0 != provider
            {
                return None;
            }
        }
        history.join(query, earlier)?;
        Some(history)
    }

    // A receipt-only host can omit the compact Trail binding. An explicit
    // identity must agree even when the two conversations have identical text.
    fn same_source(&self, row: &SessionSummary) -> bool {
        row.task_id == self.task_id
            && row.session_id == self.session_id
            && row.source == self.source
            && row
                .trail_session_id
                .as_ref()
                .is_none_or(|id| id == &self.trail_session_id)
    }

    /// A compact refresh omits ordinary indexed activity. Pending previews expire
    /// independently and cannot change the identity of a completed chapter.
    fn matches(&self, batch: &SessionSummaries) -> bool {
        if batch.host_id != self.host_id {
            return false;
        }
        let Some(row) = batch.sessions.iter().find(|r| r.task_id == self.task_id) else {
            return self.source == "indexed_activity"
                || self.chapters.last().is_none_or(|c| c.prior.is_some());
        };
        self.chapters.last().is_some_and(|current| {
            current.prior.is_none()
                && self.same_source(row)
                && row.chapter == current.info
                && Some(&row.latest_turn)
                    == current
                        .turns
                        .as_ref()
                        .and_then(|t| t.last())
                        .or(self.latest_turn.as_ref())
        })
    }

    fn collapse(&mut self, index: usize) -> bool {
        let Some(mut turns) = self.chapters.get_mut(index).and_then(|c| c.turns.take()) else {
            return false;
        };
        let last = self.chapters.len() == index + 1;
        if let Some(prior) = &self.chapters[index].prior {
            if last
                || self.chapters[index + 1]
                    .prior
                    .as_ref()
                    .is_none_or(|next| next.trail != prior.trail)
            {
                self.chapters[index]
                    .prior
                    .as_mut()
                    .expect("previous source")
                    .latest = turns.pop();
            }
        } else if last {
            self.latest_turn = turns.pop();
        }
        true
    }

    fn accepts(&self, query: &ChapterQuery) -> bool {
        let turn = |row: &TurnSummary, n| {
            row.turn == n && !row.exchange_id.is_empty() && valid(&row.summary, 512)
        };
        if self.state != "ready"
            || self.host_id != query.host_id
            || self.task_id != query.task_id
            || self.session_id != query.session_id
            || !matches!(
                self.source.as_str(),
                "supplied_digests" | "indexed_activity"
            )
        {
            return false;
        }
        let mut previous = 0;
        let mut expanded = None;
        for chapter in &self.chapters {
            let c = &chapter.info;
            if c.first_turn != previous + 1
                || c.last_turn < c.first_turn
                || c.last_turn > 8192
                || !valid(&c.summary, 2048)
                || c.title.as_ref().is_some_and(|s| !valid(s, 96))
            {
                return false;
            }
            if let Some(turns) = &chapter.turns
                && (expanded.replace(c.first_turn).is_some()
                    || turns.len() != (c.last_turn - previous) as usize
                    || !turns
                        .iter()
                        .enumerate()
                        .all(|(i, t)| turn(t, c.first_turn + i as u32)))
            {
                return false;
            }
            previous = c.last_turn;
        }
        expanded == query.expand
            && match self.chapters.last() {
                Some(c) if c.turns.is_none() => {
                    self.latest_turn.as_ref().is_some_and(|t| turn(t, previous))
                }
                _ => self.latest_turn.is_none(),
            }
    }
}

#[derive(Clone)]
struct TurnLink {
    bytes: std::ops::Range<usize>,
    query: TurnQuery,
}

#[derive(Clone)]
pub(crate) struct Reader {
    selected: SessionSource,
    scope: [u8; 32],
    pending: Option<Arc<ChapterQuery>>,
    recheck: Option<Arc<ChapterQuery>>,
    confirmed: Option<Arc<ChapterQuery>>,
    // A failed expansion discards the page. Keep the Mission's first verified
    // Trail ID until the reader closes so a retry cannot switch conversations.
    confirmed_trail: Option<String>,
    saw_batch: bool,
    history: Option<History>,
    index: usize,
    links: Vec<TurnLink>,
    cursor: usize,
    page: Document,
    rows: RefCell<(u16, Vec<usize>)>,
}

impl std::fmt::Debug for Reader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reader").finish_non_exhaustive()
    }
}

// spec[impl session.timeline.chapter-reader]
impl TuiState {
    fn chapter_source(&self) -> Option<&SessionSource> {
        if !self.showing_sessions() {
            return None;
        }
        let task = self.selected_task()?;
        let only = super::unique_session(&self.tasks, &task.host_id.as_ref()?.0, &task.id)?;
        self.summary_sources
            .iter()
            .find(|s| s.matches(task) && s.matches(only) && s.has_chapter_reference())
    }

    pub(crate) fn may_read_chapters(&self) -> bool {
        self.chapter_source().is_some()
    }

    fn chapter_scope(&self) -> Option<[u8; 32]> {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        serde_json::to_writer(
            &mut digest,
            &vapor_proto::chapters::visit_scope(self.selected_task()?),
        )
        .ok()?;
        Some(digest.finalize().into())
    }

    pub(crate) fn open_chapters(&mut self) -> Option<TuiAction> {
        let selected = self.chapter_source()?.clone();
        let scope = self.chapter_scope()?;
        self.close_original();
        self.editor = vapor_app_core::InputMode::Normal;
        self.chapters = Some(Box::new(Reader {
            selected,
            scope,
            pending: None,
            recheck: None,
            confirmed: None,
            confirmed_trail: None,
            saw_batch: false,
            history: None,
            index: 0,
            links: Vec::new(),
            cursor: 0,
            page: Default::default(),
            rows: Default::default(),
        }));
        self.chapter_key(Key::Enter)
    }

    pub(super) fn close_chapters(&mut self) {
        if self.chapters.take().is_some() {
            self.close_original();
            self.detail_reader.clear();
            self.frame.borrow_mut().clear();
        }
    }

    pub(super) fn check_chapters(&mut self) {
        if let Some(open) = &self.chapters
            && (Some(&open.selected) != self.chapter_source()
                || self.chapter_scope() != Some(open.scope))
        {
            self.close_chapters();
        }
    }

    /// An older host can verify a chapter the person opened, but cannot bind
    /// a compact row to a native conversation. Recheck only the open chapter.
    pub fn native_chapter_query(&mut self) -> Option<Arc<ChapterQuery>> {
        let open = self.chapters.as_mut()?;
        open.selected.native.as_ref()?;
        let h = open.history.as_ref()?;
        if open.pending.is_some() {
            return None;
        }
        let query = open.confirmed.as_mut()?;
        // A local collapse keeps the identity of the outstanding read. The
        // next recheck need not fetch turns the person has since hidden.
        if query.expand.is_some() && !h.chapters.iter().any(|c| c.turns.is_some()) {
            let next = Arc::make_mut(query);
            next.expand = None;
            next.earlier = None;
        }
        Some(query.clone())
    }

    pub fn apply_receipt_summaries(
        &mut self,
        read: &super::SummaryRead,
        rows: SessionSummaries,
        check: Option<(Arc<ChapterQuery>, serde_json::Value)>,
    ) -> bool {
        self.apply_checked_summaries(read, rows, check, false)
    }

    pub fn apply_timeline_summaries(
        &mut self,
        read: &super::SummaryRead,
        rows: SessionSummaries,
        query: Arc<ChapterQuery>,
        value: serde_json::Value,
    ) -> bool {
        self.apply_checked_summaries(read, rows, Some((query, value)), true)
    }

    fn apply_checked_summaries(
        &mut self,
        read: &super::SummaryRead,
        rows: SessionSummaries,
        check: Option<(Arc<ChapterQuery>, serde_json::Value)>,
        covers_native: bool,
    ) -> bool {
        if !read.is_current(self) {
            return false;
        }
        if let Some((query, value)) = check
            && let Some(open) = &mut self.chapters
            && open.pending.is_none()
            && open
                .confirmed
                .as_ref()
                .is_some_and(|id| Arc::ptr_eq(id, &query))
            && !open.confirm(&query, value, None)
        {
            self.close_chapters();
        }
        self.apply_batch(read, Some(rows), covers_native)
    }

    // spec[impl session.timeline.live-history]
    pub(super) fn refresh_chapters(&mut self, next: &SessionSummaries, covers_native: bool) {
        if let Some(open) = self.chapters.as_mut()
            && (covers_native || open.selected.native.is_none())
        {
            open.saw_batch = true;
            if open.history.as_ref().is_some_and(|h| !h.matches(next))
                && !open.check_advance(next, self.summaries.as_ref())
            {
                self.close_chapters();
            }
        }
    }

    pub fn pending_chapters(&self) -> Option<&Arc<ChapterQuery>> {
        let open = self.chapters.as_ref()?;
        open.pending.as_ref().or(open.recheck.as_ref())
    }

    pub fn finish_chapters(
        &mut self,
        request: &Arc<ChapterQuery>,
        reply: Option<serde_json::Value>,
    ) -> bool {
        self.check_chapters();
        let Some(open) = self.chapters.as_mut() else {
            return false;
        };
        if open
            .recheck
            .as_ref()
            .is_some_and(|q| Arc::ptr_eq(q, request))
        {
            open.recheck = None;
            if let (Some(value), Some(rows)) = (reply, &self.summaries)
                && open.confirm(request, value, Some(rows))
            {
                open.confirmed = Some(Arc::clone(request));
                self.frame.borrow_mut().clear();
                return true;
            }
            self.clear_session_summaries();
            return false;
        }
        let Some(pending) = &open.pending else {
            return false;
        };
        if !Arc::ptr_eq(pending, request) {
            return false;
        }
        // Keep the exact earlier target only for a lost or temporarily
        // unavailable read. A revoked or stale source needs a fresh overview.
        let retry_earlier = request.earlier.is_some()
            && reply.as_ref().is_none_or(|body| {
                body["state"] == "unavailable"
                    && matches!(
                        body["reason"].as_str(),
                        Some("reader_busy" | "host_unavailable")
                    )
            });
        open.history = reply.and_then(|body| {
            History::read(
                body,
                request,
                &open.selected,
                open.confirmed_trail.as_deref(),
            )
        });
        open.confirmed = open
            .pending
            .take()
            .filter(|_| open.history.is_some() || retry_earlier);
        open.index = 0;
        if let Some(history) = &open.history {
            if open.saw_batch
                && self
                    .summaries
                    .as_ref()
                    .is_some_and(|batch| !history.matches(batch))
            {
                self.close_chapters();
                return false;
            }
            if !history.has_earlier()
                && request.timeline.is_some()
                && let Some(query) = &mut open.confirmed
            {
                Arc::make_mut(query).timeline = None;
            }
            open.confirmed_trail
                .get_or_insert_with(|| history.trail_session_id.clone());
            open.index = history
                .chapters
                .iter()
                .position(|c| c.turns.is_some())
                .unwrap_or_else(|| history.chapters.len().saturating_sub(1));
        }
        open.layout();
        self.detail_reader.clear();
        self.frame.borrow_mut().clear();
        if open.history.is_none() {
            // A denied detail must not uncover its old title or a late preview on Back.
            self.summary_generation = self.summary_generation.wrapping_add(1);
            if self.summaries.take().is_some() && !self.browser.query().is_empty() {
                self.present();
            }
        }
        true
    }

    // spec[impl summary.reader.disclosure]
    pub(crate) fn open_chapter_turn(&mut self, index: usize) -> Option<TuiAction> {
        let open = self.chapters.as_mut()?;
        if open.pending.is_some() || self.original.is_some() || index >= open.links.len() {
            return None;
        }
        open.cursor = index;
        self.toggle_original()
    }

    pub(super) fn chapter_key(&mut self, key: Key) -> Option<TuiAction> {
        if key == Key::Char('x') {
            return self.toggle_original();
        }
        if self.original.is_some() && key != Key::Char('q') {
            return self.original_key(key);
        }
        if key == Key::Esc {
            self.close_chapters();
            return None;
        }
        if key == Key::Char('q') {
            self.should_quit = true;
            return None;
        }
        if matches!(key, Key::Up | Key::Down | Key::Char('k' | 'j')) {
            self.detail_reader
                .wheel(if matches!(key, Key::Up | Key::Char('k')) {
                    -1
                } else {
                    1
                });
            return None;
        }
        if self.detail_reader.key(key) {
            return None;
        }
        let open = self.chapters.as_mut()?;
        if open.pending.is_some() {
            return None;
        }
        match key {
            Key::Tab | Key::BackTab if open.links.len() > 1 => {
                let count = open.links.len();
                open.cursor = (open.cursor + if key == Key::Tab { 1 } else { count - 1 }) % count;
                let start = open.links[open.cursor].bytes.start;
                let row = open.rows.borrow().1.partition_point(|&pos| pos < start);
                self.detail_reader.seek(row);
                self.frame.borrow_mut().clear();
                return None;
            }
            Key::Left if open.index > 0 => open.index -= 1,
            Key::Right if open.index + 1 < open.count() => open.index += 1,
            Key::Enter => open.toggle(),
            _ => return None,
        }
        self.detail_reader.clear();
        self.frame.borrow_mut().clear();
        open.layout();
        open.pending.as_ref().map(|_| TuiAction::ReadChapters)
    }
}

impl Reader {
    pub(super) fn turn_query(&self) -> Option<TurnQuery> {
        Some(self.links.get(self.cursor)?.query.clone())
    }

    fn count(&self) -> usize {
        self.history.as_ref().map_or(0, |h| h.chapters.len())
    }

    // A later compact result says nothing about the earlier turns. Recheck
    // only the chapter the person opened, without moving its cursor.
    fn check_advance(
        &mut self,
        next: &SessionSummaries,
        previous: Option<&SessionSummaries>,
    ) -> bool {
        let Some(history) = &self.history else {
            return false;
        };
        let Some(row) = next.sessions.iter().find(|r| r.task_id == history.task_id) else {
            return false;
        };
        let Some(last) = history.chapters.last() else {
            return false;
        };
        if self.pending.is_some()
            || self.index + 1 >= self.count()
            || next.host_id != history.host_id
            || !history.same_source(row)
            || row.latest_turn.turn <= last.info.last_turn
        {
            return false;
        }
        // Keep one read for identical refreshes. A further advance replaces
        // the request so a late reply cannot close the new page.
        if self.recheck.is_some()
            && let Some(prior) =
                previous.and_then(|p| p.sessions.iter().find(|r| r.task_id == row.task_id))
            && prior.latest_turn.turn >= row.latest_turn.turn
        {
            return prior.latest_turn == row.latest_turn && prior.chapter == row.chapter;
        }
        let Some(query) = self.confirmed.as_deref() else {
            return false;
        };
        let mut query = query.clone();
        let expanded = history.chapters.iter().find(|c| c.turns.is_some());
        query.expand = expanded.map(|c| c.info.first_turn);
        query.earlier = expanded.and_then(|c| c.prior.as_ref().map(|p| p.trail.clone()));
        self.recheck = Some(Arc::new(query));
        true
    }

    fn confirm(
        &mut self,
        query: &ChapterQuery,
        value: serde_json::Value,
        rows: Option<&SessionSummaries>,
    ) -> bool {
        let Some(old) = self.history.as_ref() else {
            return false;
        };
        let Some(mut next) = History::read(
            value,
            query,
            &self.selected,
            self.confirmed_trail.as_deref(),
        ) else {
            return false;
        };
        if let Some(n) = next.chapters.iter().position(|c| c.turns.is_some())
            && old.chapters.get(n).is_some_and(|c| c.turns.is_none())
        {
            next.collapse(n);
        }
        if rows.is_some_and(|rows| !next.matches(rows)) {
            return false;
        }
        if &next == old {
            return rows.is_none();
        }
        // Keep the exact displayed prefix and require a strictly later tail.
        // A correction, denial, withdrawal, or different source closes it.
        if self.index + 1 >= old.chapters.len()
            || !next.same_prior_chapters(old)
            || next.source != old.source
            || next.chapters.get(..=self.index) != old.chapters.get(..=self.index)
            || next.chapters.last().map(|c| c.info.last_turn)
                <= old.chapters.last().map(|c| c.info.last_turn)
        {
            return false;
        }
        self.history = Some(next);
        let cursor = self.cursor;
        self.layout();
        self.cursor = cursor;
        true
    }

    fn toggle(&mut self) {
        let mut expand = None;
        let mut earlier = None;
        if let Some(h) = &mut self.history {
            if h.collapse(self.index) {
                return;
            }
            if let Some(chapter) = h.chapters.get(self.index) {
                expand = Some(chapter.info.first_turn);
                earlier = chapter.prior.as_ref().map(|p| p.trail.clone());
            }
        }
        self.recheck = None;
        self.saw_batch = false;
        if self.history.is_none()
            && let Some(retry) = self.confirmed.as_deref().filter(|q| q.earlier.is_some())
        {
            // A delayed response belongs to the previous attempt. Retry
            // the exact source and chapter with a fresh request identity.
            self.pending = Some(Arc::new(retry.clone()));
            return;
        }
        let s = &self.selected;
        let timeline = if s
            .wrapper
            .as_ref()
            .is_some_and(|w| !w.0.starts_with("mission-"))
            && self.history.as_ref().is_none_or(History::has_earlier)
        {
            s.native.as_ref().and_then(|n| {
                vapor_app_core::presenter::trail_session_id(s.provider.as_str(), n["id"].as_str()?)
            })
        } else {
            None
        };
        self.pending = Some(Arc::new(ChapterQuery {
            host_id: s.host.as_ref().map(|h| h.0.clone()).unwrap_or_default(),
            task_id: s.task_id.clone(),
            session_id: s.wrapper.as_ref().map(|w| w.0.clone()),
            expand,
            completion_only: false,
            timeline,
            earlier,
        }));
    }

    fn layout(&mut self) {
        let accent = Style::new().fg(color(surface::ACCENT));
        self.page = Document::default();
        self.rows = Default::default();
        self.links.clear();
        self.cursor = 0;
        if self.pending.is_some() {
            self.page.push("Reading chapters", accent);
            return;
        }
        let Some(history) = &self.history else {
            self.page.push("Chapters unavailable.", accent);
            return;
        };
        let Some(chapter) = history.chapters.get(self.index) else {
            self.page.push("No saved chapters.", accent);
            return;
        };
        let number = self.index + 1;
        let count = history.chapters.len();
        let prior = chapter.prior.as_ref();
        let current = number == count && prior.is_none();
        let role = if current { " · Current" } else { "" };
        self.page
            .push(&format!("Chapter {number} of {count}{role}\n"), accent);
        if let Some(prior) = prior {
            let (_, name, _) = crate::ui::provider(prior.provider);
            self.page.push(&format!("Earlier · {name}\n"), accent);
        }
        if prior.map_or(&history.source, |p| &p.source) == "indexed_activity" {
            self.page.push("Indexed activity\n", accent);
        }
        if let Some(title) = &chapter.info.title {
            self.page.push(&source_text(title), accent);
            self.page.push("\n", accent);
        }
        self.page
            .push(&source_text(&chapter.info.summary), Style::default());
        let latest = if let Some(prior) = prior {
            prior.latest.as_slice()
        } else if current {
            history.latest_turn.as_slice()
        } else {
            &[]
        };
        let turns = chapter.turns.as_deref().unwrap_or(latest);
        for turn in turns {
            let label = if current && turn.turn == chapter.info.last_turn {
                "Latest turn"
            } else {
                "Turn"
            };
            self.page.push("\n\n", accent);
            let start = self.page.text().len();
            self.page.push(&format!("{label} {}\n", turn.turn), accent);
            self.page
                .push(&source_text(&turn.summary), Style::default());
            if prior.is_none()
                && let Some(query) = history.original(turn)
            {
                self.links.push(TurnLink {
                    bytes: start..self.page.text().len(),
                    query,
                });
            }
        }
    }

    pub(crate) fn draw(&self, frame: &mut Frame, state: &TuiState) {
        let area = frame.area();
        if area.is_empty() {
            return;
        }
        // A middle chapter needs six actions. At 30×8 the two compact
        // rows fit exactly, keeping both arrows and four lines of text.
        let rows = (area.height / 3).clamp(1, 3);
        let middle = self.index > 0 && self.index + 1 < self.count();
        let compact = rows < 3 && area.width < if middle { 36 } else { 32 };
        let mut actions = vec![("Esc back", Key::Esc)];
        if state.original.is_some() {
            actions.push(("x Collapse", Key::Char('x')));
        } else if self.pending.is_none() {
            if !self.links.is_empty() {
                actions.push(("x Original", Key::Char('x')));
            }
            if self.links.len() > 1 {
                actions.push(("Tab turn", Key::Tab));
            }
            let current = self
                .history
                .as_ref()
                .and_then(|h| h.chapters.get(self.index));
            let enter = match current {
                None => "Enter retry",
                Some(c) if c.turns.is_some() && compact && middle => "Enter fold",
                Some(c) if c.turns.is_some() => "Enter collapse",
                Some(_) => "Enter turns",
            };
            actions.push((enter, Key::Enter));
            if self.index > 0 {
                actions.push(("← earlier", Key::Left));
            }
            if self.index + 1 < self.count() {
                actions.push(("→ newer", Key::Right));
            }
        }
        let mut targets = Vec::new();
        let labels = actions.iter().map(|a| a.0).collect::<Vec<_>>();
        let hints = shortcut_rows_with_separator(
            area.width,
            rows,
            &labels,
            if compact { "  " } else { SEPARATOR },
            |i, rect| targets.push((rect, actions[i].1)),
        );
        let [mut body, border, footer] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(hints.len() as u16),
        ])
        .areas(area);
        for (mut rect, key) in targets {
            rect.y = rect.y.saturating_add(footer.y);
            state.record(rect.intersection(footer), WidgetId::DetailPage(key));
        }
        frame.render_widget(Paragraph::new(hints), footer);
        if body.is_empty() {
            return;
        }
        // spec[impl session.timeline.live-history]
        // Keep the selected session's public state outside the scrollable
        // document. Activity can change without a new summary or original.
        if body.height >= 3
            && self.history.is_some()
            && state.chapter_source() == Some(&self.selected)
            && let Some(row) = state.selected_session_row()
        {
            let (status, ink) = crate::workspace::session_status(state, row);
            let mut line = Line::styled(status, Style::new().fg(ink).add_modifier(Modifier::BOLD));
            let provider = crate::ui::provider(row.task.provider).1;
            if line.width() + provider.len() + 3 <= usize::from(body.width) {
                line.push_span(Span::styled(
                    format!(" · {provider}"),
                    Style::new().fg(color(surface::MUTED)),
                ));
            }
            frame.render_widget(line, Rect::new(body.x, body.y, body.width, 1));
            body.y += 1;
            body.height -= 1;
        }
        if state.original.is_some()
            && let Some(link) = self.links.get(self.cursor)
            && state.draw_original(frame, body, &format!("Turn {} · Original", link.query.turn))
        {
            return;
        }
        let mut cache = self.rows.borrow_mut();
        if cache.0 != body.width {
            *cache = (body.width, row_starts(self.page.text(), body.width.into()));
        }
        let mut text = Wrapped::new(Default::default(), body.width);
        text.indexed(&self.page, &cache.1);
        crate::session_detail::draw(frame, state, body, border.y, text, None);
        // Register only visible rows. The byte ranges survive line wrapping
        // and keep long turns clickable after a resize or scroll.
        let first = state.detail_reader.offset();
        for (y, &start) in cache
            .1
            .iter()
            .skip(first)
            .take(usize::from(body.height))
            .enumerate()
        {
            let index = self.links.partition_point(|link| link.bytes.end <= start);
            let Some(link) = self
                .links
                .get(index)
                .filter(|link| link.bytes.contains(&start))
            else {
                continue;
            };
            let region = Rect::new(body.x, body.y + y as u16, body.width, 1);
            let target = WidgetId::ChapterTurn(index);
            if (self.cursor == index && start == link.bytes.start) || state.hovered(&target) {
                frame
                    .buffer_mut()
                    .set_style(region, Style::new().add_modifier(Modifier::UNDERLINED));
            }
            state.record(region, target);
        }
    }
}

#[test]
fn matching_text_does_not_bind_a_different_mission_conversation() {
    let mut rows: SessionSummaries = serde_json::from_value(serde_json::json!({
        "host_id":"desk","sessions":[{
            "task_id":"a","session_id":"mission-0123456789abcdef0123456789abcdef",
            "source":"supplied_digests",
            "chapter":{"first_turn":1,"last_turn":1,"summary":"Checked."},
            "latest_turn":{"turn":1,"exchange_id":"a","summary":"Fits."}
        }]
    }))
    .unwrap();
    let receipt = &rows.sessions[0];
    let mut value = serde_json::json!(receipt);
    value["host_id"] = "desk".into();
    value["state"] = "ready".into();
    value["trail_session_id"] = "codex:22635b11502532f4bbc60355".into();
    value["chapters"] = serde_json::json!([receipt.chapter]);
    let history: History = serde_json::from_value(value).unwrap();
    assert!(history.matches(&rows));
    rows.sessions[0].trail_session_id = Some(history.trail_session_id.clone());
    assert!(history.matches(&rows));
    rows.sessions[0].trail_session_id = Some("codex:be091036101ef54cb90cfb22".into());
    assert!(!history.matches(&rows));
}

// spec[verify summary.reader.disclosure]
#[test]
fn historical_statuses_have_no_original_even_with_a_valid_turn_identity() {
    use vapor_proto::chapters::{FAILED_TURN, INTERRUPTED_TURN, OVERSIZED_TURN};

    let history = History {
        state: "ready".into(),
        host_id: "desk".into(),
        task_id: "sample".into(),
        session_id: Some("wrap".into()),
        trail_session_id: "codex:22635b11502532f4bbc60355".into(),
        source: "supplied_digests".into(),
        chapters: Vec::new(),
        latest_turn: None,
    };
    let mut turn = TurnSummary {
        turn: 1,
        exchange_id: "e_000000000000000000000001".into(),
        summary: "Updated the layout.".into(),
    };
    assert!(history.original(&turn).is_some());
    for status in [FAILED_TURN, INTERRUPTED_TURN, OVERSIZED_TURN] {
        turn.summary = status.into();
        assert!(history.original(&turn).is_none());
    }
}
