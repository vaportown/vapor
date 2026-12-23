// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What needs you: the first item with its answers, and the count of the rest.
//!
//! Only Enter and a tap answer, and only what this screen shows. A request that is too long to
//! stand above its answers is read by itself, page by page, with the answers after the last row.

use crate::cursor::{Field, Typed};
use crate::view::{Code, Cx, Did, From, Key, Line, Part, Piece, Stick, Tap, Then, Tone, age, wrap};
use serde_json::Value;
use std::collections::HashMap;
use vapor_proto::home::{Given, Home, HomeReply, HomeRequest, Need, Reply, Secs};

/// The daemon's name for an answer in the person's own words.
const OTHER: &str = "other";
/// A request with more rows than this is read by itself.
const SHORT: usize = 6;
/// Rows of such a request that show before that.
const START: usize = 3;
/// Rows of a written answer that show at once.
const WRITTEN: u16 = 4;
/// An answer that went out hides its item for this many seconds at most. The daemon takes the
/// item away long before, and an item must never stay hidden when it still waits.
const HIDE: Secs = 10;

#[derive(Debug, Default)]
pub struct Queue {
    /// Shows every item.
    open: bool,
    /// The item with the highlight and its version, and its place, in case it goes away.
    at: Option<(String, String)>,
    index: usize,
    /// The highlight is on the count of the rest.
    rest: bool,
    /// Which of the item's choices is highlighted, once the person has moved.
    on: Option<usize>,
    /// The ticked answers of each version of an item.
    ticked: HashMap<(String, String), Vec<usize>>,
    /// The person reads the item by itself. This is the first row of the page, or the number
    /// of rows for the answers, and the width that gave these rows.
    page: Option<(usize, u16)>,
    /// What is typed goes to the answer.
    writing: bool,
    written: HashMap<String, Field>,
    sent: Vec<Sent>,
    /// Items that the person put off here, in this order, and their versions.
    later: Vec<(String, String)>,
}

/// An item that was answered here.
#[derive(Debug)]
struct Sent {
    id: String,
    seen: String,
    from: String,
    until: Secs,
}

/// What the person can do with an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    ShowAll,
    /// The answer at this place.
    Answer(usize),
    /// An answer in their own words.
    Write,
    /// Sends the ticked answers.
    Send,
    Later,
    Open,
}

/// An item as it is on screen.
struct Shown<'a> {
    need: &'a Need,
    text: Vec<String>,
    /// The answers stand under all of the text.
    whole: bool,
    choices: Vec<Choice>,
    on: usize,
}

impl Shown<'_> {
    fn choice(&self) -> Choice {
        self.choices[self.on]
    }
}

fn is(need: &Need, version: &(String, String)) -> bool {
    (&need.id, &need.seen) == (&version.0, &version.1)
}

fn version(need: &Need) -> (String, String) {
    (need.id.clone(), need.seen.clone())
}

/// What to open for an item. The ID of a mission opens its chat.
fn session(need: &Need) -> Option<&String> {
    need.session.as_ref().or(need.mission.as_ref())
}

/// The whole request.
fn request(need: &Need, cx: &Cx) -> Vec<String> {
    let width = usize::from(cx.width);
    // The rest of a command stands under its first word.
    let hang = if need.text.starts_with("Run ") { 4 } else { 0 };
    let mut rows = wrap(&need.text, width, hang);
    rows.extend(need.detail.iter().flat_map(|detail| wrap(detail, width, 0)));
    rows
}

fn choices(need: &Need, whole: bool) -> Vec<Choice> {
    let mut choices = match &need.reply {
        _ if !whole => vec![Choice::ShowAll],
        Reply::Pane => Vec::new(),
        Reply::Text => vec![Choice::Write],
        Reply::One { answers } | Reply::Several { answers } => {
            let own = |id: &str| (id == OTHER).then_some(Choice::Write);
            let answers = answers.iter().enumerate();
            answers
                .map(|(n, answer)| own(&answer.id).unwrap_or(Choice::Answer(n)))
                .collect()
        }
    };
    if whole && matches!(need.reply, Reply::Several { .. }) {
        choices.push(Choice::Send);
    }
    choices.push(Choice::Later);
    choices.extend(session(need).map(|_| Choice::Open));
    choices
}

/// Whether this is one of several answers that go together. Others answer alone.
fn ticks(need: &Need, answer: usize) -> bool {
    matches!(&need.reply, Reply::Several { answers }
        if answers.get(answer).is_some_and(|a| a.id.parse::<usize>().is_ok()))
}

/// Names the item's version too, so that a tap never answers words that were not there.
fn target(choice: Choice, need: &Need) -> String {
    format!("{choice:?} {} {}", need.seen, need.id)
}

/// What the answer at this place says.
fn words(need: &Need, answer: usize) -> &str {
    match &need.reply {
        Reply::One { answers } | Reply::Several { answers } => &answers[answer].label,
        Reply::Text | Reply::Pane => "",
    }
}

fn label(choice: Choice, need: &Need, ticked: &[usize]) -> String {
    let word = match choice {
        Choice::Answer(n) => {
            let tick = match ticks(need, n) {
                true if ticked.contains(&n) => "✓ ",
                true => "· ",
                false => "",
            };
            return format!("{tick}{}", words(need, n));
        }
        Choice::ShowAll => "Show all",
        Choice::Write => "Other…",
        Choice::Send => "Send",
        Choice::Later => "Later",
        Choice::Open => "Open",
    };
    word.into()
}

fn pill(choice: Choice, need: &Need, words: &str, on: bool) -> Piece {
    let tone = if on { Tone::On } else { Tone::Text };
    Piece::tap(tone, format!(" {words} "), target(choice, need))
}

/// The choices, with Open at the right end. On a phone, a blank row above each row leaves room
/// for the thumb. An answer is never cut, and one that takes several rows has them to itself.
fn pills(shown: &Shown<'_>, on: Option<usize>, ticked: &[usize], cx: &Cx) -> Vec<Line> {
    // The space before the first word and the one after the last stand in the margins.
    let width = usize::from(cx.width) + 2;
    let (mut rows, mut row, mut used) = (Vec::new(), Line::default(), 0);
    for (n, choice) in shown.choices.iter().copied().enumerate() {
        if choice == Choice::Write && shown.need.reply == Reply::Text {
            continue;
        }
        let words = label(choice, shown.need, ticked);
        let parts = wrap(&words, width - 2, 2);
        for (part, words) in parts.iter().enumerate() {
            let pill = pill(choice, shown.need, words, on == Some(n));
            if used > 0 && (parts.len() > 1 || used + 2 + pill.width() > width) {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            if cx.narrow() && used == 0 && part == 0 {
                rows.push(Line::blank());
            }
            if choice == Choice::Open {
                row.right.push(pill);
                continue;
            }
            if used > 0 {
                row.left.push(Piece::new(Tone::Text, "  "));
                used += 2;
            }
            used += pill.width();
            if parts.len() > 1 {
                used = width;
            }
            row.left.push(pill);
        }
    }
    rows.push(row);
    rows
}

/// How many rows of a long request to show at once. The loop keeps two rows in view above and
/// under them, and the title stays.
fn page(cx: &Cx) -> usize {
    usize::from(cx.rows).saturating_sub(5).max(1)
}

fn title(need: &Need, cx: &Cx) -> Line {
    let mut wait = age(cx.now, need.since);
    let mut right = Vec::new();
    if !cx.narrow() {
        if need.since + 60 <= cx.now {
            wait = format!("waiting {wait}");
        }
        let client = need.client.map(|client| format!("{}  ", client.name()));
        right.extend(client.map(|client| Piece::new(Tone::Dim, client)));
    }
    right.push(Piece::new(Tone::Dim, wait));
    Line {
        tap: Some(item(need)),
        asks: true,
        ..Line::new(&need.id, vec![Piece::new(Tone::Title, &need.from)]).right(right)
    }
}

fn item(need: &Need) -> Tap {
    Tap(format!("item {}", need.id))
}

fn needs_you(count: usize, more: &str) -> String {
    let need = if count == 1 { "needs" } else { "need" };
    format!("{count} {more}{need} you")
}

fn ask(request: HomeRequest) -> Did {
    Did::And(Then::Ask(request))
}

impl Queue {
    fn items<'a>(&self, home: &'a Home, cx: &Cx) -> Vec<&'a Need> {
        let hidden = |need: &Need| {
            let mut sent = self.sent.iter();
            sent.any(|s| s.id == need.id && s.seen == need.seen && cx.now < s.until)
        };
        let mut items: Vec<_> = home.needs.iter().filter(|need| !hidden(need)).collect();
        // Those that nobody put off have no place there, and that comes first.
        items.sort_by_key(|need| self.later.iter().position(|v| is(need, v)));
        items
    }

    /// The place of the item with the highlight, or else of the first one.
    fn current(&self, items: &[&Need]) -> usize {
        let at = self.at.as_ref();
        at.and_then(|(id, _)| items.iter().position(|need| need.id == *id))
            .unwrap_or_else(|| self.index.min(items.len().saturating_sub(1)))
    }

    fn is_at(&self, need: &Need) -> bool {
        self.at.as_ref().is_some_and(|at| is(need, at))
    }

    /// Moves the highlight to the item at this place.
    fn stand(&mut self, index: usize, home: &Home, cx: &Cx) {
        let items = self.items(home, cx);
        self.index = index.min(items.len().saturating_sub(1));
        let item = items.get(self.index);
        self.at = item.map(|need| version(need));
        self.writing = item.is_some_and(|need| need.reply == Reply::Text);
        self.open &= item.is_some();
        (self.on, self.page, self.rest) = (None, None, false);
    }

    fn ticks(&self, need: &Need) -> &[usize] {
        self.ticked.get(&version(need)).map_or(&[], Vec::as_slice)
    }

    fn shown<'a>(&self, need: &'a Need, cx: &Cx) -> Shown<'a> {
        let mut shown = Shown {
            need,
            text: request(need, cx),
            whole: true,
            choices: choices(need, true),
            on: 0,
        };
        // The list has a heading and a blank row.
        let room = usize::from(cx.rows).saturating_sub(if self.open { 2 } else { 0 });
        let rows = 1 + shown.text.len() + pills(&shown, None, &[], cx).len();
        if self.page.is_none() && (shown.text.len() > SHORT || rows > room) {
            shown.whole = false;
            shown.choices = choices(need, false);
        }
        let last = shown.choices.len() - 1;
        let first = if need.reply == Reply::Pane { last } else { 0 };
        shown.on = self.on.unwrap_or(first).min(last);
        shown
    }

    /// Where the person reads. Another width has other rows, so they start again.
    fn reads(&self, shown: &Shown<'_>, cx: &Cx) -> Option<usize> {
        let (row, width) = self.page?;
        Some(if width == cx.width {
            row.min(shown.text.len())
        } else {
            0
        })
    }

    /// The highlight is on one of the choices.
    fn can_choose(&self, shown: &Shown<'_>, cx: &Cx) -> bool {
        self.reads(shown, cx)
            .is_none_or(|row| row == shown.text.len())
    }

    fn send(&mut self, need: &Need, given: Given, home: &Home, cx: &Cx) -> Did {
        self.sent.push(Sent {
            id: need.id.clone(),
            seen: need.seen.clone(),
            from: need.from.clone(),
            until: cx.now + HIDE,
        });
        self.stand(if self.open { self.index } else { 0 }, home, cx);
        ask(HomeRequest::Answer {
            need: need.id.clone(),
            seen: need.seen.clone(),
            given,
        })
    }

    fn act(&mut self, shown: &Shown<'_>, home: &Home, cx: &Cx) -> Did {
        let need = shown.need;
        match shown.choice() {
            Choice::ShowAll => {
                let all = choices(need, true);
                let whole = Shown {
                    choices: all,
                    text: Vec::new(),
                    ..*shown
                };
                let rows = 1 + shown.text.len() + pills(&whole, None, &[], cx).len();
                let fits = rows <= usize::from(cx.rows);
                self.page = Some((if fits { shown.text.len() } else { 0 }, cx.width));
                self.on = None;
            }
            Choice::Answer(n) if ticks(need, n) => {
                let ticked = self.ticked.entry(version(need)).or_default();
                match ticked.binary_search(&n) {
                    Ok(at) => _ = ticked.remove(at),
                    Err(at) => ticked.insert(at, n),
                }
            }
            Choice::Answer(n) => {
                if let Reply::One { answers } | Reply::Several { answers } = &need.reply {
                    return self.send(need, Given::One(answers[n].id.clone()), home, cx);
                }
            }
            Choice::Write if !self.writing => self.writing = true,
            Choice::Write | Choice::Send => {
                let ticked = self.ticks(need);
                // It stays until the item is gone, because the daemon may refuse the answer.
                let own = self.written.get(&need.id).map_or("", Field::text).trim();
                let given = if !own.is_empty() {
                    let mut said: Vec<_> = ticked.iter().map(|n| words(need, *n)).collect();
                    said.push(own);
                    Given::Text(said.join("\n"))
                } else if shown.choice() == Choice::Write {
                    return Did::Done;
                } else if ticked.is_empty() {
                    return Did::And(Then::Say("Choose at least one answer.".into()));
                } else {
                    Given::Several(ticked.iter().map(usize::to_string).collect())
                };
                return self.send(need, given, home, cx);
            }
            Choice::Later => {
                self.later.retain(|(id, _)| *id != need.id);
                self.later.push(version(need));
                self.stand(if self.open { self.index } else { 0 }, home, cx);
                let need = need.id.clone();
                return ask(HomeRequest::Later { need });
            }
            Choice::Open => {
                if let Some(session) = session(need) {
                    return ask(HomeRequest::Open {
                        session: session.clone(),
                        from: None,
                    });
                }
            }
        }
        Did::Done
    }

    /// The choices of an item, and the field for a written answer. `here` is whether the
    /// highlight is on them.
    fn answers(&self, shown: &Shown<'_>, key: &str, here: bool, cx: &Cx) -> Vec<Line> {
        let ticked = self.ticks(shown.need);
        let mut lines = pills(shown, here.then_some(shown.on), ticked, cx);
        let text = shown.need.reply == Reply::Text;
        let writes = here && self.writing && shown.choice() == Choice::Write;
        let empty = Field::default();
        let field = self.written.get(&shown.need.id).unwrap_or(&empty);
        let shows = text || writes || !field.is_empty();
        if shows && shown.choices.contains(&Choice::Write) {
            let cx = Cx {
                rows: WRITTEN,
                focused: writes,
                ..*cx
            };
            let field = field.lines(key, "Write an answer", &cx);
            let blank = cx.narrow().then(Line::blank);
            let at = if text { 0 } else { lines.len() };
            lines.splice(at..at, blank.into_iter().chain(field));
        }
        for line in &mut lines {
            line.key = key.into();
        }
        lines
    }

    /// An item in the queue, with its choices.
    fn full(&self, need: &Need, cx: &Cx) -> Vec<Line> {
        let mut shown = self.shown(need, cx);
        let here = cx.focused && !self.rest;
        let mut title = title(need, cx);
        title.marked = here;
        let mut lines = vec![title];
        if !shown.whole {
            shown.text.truncate(START);
            if let Some(last) = shown.text.last_mut() {
                last.push('…');
            }
        }
        lines.extend(shown.text.iter().map(|row| Line {
            tap: Some(item(need)),
            asks: true,
            ..Line::new(&need.id, vec![Piece::new(Tone::Text, row)])
        }));
        lines.extend(self.answers(&shown, &need.id, here, cx));
        lines
    }

    /// An item by itself, with all of its request. The loop shows rows with the same key
    /// together, so each page has a key of its own, and the last row of the request belongs to
    /// the answers.
    fn alone(&self, need: &Need, cx: &Cx) -> Vec<Line> {
        let shown = self.shown(need, cx);
        let row = self.reads(&shown, cx).unwrap_or(0);
        let mut title = title(need, cx);
        title.stick = Stick::Top;
        let mut lines = vec![title];
        let end = format!("{} answers", need.id);
        for (n, text) in shown.text.iter().enumerate() {
            let key = match n + 1 == shown.text.len() {
                true => end.clone(),
                false => format!("{} {}", need.id, n / page(cx)),
            };
            lines.push(Line {
                marked: cx.focused && n == row,
                asks: true,
                ..Line::new(key, vec![Piece::new(Tone::Text, text)])
            });
        }
        let here = cx.focused && row == shown.text.len();
        let mut answers = self.answers(&shown, &end, here, cx);
        let on = |line: &&mut Line| {
            let mut pieces = line.left.iter().chain(&line.right);
            pieces.any(|p| matches!(p, Piece::Text { tone: Tone::On, .. }))
        };
        if let Some(line) = answers.iter_mut().find(on) {
            line.marked = true;
        }
        lines.extend(answers);
        lines
    }
}

impl Part for Queue {
    fn lines(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        let items = self.items(home, cx);
        let current = self.current(&items);
        let Some(need) = items.get(current) else {
            return Vec::new();
        };
        if self.page.is_some() {
            return self.alone(need, cx);
        }
        let count = |words: String| Line {
            tap: Some(Tap("rest".into())),
            ..Line::new("rest", vec![Piece::new(Tone::Text, words)])
        };
        if !self.open {
            let mut lines = self.full(need, cx);
            if items.len() > 1 {
                let mut rest = count(needs_you(items.len() - 1, "more "));
                rest.marked = cx.focused && self.rest;
                lines.extend([Line::blank(), rest]);
            }
            return lines;
        }
        let mut heading = count(needs_you(items.len(), ""));
        heading.stick = Stick::Top;
        let mut lines = vec![heading];
        for (n, need) in items.iter().enumerate() {
            lines.push(Line::blank());
            if n == current {
                lines.extend(self.full(need, cx));
                continue;
            }
            let first = need.text.lines().next().unwrap_or_default();
            let mut text = Line {
                tap: Some(item(need)),
                asks: true,
                ..Line::new(&need.id, vec![Piece::new(Tone::Text, first)])
            };
            if need.reply == Reply::Pane && session(need).is_some() {
                text.right.push(pill(Choice::Open, need, "Open", false));
            }
            lines.extend([title(need, cx), text]);
        }
        lines
    }

    fn key(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        let items = self.items(home, cx);
        let index = self.current(&items);
        let Some(need) = items.get(index).copied() else {
            return Did::Pass;
        };
        if !cx.focused {
            // The prompt has nothing to close, and passed on its Esc.
            let close = self.open && key.code == Code::Esc;
            self.open &= !close;
            return if close { Did::Done } else { Did::Pass };
        }
        if !self.is_at(need) {
            self.stand(index, home, cx);
        }
        if self.rest {
            match key.code {
                Code::Enter | Code::Right => {
                    self.stand(0, home, cx);
                    self.open = true;
                }
                Code::Up => self.rest = false,
                _ => return Did::Pass,
            }
            return Did::Done;
        }
        let shown = self.shown(need, cx);
        let chooses = self.can_choose(&shown, cx);
        if chooses && shown.choice() == Choice::Write {
            // Someone who moved to "Other…" and types means the answer.
            let starts = need.reply != Reply::Text && key.letter().is_some();
            if self.writing || starts {
                let field = self.written.entry(need.id.clone()).or_default();
                let cx = Cx {
                    rows: WRITTEN,
                    ..*cx
                };
                if field.key(key, &cx) != Typed::Pass {
                    self.writing = true;
                    return Did::Done;
                }
                if self.writing && key.code == Code::Up && need.reply != Reply::Text {
                    // The answers stand above the field.
                    self.writing = false;
                    return Did::Done;
                }
            }
        }
        if key.ctrl || key.alt {
            return Did::Pass;
        }
        let last = shown.choices.len() - 1;
        let to = |on| (Some(on), false);
        match (key.code, self.reads(&shown, cx)) {
            (Code::Enter, _) if chooses => return self.act(&shown, home, cx),
            (Code::Tab, _) if chooses && key.shift => {
                (self.on, self.writing) = to(shown.on.saturating_sub(1));
            }
            (Code::Left, _) if chooses => (self.on, self.writing) = to(shown.on.saturating_sub(1)),
            (Code::Tab | Code::Right, _) if chooses => {
                (self.on, self.writing) = to((shown.on + 1).min(last));
            }
            (Code::Enter | Code::Tab | Code::Left | Code::Right, _) => {}
            (Code::Up | Code::PageUp, Some(row)) => {
                let before = row.saturating_sub(1) / page(cx) * page(cx);
                self.page = Some((before, cx.width));
            }
            (Code::Down | Code::PageDown, Some(row)) => {
                let next = ((row / page(cx) + 1) * page(cx)).min(shown.text.len());
                self.page = Some((next, cx.width));
            }
            (Code::Esc, Some(_)) => (self.page, self.on) = (None, None),
            (Code::Esc, None) if self.open => self.open = false,
            (Code::Up, None) if self.open && index > 0 => self.stand(index - 1, home, cx),
            (Code::Down, None) if self.open && index + 1 < items.len() => {
                self.stand(index + 1, home, cx);
            }
            (Code::Down, None) if !self.open && items.len() > 1 => self.rest = true,
            _ => return Did::Pass,
        }
        Did::Done
    }

    fn tap(&mut self, tap: &Tap, home: &Home, cx: &Cx) -> Did {
        self.rest = false;
        let items = self.items(home, cx);
        if tap.0 == "rest" {
            let open = !self.open;
            self.stand(0, home, cx);
            self.open = open && !items.is_empty();
            return Did::Done;
        }
        if let Some(index) = items.iter().position(|need| *tap == item(need)) {
            if !self.is_at(items[index]) {
                self.stand(index, home, cx);
            }
            // The title of an item that stands by itself leads back.
            self.page = None;
            return Did::Done;
        }
        for (index, need) in items.iter().enumerate() {
            let shown = self.shown(need, cx);
            let hit = |choice: &Choice| target(*choice, need) == tap.0;
            let Some(on) = shown.choices.iter().position(hit) else {
                continue;
            };
            if !self.is_at(need) {
                self.stand(index, home, cx);
            }
            if self.page.is_some() {
                self.page = Some((shown.text.len(), cx.width));
            }
            self.on = Some(on);
            // A tap opens the field, and only Enter sends what is in it.
            self.writing = shown.choices[on] == Choice::Write;
            if self.writing {
                return Did::Done;
            }
            return self.act(&Shown { on, ..shown }, home, cx);
        }
        Did::Done
    }

    fn tap_at(&mut self, tap: &Tap, cell: u16, home: &Home, cx: &Cx) -> Did {
        let items = self.items(home, cx);
        if let Some(need) = items.get(self.current(&items)) {
            let field = self.written.entry(need.id.clone()).or_default();
            let drawn = Cx {
                rows: WRITTEN,
                ..*cx
            };
            if field.tap(tap, cell, &drawn) {
                let choices = self.shown(need, cx).choices;
                self.on = choices.iter().position(|c| *c == Choice::Write);
                (self.writing, self.rest) = (true, false);
                return Did::Done;
            }
        }
        self.tap(tap, home, cx)
    }

    fn paste(&mut self, text: &str, home: &Home, cx: &Cx) -> Did {
        let items = self.items(home, cx);
        let Some(need) = items.get(self.current(&items)) else {
            return Did::Pass;
        };
        let shown = self.shown(need, cx);
        let on = shown.choice() == Choice::Write && self.can_choose(&shown, cx);
        let takes = self.writing || need.reply != Reply::Text;
        if self.rest || !on || !takes {
            return Did::Pass;
        }
        self.writing = true;
        self.written.entry(need.id.clone()).or_default().paste(text);
        Did::Done
    }

    fn enter(&mut self, from: From, home: &Home, cx: &Cx) {
        let last = self.items(home, cx).len().saturating_sub(1);
        let below = from == From::Below;
        self.stand(if below && self.open { last } else { 0 }, home, cx);
        self.rest = below && !self.open && last > 0;
    }

    fn leave(&mut self) {
        (self.at, self.index, self.on, self.page) = (None, 0, None, None);
        (self.rest, self.writing) = (false, false);
    }

    fn open(&self) -> bool {
        self.open || self.page.is_some()
    }

    fn changed(&mut self, home: &Home, cx: &Cx) {
        let needs = &home.needs;
        self.sent
            .retain(|s| needs.iter().any(|n| n.id == s.id && n.seen == s.seen));
        self.later.retain(|v| needs.iter().any(|n| is(n, v)));
        self.ticked.retain(|v, _| needs.iter().any(|n| is(n, v)));
        self.written
            .retain(|id, _| needs.iter().any(|n| n.id == *id));
        let items = self.items(home, cx);
        self.rest &= items.len() > 1;
        let Some((id, seen)) = self.at.clone() else {
            self.open &= !items.is_empty();
            return;
        };
        let writing = self.writing;
        match items.iter().position(|need| need.id == id) {
            Some(index) if items[index].seen == seen => self.index = index,
            Some(index) => {
                self.stand(index, home, cx);
                self.writing = writing;
            }
            None => {
                self.stand(if self.open { self.index } else { 0 }, home, cx);
                // What the person types was not meant for this item.
                self.writing = false;
            }
        }
    }

    /// An answered item comes back when the daemon has kept it until then.
    fn changes_at(&self, now: Secs) -> Option<Secs> {
        let back = self.sent.iter().map(|sent| sent.until);
        back.filter(|at| *at > now).min()
    }

    fn reply_to(&mut self, to: &HomeRequest, reply: HomeReply, home: &Home, _cx: &Cx) -> Did {
        let HomeReply::Refused { say, .. } = reply else {
            return Did::Done;
        };
        let (HomeRequest::Answer { need: id, .. } | HomeRequest::Later { need: id }) = to else {
            return Did::And(Then::Say(say));
        };
        // The person may be at another item by now.
        let sent = self.sent.iter().find(|s| s.id == *id).map(|s| &s.from);
        let from = sent.or_else(|| home.needs.iter().find(|n| n.id == *id).map(|n| &n.from));
        let say = from.map_or_else(|| say.clone(), |from| format!("{from}: {say}"));
        self.sent.retain(|s| s.id != *id);
        self.later.retain(|(later, _)| later != id);
        Did::And(Then::Say(say))
    }

    /// Only the person's own words. A request may hold secrets, and stays in memory.
    fn save(&self) -> Value {
        let written = self.written.iter().filter(|(_, field)| !field.is_empty());
        written
            .map(|(id, field)| (id.clone(), field.save()))
            .collect()
    }

    fn restore(&mut self, saved: Value) {
        let Value::Object(saved) = saved else {
            return;
        };
        for (id, value) in saved {
            self.written.entry(id).or_default().restore(value);
        }
    }
}

#[cfg(test)]
#[path = "queue_tests.rs"]
mod tests;
