// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What needs you: the first item with its answers, and the count of the rest.
//!
//! Only Enter and a tap answer, and only what this screen shows. A request that is too long to
//! stand above its answers opens by itself, with the answers under its last row.

use crate::cursor::{Field, Typed};
use crate::view::{Code, Cx, Did, From, Key, Line, Part, Piece, Stick, Tap, Then, Tone, age, wrap};
use serde_json::Value;
use std::collections::HashMap;
use unicode_width::UnicodeWidthStr;
use vapor_proto::home::{Given, Home, HomeReply, HomeRequest, Need, Reply};

/// The daemon's name for an answer in the person's own words.
const OTHER: &str = "other";
/// A request with more rows than this opens by itself.
const SHORT: usize = 6;
/// Rows of a longer one that show before that.
const START: usize = 3;
/// Rows of a written answer that show at once.
const WRITTEN: u16 = 4;

/// An item, and which words of it the person saw.
type Version = (String, String);

#[derive(Debug, Default)]
pub struct Queue {
    /// Shows every item.
    open: bool,
    /// The item with the highlight, and its place, in case it goes away.
    at: Option<Version>,
    index: usize,
    /// The highlight is on the count of the rest.
    rest: bool,
    /// Which of the item's choices is highlighted.
    on: usize,
    ticked: Vec<usize>,
    /// Shows the item alone, with the highlight on this row of its request. The row after the
    /// last one has the answers.
    row: Option<usize>,
    /// What is typed goes to the answer.
    writing: bool,
    written: HashMap<String, Field>,
    /// Answered here. The daemon takes them out of the queue in a moment.
    sent: Vec<Version>,
    /// Put off here, in this order.
    later: Vec<Version>,
}

/// What the person can do with an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    /// The answer at this place.
    Answer(usize),
    /// An answer in their own words.
    Write,
    /// Sends the ticked answers.
    Send,
    ShowAll,
    Later,
    Open,
}

impl Choice {
    fn name(self) -> String {
        match self {
            Self::Answer(n) => n.to_string(),
            Self::Write => "write".into(),
            Self::Send => "send".into(),
            Self::ShowAll => "all".into(),
            Self::Later => "later".into(),
            Self::Open => "open".into(),
        }
    }
}

fn version(need: &Need) -> Version {
    (need.id.clone(), need.seen.clone())
}

/// The session that an item is about, or the chat of its mission.
fn session<'a>(need: &'a Need, home: &'a Home) -> Option<&'a str> {
    let mission = || {
        let mission = home
            .missions
            .iter()
            .find(|m| Some(&m.id) == need.mission.as_ref());
        mission?.chat.as_deref()
    };
    need.session.as_deref().or_else(mission)
}

/// The whole request.
fn request(need: &Need, width: u16) -> Vec<String> {
    let width = usize::from(width);
    // The rest of a command stands under its first word.
    let hang = if need.text.starts_with("Run ") { 4 } else { 0 };
    let mut rows = wrap(&need.text, width, hang);
    rows.extend(need.detail.iter().flat_map(|detail| wrap(detail, width, 0)));
    rows
}

/// Whether the whole request is on screen together with its answers.
fn fits(need: &Need, cx: &Cx) -> bool {
    let others = if cx.narrow() { 8 } else { 4 };
    let room = usize::from(cx.rows).saturating_sub(others).min(SHORT);
    request(need, cx.width).len() <= room
}

fn choices(need: &Need, home: &Home, whole: bool) -> Vec<Choice> {
    let open = session(need, home).map(|_| Choice::Open);
    let mut choices = match &need.reply {
        Reply::Pane => return open.into_iter().chain([Choice::Later]).collect(),
        _ if !whole => vec![Choice::ShowAll],
        Reply::Text => vec![Choice::Write],
        Reply::One { answers } | Reply::Several { answers } => {
            let answers = answers.iter().enumerate();
            answers
                .map(|(n, a)| {
                    if a.id == OTHER {
                        Choice::Write
                    } else {
                        Choice::Answer(n)
                    }
                })
                .collect()
        }
    };
    if whole && matches!(need.reply, Reply::Several { .. }) {
        choices.push(Choice::Send);
    }
    choices.push(Choice::Later);
    choices.extend(open);
    choices
}

/// In a question with several answers, those that can go together. Others answer alone.
fn ticks(need: &Need, answer: usize) -> bool {
    matches!(&need.reply, Reply::Several { answers }
        if answers.get(answer).is_some_and(|a| a.id.parse::<usize>().is_ok()))
}

fn ask(request: HomeRequest) -> Did {
    Did::And(Then::Ask(request))
}

impl Queue {
    fn items<'a>(&self, home: &'a Home) -> Vec<&'a Need> {
        let needs = home.needs.iter();
        let mut items: Vec<_> = needs.filter(|n| !self.sent.contains(&version(n))).collect();
        items.sort_by_key(|n| {
            self.later
                .iter()
                .position(|v| *v == version(n))
                .map_or(0, |p| p + 1)
        });
        items
    }

    /// The place of the item that the person is at, or else of the first one.
    fn current(&self, items: &[&Need]) -> usize {
        let at = self.at.as_ref();
        at.and_then(|(id, _)| items.iter().position(|n| n.id == *id))
            .unwrap_or_else(|| self.index.min(items.len().saturating_sub(1)))
    }

    /// Moves the highlight to the item at this place.
    fn stand(&mut self, index: usize, home: &Home) {
        let items = self.items(home);
        self.index = index.min(items.len().saturating_sub(1));
        let item = items.get(self.index);
        self.at = item.map(|n| version(n));
        self.writing = item.is_some_and(|n| n.reply == Reply::Text);
        self.open &= item.is_some();
        (self.on, self.row, self.rest) = (0, None, false);
        self.ticked.clear();
    }

    fn choices(&self, need: &Need, home: &Home, cx: &Cx) -> Vec<Choice> {
        choices(need, home, self.row.is_some() || fits(need, cx))
    }

    fn send(&mut self, need: &Need, given: Given, home: &Home) -> Did {
        self.sent.push(version(need));
        self.stand(self.index, home);
        ask(HomeRequest::Answer {
            need: need.id.clone(),
            seen: need.seen.clone(),
            given,
        })
    }

    fn act(&mut self, need: &Need, choice: Choice, home: &Home, cx: &Cx) -> Did {
        match choice {
            Choice::Answer(n) if ticks(need, n) => {
                if let Some(at) = self.ticked.iter().position(|t| *t == n) {
                    self.ticked.remove(at);
                } else {
                    self.ticked.push(n);
                }
                Did::Done
            }
            Choice::Answer(n) => match &need.reply {
                Reply::One { answers } | Reply::Several { answers } => {
                    self.send(need, Given::One(answers[n].id.clone()), home)
                }
                Reply::Text | Reply::Pane => Did::Done,
            },
            Choice::Write if self.writing => {
                let field = self.written.entry(need.id.clone()).or_default();
                if field.text().trim().is_empty() {
                    return Did::Done;
                }
                let text = field.take();
                self.send(need, Given::Text(text), home)
            }
            Choice::Write => {
                self.writing = true;
                Did::Done
            }
            Choice::Send if self.ticked.is_empty() => {
                Did::And(Then::Say("Choose at least one answer.".into()))
            }
            Choice::Send => {
                self.ticked.sort_unstable();
                let ids = self.ticked.iter().map(usize::to_string).collect();
                self.send(need, Given::Several(ids), home)
            }
            Choice::ShowAll => {
                // The bottom row of the first page, so that Down brings the next one.
                let last = request(need, cx.width).len();
                self.row = Some(usize::from(cx.rows).saturating_sub(2).min(last));
                Did::Done
            }
            Choice::Later => {
                self.later.retain(|(id, _)| *id != need.id);
                self.later.push(version(need));
                self.stand(self.index, home);
                ask(HomeRequest::Later {
                    need: need.id.clone(),
                })
            }
            Choice::Open => match session(need, home) {
                Some(session) => ask(HomeRequest::Open {
                    session: session.into(),
                    from: None,
                }),
                None => Did::Done,
            },
        }
    }

    // ---- The rows ----

    fn title(&self, need: &Need, cx: &Cx) -> Line {
        let mut wait = age(cx.now, need.since);
        let mut right = Vec::new();
        if !cx.narrow() {
            if wait != "now" {
                wait = format!("waiting {wait}");
            }
            let client = need
                .client
                .map(|c| Piece::new(Tone::Dim, format!("{}  ", c.name())));
            right.extend(client);
        }
        right.push(Piece::new(Tone::Dim, wait));
        let mut line = Line::new(&need.id, vec![Piece::new(Tone::Title, need.from.as_str())]);
        line.tap = Some(Tap(format!("item {}", need.id)));
        line.right(right)
    }

    /// The choices, two to a row on a phone. An answer is never cut.
    fn pills(&self, need: &Need, choices: &[Choice], on: Option<usize>, cx: &Cx) -> Vec<Line> {
        let width = usize::from(cx.width);
        let mut rows: Vec<(usize, usize, Line)> = Vec::new();
        for (n, choice) in choices.iter().enumerate() {
            let label = match (choice, &need.reply) {
                (Choice::Write, Reply::Text) => continue,
                (Choice::Answer(a), Reply::One { answers } | Reply::Several { answers }) => {
                    let tick = match (ticks(need, *a), self.ticked.contains(a)) {
                        (false, _) => "",
                        (true, false) => "· ",
                        (true, true) => "✓ ",
                    };
                    format!("{tick}{}", answers[*a].label)
                }
                (Choice::Write, _) => "Other…".into(),
                (Choice::Send, _) => "Send".into(),
                (Choice::ShowAll, _) => "Show all".into(),
                (Choice::Later, _) => "Later".into(),
                (Choice::Open | Choice::Answer(_), _) => "Open".into(),
            };
            let tone = if on == Some(n) { Tone::On } else { Tone::Text };
            let tap = format!("{} {} {}", choice.name(), need.seen, need.id);
            for part in wrap(&label, width.saturating_sub(2), 0) {
                let part = format!(" {part} ");
                let cells = part.width();
                let pill = Piece::tap(tone, part, tap.clone());
                let new = rows.last().is_none_or(|(count, used, _)| {
                    used + 2 + cells > width
                        || cx.narrow() && (*count == 2 || *choice == Choice::Later)
                });
                if new {
                    rows.push((1, cells, Line::new(&need.id, vec![pill])));
                } else if let Some((count, used, line)) = rows.last_mut() {
                    if *choice == Choice::Open && need.reply != Reply::Pane {
                        line.right.push(pill);
                    } else {
                        line.left.push(Piece::new(Tone::Text, "  "));
                        line.left.push(pill);
                    }
                    (*count, *used) = (*count + 1, *used + 2 + cells);
                }
            }
        }
        let mut lines = Vec::new();
        for (_, _, line) in rows {
            if cx.narrow() && !lines.is_empty() {
                lines.push(Line::blank());
            }
            lines.push(line);
        }
        lines
    }

    /// An item with its choices.
    fn item(&self, need: &Need, home: &Home, cx: &Cx) -> Vec<Line> {
        let here = cx.focused && !self.rest;
        let choices = self.choices(need, home, cx);
        let on = self.on.min(choices.len() - 1);
        let mut text = request(need, cx.width);
        let end = text.len();
        let whole = self.row.is_some() || fits(need, cx);
        if !whole && need.reply != Reply::Pane {
            text.truncate(START);
            if let Some(last) = text.last_mut() {
                last.push('…');
            }
        }
        let mut lines = vec![self.title(need, cx)];
        lines[0].marked = here && self.row.is_none();
        for (n, row) in text.into_iter().enumerate() {
            let mut line = Line::new(&need.id, vec![Piece::new(Tone::Text, row)]);
            line.marked = here && self.row == Some(n);
            lines.push(line);
        }
        let answers = self.row.is_none_or(|row| row >= end);
        let first = lines.len();
        let highlighted = (here && answers).then_some(on);
        let writes = choices[on] == Choice::Write && self.writing;
        if need.reply == Reply::Text && whole || writes && answers {
            let cx = Cx {
                rows: WRITTEN,
                focused: here && writes && answers,
                ..*cx
            };
            let empty = Field::default();
            let field = self.written.get(&need.id).unwrap_or(&empty);
            lines.extend(field.lines(&need.id, "Write an answer", &cx));
        }
        lines.extend(self.pills(need, &choices, highlighted, cx));
        if self.row.is_some() {
            lines[0].stick = Stick::Top;
            if let Some(line) = lines.get_mut(first) {
                line.marked = here && answers;
            }
        }
        lines
    }
}

impl Part for Queue {
    fn lines(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        let items = self.items(home);
        let current = self.current(&items);
        let Some(need) = items.get(current) else {
            return Vec::new();
        };
        let needs = |n: usize| if n == 1 { "needs" } else { "need" };
        if self.row.is_some() || !self.open {
            let mut lines = self.item(need, home, cx);
            let more = items.len() - 1;
            if self.row.is_none() && more > 0 {
                let words = format!("{more} more {} you", needs(more));
                let mut rest = Line::new("rest", vec![Piece::new(Tone::Dim, words)]);
                rest.marked = cx.focused && self.rest;
                rest.tap = Some(Tap("rest".into()));
                lines.extend([Line::blank(), rest]);
            }
            return lines;
        }
        let words = format!("{} {} you", items.len(), needs(items.len()));
        let mut heading = Line::new("rest", vec![Piece::new(Tone::Dim, words)]);
        heading.stick = Stick::Top;
        let mut lines = vec![heading];
        for (n, need) in items.iter().enumerate() {
            lines.push(Line::blank());
            if n == current {
                lines.extend(self.item(need, home, cx));
                continue;
            }
            let title = self.title(need, cx);
            let first = need.text.lines().next().unwrap_or_default();
            let mut text = Line::new(&need.id, vec![Piece::new(Tone::Text, first)]);
            text.tap = title.tap.clone();
            lines.extend([title, text]);
        }
        lines
    }

    fn key(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        let items = self.items(home);
        let index = self.current(&items);
        let Some(need) = items.get(index).copied() else {
            return Did::Pass;
        };
        if self.at.as_ref() != Some(&version(need)) {
            self.stand(index, home);
        }
        if self.rest {
            match key.code {
                Code::Enter | Code::Right => {
                    self.stand(0, home);
                    self.open = true;
                }
                Code::Up => self.rest = false,
                _ => return Did::Pass,
            }
            return Did::Done;
        }
        let choices = self.choices(need, home, cx);
        let on = self.on.min(choices.len() - 1);
        let end = request(need, cx.width).len();
        let answers = self.row.is_none_or(|row| row >= end);
        if answers && self.writing && choices[on] == Choice::Write {
            let field = self.written.entry(need.id.clone()).or_default();
            let cx = Cx {
                rows: WRITTEN,
                ..*cx
            };
            if field.key(key, &cx) != Typed::Pass {
                return Did::Done;
            }
        }
        if key.ctrl || key.alt {
            return Did::Pass;
        }
        let page = usize::from(cx.rows).saturating_sub(2).max(1);
        match (key.code, self.row) {
            (Code::Enter, _) if answers => return self.act(need, choices[on], home, cx),
            (Code::Enter, _) => {}
            (Code::Tab, _) if answers && key.shift => self.on = on.saturating_sub(1),
            (Code::Tab | Code::Right, _) if answers => self.on = (on + 1).min(choices.len() - 1),
            (Code::Left, _) if answers => self.on = on.saturating_sub(1),
            (Code::Tab | Code::Left | Code::Right, _) => {}
            (Code::Up, Some(row)) => self.row = Some(row.saturating_sub(1)),
            (Code::Down, Some(row)) => self.row = Some((row + 1).min(end)),
            (Code::PageUp, Some(row)) => self.row = Some(row.saturating_sub(page)),
            (Code::PageDown, Some(row)) => self.row = Some((row + page).min(end)),
            (Code::Esc, Some(_)) => (self.row, self.on) = (None, 0),
            (Code::Esc, None) if self.open => self.open = false,
            (Code::Up, None) if self.open && index > 0 => self.stand(index - 1, home),
            (Code::Down, None) if self.open && index + 1 < items.len() => {
                self.stand(index + 1, home);
            }
            (Code::Down, None) if !self.open && items.len() > 1 => self.rest = true,
            _ => return Did::Pass,
        }
        Did::Done
    }

    fn tap(&mut self, tap: &Tap, home: &Home, cx: &Cx) -> Did {
        let items = self.items(home);
        if tap.0 == "rest" {
            self.stand(0, home);
            self.open = true;
            return Did::Done;
        }
        let Some((name, rest)) = tap.0.split_once(' ') else {
            return Did::Done;
        };
        if name == "item" {
            if let Some(index) = items.iter().position(|n| n.id == rest)
                && self.at.as_ref().is_none_or(|(id, _)| id != rest)
            {
                self.stand(index, home);
            }
            return Did::Done;
        }
        // A tap names the words that were on screen, and other words don't get the answer.
        let index = items
            .iter()
            .position(|n| rest == format!("{} {}", n.seen, n.id));
        let Some(index) = index else {
            return Did::Done;
        };
        let need = items[index];
        if self.at.as_ref() != Some(&version(need)) {
            self.stand(index, home);
        }
        let choices = self.choices(need, home, cx);
        let Some(on) = choices.iter().position(|c| c.name() == name) else {
            return Did::Done;
        };
        self.on = on;
        if choices[on] == Choice::Write {
            self.writing = true;
            return Did::Done;
        }
        if let Some(row) = &mut self.row {
            *row = request(need, cx.width).len();
        }
        self.act(need, choices[on], home, cx)
    }

    fn tap_at(&mut self, tap: &Tap, cell: u16, home: &Home, cx: &Cx) -> Did {
        let id = self.at.as_ref().map(|(id, _)| id.clone());
        let field = id.and_then(|id| self.written.get_mut(&id));
        if field.is_some_and(|field| {
            field.tap(
                tap,
                cell,
                &Cx {
                    rows: WRITTEN,
                    ..*cx
                },
            )
        }) {
            self.writing = true;
            return Did::Done;
        }
        self.tap(tap, home, cx)
    }

    fn paste(&mut self, text: &str, home: &Home, cx: &Cx) -> Did {
        let items = self.items(home);
        let Some(need) = items.get(self.current(&items)) else {
            return Did::Pass;
        };
        let choice = self.choices(need, home, cx).get(self.on).copied();
        if self.rest || !self.writing || choice != Some(Choice::Write) {
            return Did::Pass;
        }
        self.written.entry(need.id.clone()).or_default().paste(text);
        Did::Done
    }

    fn enter(&mut self, from: From, home: &Home, _cx: &Cx) {
        let last = self.items(home).len().saturating_sub(1);
        let below = from == From::Below;
        self.stand(if below && self.open { last } else { 0 }, home);
        self.rest = below && !self.open && last > 0;
    }

    fn leave(&mut self) {
        (self.at, self.index, self.on, self.row) = (None, 0, 0, None);
        (self.rest, self.writing) = (false, false);
        self.ticked.clear();
    }

    fn open(&self) -> bool {
        self.open || self.row.is_some()
    }

    fn changed(&mut self, home: &Home, _cx: &Cx) {
        let there = |v: &Version| home.needs.iter().any(|n| version(n) == *v);
        self.sent.retain(there);
        self.later.retain(there);
        self.written
            .retain(|id, _| home.needs.iter().any(|n| n.id == *id));
        let items = self.items(home);
        let Some((id, seen)) = self.at.clone() else {
            self.open &= !items.is_empty();
            return;
        };
        let index = items.iter().position(|n| n.id == id);
        match index {
            Some(index) if items[index].seen == seen => self.index = index,
            Some(index) => {
                let writing = self.writing;
                self.stand(index, home);
                self.writing = writing;
            }
            None => {
                self.stand(self.index, home);
                // What the person types was not meant for the next item.
                self.writing = false;
            }
        }
    }

    fn reply(&mut self, reply: HomeReply, _home: &Home, _cx: &Cx) -> Did {
        let HomeReply::Refused { say, .. } = reply else {
            return Did::Done;
        };
        // An answer that did go through leaves the queue by itself.
        self.sent.clear();
        self.later.clear();
        Did::And(Then::Say(say))
    }

    fn save(&self) -> Value {
        // Only the person's own words. A request may hold secrets, and stays in memory.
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
            let mut field = Field::default();
            field.restore(value);
            self.written.insert(id, field);
        }
    }
}
