// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.live] The summary and its reader have no way to answer a request.
//! They sit above the questions so a change here never moves an answer.

use super::{
    Cx, Frame, Head, Home, Input, Key, Line, Margins, Piece, Scroll, Tap, Targets, Token, Tone,
    Which, layout, targets,
};
use crate::{
    doing, fit, markdown, missions, tiles,
    view::{CellWidth, Code, cut, flow},
    work,
};
use vapor_core::usage_outlook::when;
use vapor_proto::{
    below::Details,
    home::{Live, LogKind, Mission, Role, Session, SessionState},
};

const OPEN: &str = "details.open";
const BACK: &str = "details.back";
const NEXT: &str = "details.next";
const PREVIOUS: &str = "details.previous";
const UP: &str = "details.up";
const DOWN: &str = "details.down";
const OLDER: &str = "details.older";
const NEWER: &str = "details.newer";

/// Even a short terminal needs a heading and somewhere to read under it.
pub(super) const fn fits(cols: u16, rows: u16) -> bool {
    cols >= 22 && rows >= super::LOWEST
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Page {
    #[default]
    Session,
    Chapters,
    Mission,
    Team,
    Log,
    Work,
    Views,
}

impl Page {
    fn name(self) -> &'static str {
        match self {
            Self::Session => "Session",
            Self::Chapters => "Chapters",
            Self::Mission => "Mission",
            Self::Team => "Workers",
            Self::Log => "Log",
            Self::Work => "Work",
            Self::Views => "Views",
        }
    }
}

fn pages(data: &Details) -> Vec<Page> {
    let mut pages = vec![Page::Session];
    if let Some(m) = &data.mission {
        pages.push(Page::Mission);
        if !data.members.is_empty() || !m.waiting.is_empty() {
            pages.push(Page::Team);
        }
        if !m.log.is_empty() {
            pages.push(Page::Log);
        }
        if data.session.role == Some(Role::Chat) {
            pages.rotate_left(1);
        }
    }
    if !data.chapters.is_empty() {
        pages.push(Page::Chapters);
    }
    if !data.work.is_empty() || data.work_unavailable {
        pages.push(Page::Work);
    }
    if !data.views.is_empty() {
        pages.push(Page::Views);
    }
    pages
}

#[derive(Debug)]
pub(super) struct Panel {
    data: Option<Details>,
    pub open: bool,
    page: Page,
    offset: usize,
    through: u64,
    document: Option<Vec<Line>>,
    pub height: u16,
    pub frame: Frame,
    pub targets: Targets,
    press: Option<(targets::Hit, u64)>,
    dirty: bool,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            data: None,
            open: false,
            page: Page::Session,
            offset: 0,
            through: 0,
            document: None,
            height: 0,
            frame: Frame::empty(0),
            targets: Targets::default(),
            press: None,
            dirty: false,
        }
    }
}

impl Panel {
    pub fn set(&mut self, data: Option<Details>) -> bool {
        if self.data == data {
            return false;
        }
        match (&self.data, &data) {
            (Some(old), Some(new))
                if old.session.id == new.session.id
                    && old.session.started == new.session.started =>
            {
                // A worker can lose its assignment while the reader is open.
                // A click or reading position belonged to the previous mission.
                if old.session.role != new.session.role
                    || old.mission.as_ref().map(|m| &m.id) != new.mission.as_ref().map(|m| &m.id)
                {
                    self.select(pages(new)[0]);
                    self.again();
                }
            }
            _ => {
                self.close();
                self.again();
            }
        }
        self.data = data;
        self.document = None;
        self.dirty = true;
        true
    }

    pub fn again(&mut self) {
        self.document = None;
        self.targets = Targets::default();
        self.press = None;
        self.dirty = true;
    }

    pub fn close(&mut self) {
        self.dirty |= std::mem::take(&mut self.open);
        self.document = None;
        self.press = None;
    }

    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else if let Some(data) = self.data.as_ref().filter(|_| self.height > 0) {
            self.open = true;
            self.select(pages(data)[0]);
        }
    }

    pub fn log_through(&self) -> Option<u64> {
        (self.open && self.page == Page::Log).then_some(self.through)
    }

    fn select(&mut self, page: Page) {
        self.page = page;
        self.through = 0;
        self.offset = 0;
        self.document = None;
        self.dirty = true;
    }

    fn turn(&mut self, forward: bool) {
        let Some(data) = &self.data else { return };
        let pages = pages(data);
        let i = pages.iter().position(|p| *p == self.page).unwrap_or(0);
        let n = pages.len();
        self.select(pages[(i + if forward { 1 } else { n - 1 }) % n]);
    }

    /// A new question gets space without taking the reader's keys. Opening the
    /// question gives it all the space below the client.
    pub fn place(&mut self, home: &Home, cx: &Cx, cols: u16, rows: u16, question: u16) {
        let room = rows.saturating_sub(question);
        let available = self.data.is_some() && fits(cols, rows) && !cx.focused;
        if !available {
            self.close();
        }
        if !std::mem::take(&mut self.dirty)
            && available == (self.height > 0)
            && self.height + self.targets.top == room
        {
            return;
        }
        let margins = Margins::of(cols);
        let (height, frame) = match &self.data {
            Some(data) if available && self.open => {
                let pages = pages(data);
                if !pages.contains(&self.page) {
                    self.page = pages[0];
                    self.through = 0;
                    self.offset = 0;
                    self.document = None;
                }
                let body = self
                    .document
                    .get_or_insert_with(|| body(self.page, data, home, cx, self.through));
                // Keep small readers from taking a whole tall pane. Leave
                // the heading in place between sections in a normal split.
                let content = u16::try_from(body.len())
                    .unwrap_or(u16::MAX)
                    .saturating_add(1);
                let height = (rows - rows / 3)
                    .min(room.saturating_sub(2))
                    .min(content.max(16));
                let room = usize::from(height - 1);
                self.offset = self.offset.min(body.len().saturating_sub(room));
                let head = heading(&pages, self.page, self.offset, room, body.len(), cx.width);
                let frame = layout::reader(Which::Sessions, head, body, margins, room, self.offset);
                (height, frame)
            }
            Some(data) if available => {
                let lines = summary(data, home, cx, if question > 0 { 1 } else { rows });
                let height = lines.len() as u16;
                let frame = layout::alone(
                    Which::Sessions,
                    lines,
                    margins,
                    height,
                    &mut Scroll::default(),
                );
                (height, frame)
            }
            _ => (0, Frame::empty(cols)),
        };
        let top = room.saturating_sub(height);
        if (self.height, self.targets.top) != (height, top) {
            self.targets = Targets::default();
            self.press = None;
        }
        self.height = height;
        self.targets.top = top;
        self.frame = frame;
        self.targets.prepare(&self.frame, true);
    }

    pub fn tick(&mut self) {
        // Relative times in the details and the next mission check change by the minute.
        self.document = None;
        self.dirty |= self.open
            || self.data.as_ref().is_some_and(|d| {
                self.height >= 3 && d.mission.is_some()
                    || self.height >= 2
                        && matches!(d.session.state, SessionState::WaitingForUsage { .. })
            });
    }

    fn scroll(&mut self, by: isize) {
        self.offset = self.offset.saturating_add_signed(by);
        self.dirty = true;
    }

    fn history(&mut self, older: bool) {
        let Some(log) = self.data.as_ref().and_then(|d| d.log.as_ref()) else {
            return;
        };
        let next = if older { log.older } else { log.newer };
        if self.log_through() == Some(log.through)
            && let Some(through) = next
        {
            self.through = through;
            self.offset = 0;
            self.again();
        }
    }

    fn page(&mut self, down: bool) {
        let visible = self.height.saturating_sub(1) as usize;
        let end = self
            .document
            .as_ref()
            .is_some_and(|body| self.offset + visible >= body.len());
        if self.page == Page::Log && (down && end || !down && self.offset == 0) {
            self.history(down);
            return;
        }
        let step = self.height.saturating_sub(2).max(1) as isize;
        self.scroll(if down { step } else { -step });
    }

    pub fn key(&mut self, key: Key) {
        self.press = None;
        match key.code {
            Code::Esc | Code::F6 => self.close(),
            Code::Char('c') if key.ctrl && !key.alt => self.close(),
            Code::Left => self.turn(false),
            Code::Right => self.turn(true),
            Code::Tab => self.turn(!key.shift),
            Code::Up => self.scroll(-1),
            Code::Down => self.scroll(1),
            Code::PageUp => self.page(false),
            Code::PageDown | Code::Char(' ') => self.page(true),
            Code::Home => self.scroll(isize::MIN),
            Code::End => self.scroll(isize::MAX),
            _ => {}
        }
    }

    pub fn cancel_press(&mut self) {
        self.press = None;
    }

    pub fn pointer(&mut self, input: Input, ms: u64) {
        match input {
            Input::Press { col, row } => {
                self.press = targets::hit(&self.frame, col, row).map(|hit| (hit, ms));
            }
            Input::Release { col, row } => {
                let Some((down, at)) = self.press.take() else {
                    return;
                };
                let Some(hit) = targets::hit(&self.frame, col, row) else {
                    return;
                };
                if hit.row != down.row || hit.tap != down.tap || !self.targets.settled(hit.row, at)
                {
                    return;
                }
                match hit.tap.0.as_str() {
                    OPEN | BACK => self.toggle(),
                    NEXT => self.turn(true),
                    PREVIOUS => self.turn(false),
                    UP => self.page(false),
                    DOWN => self.page(true),
                    OLDER => self.history(true),
                    NEWER => self.history(false),
                    tap => {
                        if let Some(data) = &self.data
                            && let Some(page) = pages(data).into_iter().find(|p| p.name() == tap)
                        {
                            self.select(page);
                        }
                    }
                }
            }
            Input::Wheel { by, .. } if self.open => {
                self.press = None;
                self.scroll(by as isize);
            }
            _ => self.press = None,
        }
    }
}

fn state(state: SessionState) -> (Tone, &'static str, &'static str) {
    match state {
        SessionState::Working => (Tone::Good, "●", "Working"),
        SessionState::Done => (Tone::Dim, "○", "Idle"),
        SessionState::NeedsYou => (Tone::NeedsYou, "!", "Needs you"),
        SessionState::WaitingForUsage { .. } => (Tone::Caution, "%", "Waiting for usage"),
        SessionState::Closed => (Tone::Dim, "○", "Closed"),
    }
}

fn status(session: &Session) -> &'static str {
    if session.id.is_empty() {
        return "Open";
    }
    if let SessionState::Done = session.state
        && let Some(end) = session.turn_end
    {
        return end.label();
    }
    state(session.state).2
}

fn mission_status(mission: &Mission, cx: &Cx) -> String {
    let state = missions::doing(mission.state, mission.workers.len(), cx.now, cx.utc_offset)
        .unwrap_or_else(|| "resting".into());
    let check = missions::check(mission, cx);
    std::iter::once(state)
        .chain(check)
        .collect::<Vec<_>>()
        .join(" · ")
}

fn summary(data: &Details, home: &Home, cx: &Cx, rows: u16) -> Vec<Line> {
    let s = &data.session;
    let (tone, sign, _) = state(s.state);
    let label = status(s);
    let title = if s.role == Some(Role::Chat) {
        data.mission.as_ref().map_or(&s.title, |m| &m.title)
    } else {
        &s.title
    };
    let hint = if cx.width < 36 { 4 } else { 12 };
    let least = usize::from(Head::room(cx.width).saturating_sub(hint));
    let mut left = vec![
        Token::new(tone, label).or(3, ""),
        Token::title(Tone::Title, title, title.width().min(least)),
    ];
    if let Some(project) = s.project().or_else(|| s.folder_name()) {
        left.push(Token::new(Tone::Dim, project).or(1, ""));
    }
    let model = tiles::model_label(s, home, true);
    left.push(Token::new(Tone::Dim, model).or(2, ""));
    let right = vec![Token::new(Tone::Text, "F6 Details").or(4, "F6")];
    let mut lines = Head::about(Piece::new(tone, sign), left)
        .right(right)
        .tap(OPEN)
        .rows(cx.width, false, false);
    let width = usize::from(cx.width.saturating_sub(2));
    let mut row = |words: String| {
        lines.push(Line {
            indent: 2,
            tap: Some(Tap(OPEN.into())),
            ..Line::new(OPEN, vec![Piece::new(Tone::Text, words)])
        });
    };
    if rows >= 14 {
        let latest = data.chapters.first().map(|c| c.summary.as_str());
        let doing = data.live.iter().find_map(|l| match l {
            Live::Doing(text) => Some(text.as_str()),
            _ => None,
        });
        let progress = data
            .mission
            .as_ref()
            .filter(|_| s.role == Some(Role::Chat))
            .map(|m| m.status.as_str());
        let waiting = matches!(s.state, SessionState::WaitingForUsage { .. })
            .then(|| tiles::doing(s, home, cx));
        let words = [
            waiting.as_deref(),
            progress,
            Some(s.summary.as_str()),
            latest,
            doing,
            s.branch.as_deref(),
        ]
        .into_iter()
        .flatten()
        .find(|t| !t.trim().is_empty() && *t != title)
        .unwrap_or(&s.folder);
        let text = markdown::plain(words)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if rows >= 30 && text.width() > width {
            let wrapped = flow(&text, width, 0);
            row(wrapped[0].0.clone());
            let rest = text
                .strip_prefix(&wrapped[0].0)
                .unwrap_or(&text)
                .trim_start();
            row(cut(rest, width));
        } else {
            row(cut(&text, width));
        }
    }
    if rows >= 24
        && let Some(m) = &data.mission
    {
        let status = mission_status(m, cx);
        let words = if s.role == Some(Role::Chat) {
            format!("Mission chat · {status}")
        } else {
            format!("Worker · {status} · {}", m.title)
        };
        row(cut(&words, width));
    }
    lines
}

fn heading(pages: &[Page], page: Page, at: usize, room: usize, total: usize, width: u16) -> Line {
    let sign = Piece::tap(Tone::Text, "‹", PREVIOUS);
    let mut left = Vec::new();
    if pages.len() > 1 {
        for (i, &p) in pages.iter().enumerate() {
            let token = if p == page {
                Token::new(Tone::Title, p.name())
                    .or(1, format!("{} {}/{}", p.name(), i + 1, pages.len()))
                    .or(6, p.name())
                    .tap(p.name())
            } else {
                Token::new(Tone::Dim, p.name()).tap(p.name()).or(1, "")
            };
            left.push(token);
        }
        left.push(Token::new(Tone::Text, "›").tap(NEXT).gap(" "));
    } else {
        left.push(Token::new(Tone::Title, page.name()));
    }
    let mut right = vec![];
    if total > room {
        right.push(Token::new(Tone::Dim, format!("{}–{}/{total}", at + 1, at + room)).or(2, ""));
        right.push(Token::new(Tone::Text, "↑").or(4, "").tap(UP));
        right.push(Token::new(Tone::Text, "↓").gap(" ").or(4, "").tap(DOWN));
    }
    if pages.len() > 1 {
        right.push(Token::new(Tone::Dim, "Tab").or(5, "").tap(NEXT));
    }
    right.push(Token::new(Tone::Text, "Esc close").or(3, "Esc").tap(BACK));
    let mut lines = Head::about(
        if pages.len() > 1 {
            sign
        } else {
            Piece::new(Tone::Title, "•")
        },
        left,
    )
    .right(right)
    .rows(width, false, true);
    lines.pop().unwrap_or_default()
}

fn body(page: Page, data: &Details, home: &Home, cx: &Cx, through: u64) -> Vec<Line> {
    let width = usize::from(cx.width);
    let time = |at| tiles::time(at, cx.now, cx.utc_offset);
    let mut lines = Vec::new();
    let add = |lines: &mut Vec<Line>, tone, text: &str| {
        lines.extend(Line::flow("details", tone, text, width));
    };
    match page {
        Page::Session => {
            let s = &data.session;
            add(&mut lines, Tone::Title, &s.title);
            let model = tiles::model_label(s, home, true);
            let mut facts = vec![status(s), s.client.name()];
            if model != s.client.name() {
                facts.push(&model);
            }
            let code = format!("Login {}", data.login_code);
            if !data.login_code.is_empty() {
                facts.push(&code);
            }
            add(&mut lines, Tone::Dim, &facts.join(" · "));
            if matches!(s.state, SessionState::WaitingForUsage { .. }) {
                add(&mut lines, Tone::Caution, &tiles::doing(s, home, cx));
            }
            for item in &data.live {
                let words = match item {
                    Live::Changing(change) => doing::changing(change, home),
                    Live::Beside(n) => format!("{n} running alongside"),
                    Live::Output { count, .. } => format!("{count} output tokens"),
                    _ => {
                        let Some(token) = doing::told(item, 0) else {
                            continue;
                        };
                        fit::line(vec![token], vec![], u16::MAX).text()
                    }
                };
                add(&mut lines, Tone::Changed, &words);
            }
            if let Some(text) = std::iter::once(s.summary.as_str())
                .chain(data.chapters.first().map(|c| c.summary.as_str()))
                .find(|text| !text.trim().is_empty() && *text != s.title)
            {
                lines.push(Line::blank());
                add(&mut lines, Tone::Text, text);
            }
            lines.push(Line::blank());
            if let Some(m) = &data.mission {
                let role = if s.role == Some(Role::Chat) {
                    "Chat"
                } else {
                    "Worker"
                };
                add(&mut lines, Tone::Text, &format!("{role} · {}", m.title));
                if let Some(brief) = &data.assignment {
                    lines.push(Line::heading("assignment", "Assignment"));
                    add(&mut lines, Tone::Text, brief);
                    lines.push(Line::blank());
                }
            }
            if let Some(repo) = &s.repository {
                add(&mut lines, Tone::Dim, repo);
            }
            if let Some(branch) = &s.branch {
                add(&mut lines, Tone::Text, &format!("Branch · {branch}"));
            }
            add(&mut lines, Tone::Text, &s.folder);
            if s.started != 0 {
                add(
                    &mut lines,
                    Tone::Dim,
                    &format!("Started {} · Updated {}", time(s.started), time(s.updated)),
                );
            }
            for limit in &data.limits {
                let reset = limit
                    .resets
                    .map(|at| format!(" · Resets {}", when(at, cx.now, cx.utc_offset)))
                    .unwrap_or_default();
                add(
                    &mut lines,
                    Tone::Dim,
                    &format!("{} · {}% left{reset}", limit.name, limit.left),
                );
            }
            if !s.id.is_empty() {
                add(&mut lines, Tone::Dim, &format!("Session · {}", s.id));
            }
        }
        Page::Chapters => {
            for c in &data.chapters {
                add(
                    &mut lines,
                    Tone::Title,
                    &format!("{} · {} · {}", c.number, c.title, time(c.at)),
                );
                add(&mut lines, Tone::Text, &c.summary);
                lines.push(Line::blank());
            }
            if data.earlier > 0 {
                add(
                    &mut lines,
                    Tone::Dim,
                    &format!("Loading {} earlier chapters…", data.earlier),
                );
            }
        }
        Page::Mission => {
            if let Some(m) = &data.mission {
                add(&mut lines, Tone::Title, &m.title);
                add(
                    &mut lines,
                    Tone::Dim,
                    &format!(
                        "{} · {} · Updated {}",
                        m.id,
                        mission_status(m, cx),
                        time(m.updated)
                    ),
                );
                add(&mut lines, Tone::Changed, &m.status);
                for line in &m.findings {
                    add(&mut lines, Tone::Text, &line.text);
                }
                lines.push(Line::heading("brief", "Brief"));
                add(&mut lines, Tone::Text, &m.brief);
                lines.push(Line::blank());
                lines.extend(missions::facts(m, width.saturating_sub(2), cx));
            }
        }
        Page::Team => {
            for member in &data.members {
                let who = if member.chat { "Chat" } else { "Worker" };
                let (tone, _, state) = state(member.state);
                add(
                    &mut lines,
                    tone,
                    &format!("{who} · {} · {state}", member.client.name()),
                );
                add(&mut lines, Tone::Text, &member.title);
                if let Some(brief) = &member.assignment {
                    add(&mut lines, Tone::Text, brief);
                }
                lines.push(Line::blank());
            }
            if let Some(m) = &data.mission {
                for text in &m.waiting {
                    add(&mut lines, Tone::Dim, text);
                }
            }
        }
        Page::Log => {
            let Some(log) = data.log.as_ref().filter(|log| log.through == through) else {
                add(&mut lines, Tone::Dim, "Loading the log…");
                return lines;
            };
            if log.newer.is_some() {
                lines.push(Line::new(
                    NEWER,
                    vec![Piece::tap(Tone::Text, "PgUp Newer", NEWER)],
                ));
            }
            if let Some(m) = &data.mission {
                for entry in &m.log {
                    let kind = match entry.kind {
                        LogKind::Brief => "Brief",
                        LogKind::Result => "Result",
                        LogKind::Decision => "Decision",
                        LogKind::Answer => "Answer",
                        LogKind::Message => "Message",
                        LogKind::Problem => "Problem",
                    };
                    add(
                        &mut lines,
                        Tone::Title,
                        &format!("{kind} · {} · {}", entry.by, time(entry.at)),
                    );
                    add(&mut lines, Tone::Text, &entry.text);
                    lines.push(Line::blank());
                }
            }
            if log.older.is_some() {
                lines.push(Line::new(
                    OLDER,
                    vec![Piece::tap(Tone::Text, "PgDn Older", OLDER)],
                ));
            }
        }
        Page::Work => {
            if data.work_unavailable {
                add(&mut lines, Tone::Caution, "Work unavailable");
            }
            for (tone, text, join) in work::details(&data.work, width) {
                lines.push(Line::new("work", vec![Piece::new(tone, text)]).joined(join));
            }
        }
        Page::Views => {
            for card in &data.views {
                add(&mut lines, Tone::Title, &card.title);
                add(&mut lines, Tone::Dim, &card.result);
                add(&mut lines, Tone::Text, &card.finding);
                for (i, row) in card.rows.iter().enumerate() {
                    let value =
                        |n: Option<u32>| n.map(|n| n.to_string()).unwrap_or_else(|| "?".into());
                    let reading = match &card.unit {
                        Some(unit) => {
                            format!("{} → {} {unit}", value(row.previous), value(row.current))
                        }
                        None if card.selected.get(i) == Some(&true) => "Selected".into(),
                        None => String::new(),
                    };
                    add(&mut lines, Tone::Text, &format!("{}  {reading}", row.label));
                    add(&mut lines, Tone::Dim, &row.note);
                }
                add(&mut lines, Tone::Dim, "Open the view in Home to change it.");
            }
        }
    }
    lines
}
