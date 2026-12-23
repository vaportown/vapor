// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What needs you: the first item with its answers, and the count of the rest. A wide pane has
//! as many items as fit, and all of a request in the preview.
//!
//! Only Enter and a tap answer, and only what this screen shows. A request that is too long to
//! stand above its answers stands beside them. Where that isn't possible, it is read by itself,
//! page by page, with the answers after the last row. They count once every row was in view.

use crate::cursor::{Field, Typed};
use crate::tiles;
use crate::view::{
    CellWidth, Code, Cx, Did, From, Ground, Key, Line, Part, Piece, Stick, Tap, Then, Tone, age,
    wrap,
};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use vapor_proto::home::{
    Given, Home, HomeReply, HomeRequest, Moment, Need, NeedKind, Refusal, Reply, Secs, SessionState,
};

/// The daemon's name for an answer in the person's own words.
const OTHER: &str = "other";
/// A request with more rows than this shows only its first ones in the queue.
const SHORT: usize = 6;
/// So many of them, and a row that says how many follow.
const START: usize = 2;
/// Rows of what the agent said last, in the preview of a request that came without a reason.
const WHY: usize = 6;
/// The mark before a request title and the space after it.
const INDENT: u16 = 2;
/// Cells for the wait at the right end of a title. They are the same for a long and a short one,
/// so that no row changes while the person reads.
const WAIT: usize = 8;
/// What an empty field for an answer says.
const HINT: &str = "Write an answer";
pub(crate) const FINISHED: &str = "finished";
pub(crate) const NOTICE: &str = "It no longer waits for an answer. Esc closes this.";
const CLOSE_FINISHED: &str = "close-finished";
/// Rows of a written answer that show at once.
const WRITTEN: u16 = 4;
/// An answer that went out hides its item for this many seconds at most. The daemon takes the
/// item away long before, and an item must never stay hidden when it still waits.
const HIDE: Secs = 10;
/// After an answer that opened a window. Without it, the item looks as if nothing had happened.
const GOES_ON: &str = "The item goes away when it's done.";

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
    /// The person reads the item by itself. This is the row with the highlight, or the number
    /// of rows for the answers, and the width that gave these rows.
    page: Option<(usize, u16)>,
    /// The rows of a request that were in view while the person read it by itself. Another
    /// version of it has other words, and another width has other rows.
    read: HashMap<String, HashSet<usize>>,
    /// What is typed goes to the answer.
    writing: bool,
    written: HashMap<(String, String), Field>,
    /// Titles of refused answers that can still be tried again. The update
    /// that removes the question may be waiting for a pause in the typing.
    refused: HashMap<(String, String), String>,
    from: String,
    /// An open field or a refused answer stays with its old title. More than one
    /// answer can come back while the person is still reading the first.
    finished: VecDeque<(String, Field)>,
    sent: Vec<Sent>,
    /// Items that the person put off here, in this order, and their versions.
    later: Vec<(String, String)>,
}

/// The place in an answer survives even if the next program cannot read the old feed.
#[derive(serde::Serialize, serde::Deserialize)]
struct Place {
    version: (String, String),
    from: String,
    on: Option<usize>,
    page: Option<(usize, u16)>,
    writing: bool,
    open: bool,
}

/// An item that was answered here.
#[derive(Debug)]
struct Sent {
    version: (String, String),
    from: String,
    until: Secs,
    /// It opens the window where the person goes on, and the item stays.
    opens: bool,
    /// If the question disappears before the reply, keep the original field
    /// here. The outgoing text can also contain labels of ticked choices.
    awaiting_text_reply: bool,
    field: Option<Field>,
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
    /// The rows of the request, and under them what its client says about it.
    text: Vec<Piece>,
    /// Only the first rows of it stand here.
    cut: bool,
    choices: Vec<Choice>,
    on: usize,
}

impl Shown<'_> {
    fn choice(&self) -> Choice {
        self.choices[self.on]
    }

    /// Its rows in the queue, without what the person types.
    fn height(&self, cx: &Cx) -> usize {
        let text = self.text.len();
        let text = if self.cut { text.min(START + 1) } else { text };
        1 + text + pills(self.need, &self.choices, None, &[], cx).len()
    }
}

/// Names the rows of an item, here and in the preview. A request that changed has new ones.
pub fn key(need: &Need) -> String {
    format!("{} {}", need.id, need.seen)
}

/// Names the rows of a request at this width.
fn rows(need: &Need, cx: &Cx) -> String {
    format!("{} {}", key(need), cx.width)
}

/// Whether the rows with this name belong to the item. Each page of a long request has a name
/// of its own, which starts with the item's.
fn has(need: &Need, name: &str) -> bool {
    let rest = name.strip_prefix(need.id.as_str());
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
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

/// All rows of a request. A long line of a command breaks before `&&`, `||`, and `|` first, and
/// goes on further in, so that nobody takes the rest of it for a line of its own.
fn request(need: &Need, width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    for line in need.text.lines() {
        let line = line.replace('\t', "    ");
        if need.kind != NeedKind::Permission || line.width() <= width {
            rows.extend(wrap(&line, width, 0));
            continue;
        }
        let mut text = line.trim_start_matches(' ').to_owned();
        let own = (line.len() - text.len()).min(width / 2);
        for sign in ["&&", "||", "|"] {
            text = text.replace(&format!(" {sign} "), &format!("\n{sign} "));
        }
        for (n, part) in text.lines().enumerate() {
            let own = if n == 0 { own } else { own + 4 };
            rows.extend(wrap(&format!("{:own$}{part}", ""), width, own + 4));
        }
    }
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
    format!("{choice:?} {}", key(need))
}

/// Whether this answer opens the window where the person goes on.
fn opens(need: &Need, given: &Given) -> bool {
    matches!((&need.reply, given), (Reply::One { answers }, Given::One(id))
        if answers.iter().any(|answer| answer.opens && answer.id == *id))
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

/// A phone has blank rows for a thumb. A column of a wide pane can be as narrow.
fn thumbs(cx: &Cx) -> bool {
    cx.narrow() && cx.room.is_none()
}

/// In a column the answers line up with the title. In a small pane they use the full width.
fn indent(cx: &Cx) -> u16 {
    if cx.room.is_some() { INDENT } else { 0 }
}

/// The cells for that.
fn under(cx: &Cx) -> Cx {
    Cx {
        width: cx.width.saturating_sub(indent(cx)),
        ..*cx
    }
}

/// The same for the preview. It is in a wide pane, whatever its own width is.
fn beside(width: u16, rows: u16, cx: &Cx) -> Cx {
    under(&Cx {
        width,
        rows,
        room: Some(rows),
        ..*cx
    })
}

/// The choices, with Open at the right end. Many stand closer together when that saves a row,
/// except on a phone, where a thumb needs the space.
fn pills(
    need: &Need,
    choices: &[Choice],
    on: Option<usize>,
    ticked: &[usize],
    cx: &Cx,
) -> Vec<Line> {
    let apart = |gap| spread(need, choices, on, ticked, gap, cx);
    let rows = apart("  ");
    if rows.len() > 1 && !thumbs(cx) {
        let closer = apart(" ");
        if closer.len() < rows.len() {
            return closer;
        }
    }
    rows
}

/// The choices, with this gap between them. On a phone, a blank row above each row leaves room
/// for the thumb. An answer is never cut, and one that takes several rows has them to itself.
fn spread(
    need: &Need,
    choices: &[Choice],
    on: Option<usize>,
    ticked: &[usize],
    gap: &str,
    cx: &Cx,
) -> Vec<Line> {
    // The space before the first word and the one after the last stand in the margins.
    let width = usize::from(cx.width) + 2;
    let (mut rows, mut row, mut used) = (Vec::new(), Line::default(), 0);
    for (n, choice) in choices.iter().copied().enumerate() {
        if choice == Choice::Write && need.reply == Reply::Text {
            continue;
        }
        let words = label(choice, need, ticked);
        let parts = wrap(&words, width - 2, 2);
        for (part, words) in parts.iter().enumerate() {
            let pill = pill(choice, need, words, on == Some(n));
            if used > 0 && (parts.len() > 1 || used + gap.len() + pill.width() > width) {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            if thumbs(cx) && used == 0 && part == 0 {
                rows.push(Line::blank());
            }
            if choice == Choice::Open {
                row.right.push(pill);
                continue;
            }
            if used > 0 {
                row.left.push(Piece::new(Tone::Text, gap));
                used += gap.len();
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

/// Puts an empty field on the row of the other choices. It gets rows of its own once there is
/// something in it.
fn hint(rows: &mut [Line], need: &Need) {
    let hint = Piece::tap(Tone::Dim, format!("{HINT} "), target(Choice::Write, need));
    let gap = Piece::new(Tone::Text, "  ");
    rows[0].left.splice(0..0, [hint, gap]);
}

/// How many rows of a long request to show at once. The loop keeps two rows in view above and
/// under them, and the title stays.
fn page(cx: &Cx) -> usize {
    usize::from(cx.rows).saturating_sub(5).max(1)
}

/// Who waits, and for how long.
fn waits(need: &Need, brief: bool, cx: &Cx) -> Vec<Piece> {
    let mut wait = age(cx.now, need.since);
    let mut pieces = Vec::new();
    if !brief {
        if need.since + 60 <= cx.now {
            wait = format!("waiting {wait}");
        }
        let client = need.client.map(|client| format!("{}  ", client.name()));
        pieces.extend(client.map(|client| Piece::new(Tone::Dim, client)));
    }
    pieces.push(Piece::new(Tone::Dim, wait));
    pieces
}

/// Whether there is only room for how long. A title matters more than who waits, and in a
/// column all of them have the same at the right end.
fn brief<'a>(needs: impl IntoIterator<Item = &'a Need>, cx: &Cx) -> bool {
    // The title has the full row, including any indent taken out by `under`.
    let width = usize::from(cx.width) + usize::from(indent(cx));
    let over = |need: &Need| {
        let right = waits(need, false, cx);
        let right: usize = right.iter().map(Piece::width).sum();
        usize::from(INDENT) + need.from.width() + 2 + right > width
    };
    thumbs(cx) || needs.into_iter().any(over)
}

fn title(need: &Need, name: &str, brief: bool, cx: &Cx) -> Line {
    let left = vec![
        Piece::state(SessionState::NeedsYou),
        Piece::new(Tone::Text, " "),
        Piece::new(Tone::Title, name),
    ];
    Line {
        tap: Some(item(need)),
        asks: true,
        ..Line::new(key(need), left).right(waits(need, brief, cx))
    }
}

/// A row of what an item says.
fn row(need: &Need, text: Piece, cx: &Cx) -> Line {
    Line {
        tap: Some(item(need)),
        asks: true,
        indent: indent(cx),
        ..Line::new(key(need), vec![text])
    }
}

/// An item in the preview: everything that stands above its answers, what happened before it, and
/// whether the answers fit under all of it.
fn whole<'a>(need: &Need, home: &'a Home, cx: &Cx) -> (Vec<Line>, Cow<'a, [Moment]>, bool) {
    let width = usize::from(cx.width);
    // The queue cuts a long title, so here is the place to read it.
    let mut name = tiles::start(&need.from, width.saturating_sub(WAIT), 3).into_iter();
    let first = title(need, &name.next().unwrap_or_default(), true, cx);
    let others = name.map(|name| row(need, Piece::new(Tone::Title, name), cx));
    let stick = Stick::Top;
    let title = std::iter::once(first).chain(others);
    let mut lines: Vec<_> = title.map(|line| Line { stick, ..line }).collect();
    let mut past: &[Moment] = &[];
    let session = need.session.as_ref().and_then(|id| home.session(id));
    if let Some(session) = session {
        lines.extend(tiles::facts(session, home, width));
        past = tiles::past(session, home.recent(&session.id));
    }
    lines.push(Line::blank());
    let words = |text: String| row(need, Piece::new(Tone::Text, text), cx);
    let about = need.detail.iter().flat_map(|about| wrap(about, width, 0));
    let mut why: Vec<_> = about.map(words).collect();
    if !why.is_empty() {
        why.push(Line::blank());
    }
    // Two cells stay free at the right end of the ground.
    let request = request(need, width.saturating_sub(2));
    let edge = || std::iter::once(Line::blank());
    let request = edge().chain(request.into_iter().map(words)).chain(edge());
    let answers = 1 + pills(need, &choices(need, true), None, &[], cx).len();
    let request = request.map(|line| Line {
        ground: Ground::Alarm,
        ..line
    });
    let request: Vec<_> = request.collect();
    let used = lines.len() + why.len() + request.len() + answers;
    let free = usize::from(cx.rows).checked_sub(used);
    let mut before = Cow::Borrowed(past);
    // What the agent said last can arrive after its request, so it only takes what is left.
    if let Some(free @ 2..) = free.filter(|_| why.is_empty()) {
        (why, before) = tiles::last_words(past, width, WHY.min(free - 1));
        if !why.is_empty() {
            why.push(Line::blank());
        }
    }
    lines.extend(why);
    lines.extend(request);
    lines.push(Line::blank());
    (lines, before, free.is_some())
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
    /// Before the first feed, the answer can take more words but cannot go out.
    fn waiting(&self, home: &Home) -> Option<&(String, String)> {
        self.at
            .as_ref()
            .filter(|_| self.writing && home.needs.is_empty())
    }

    fn waiting_field(&mut self, home: &Home) -> Option<&mut Field> {
        let at = self.waiting(home)?.clone();
        Some(self.written.entry(at).or_default())
    }

    /// A late refusal waits its turn behind the field that has the cursor.
    fn finished(&self) -> Option<&(String, Field)> {
        self.finished.front().filter(|_| !self.writing || self.rest)
    }

    fn finished_field(&mut self) -> Option<&mut Field> {
        self.finished()?;
        self.finished.front_mut().map(|(_, field)| field)
    }

    /// Whether the daemon has an answer to this item that `opens` a window, or one that doesn't.
    fn is_sent(&self, need: &Need, opens: bool, cx: &Cx) -> bool {
        let mut sent = self.sent.iter();
        sent.any(|s| s.opens == opens && is(need, &s.version) && cx.now < s.until)
    }

    fn items<'a>(&self, home: &'a Home, cx: &Cx) -> Vec<&'a Need> {
        let hidden = |need: &Need| self.is_sent(need, false, cx);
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
        self.from = item.map_or_else(String::new, |need| need.from.clone());
        self.writing = item.is_some_and(|need| need.reply == Reply::Text);
        self.open &= item.is_some();
        (self.on, self.page, self.rest) = (None, None, false);
    }

    fn ticks(&self, need: &Need) -> &[usize] {
        self.ticked
            .get(&version(need))
            .filter(|picks| picks.iter().all(|&n| ticks(need, n)))
            .map_or(&[], Vec::as_slice)
    }

    fn shown<'a>(&self, need: &'a Need, home: &Home, cx: &Cx) -> Shown<'a> {
        let width = usize::from(cx.width);
        let request = request(need, width).into_iter();
        let request = request.map(|row| Piece::new(Tone::Text, row));
        let about = need.detail.iter().flat_map(|about| wrap(about, width, 0));
        let about = about.map(|row| Piece::new(Tone::Dim, row));
        let mut shown = Shown {
            need,
            text: request.chain(about).collect(),
            cut: false,
            choices: choices(need, true),
            on: 0,
        };
        if self.page.is_none() {
            let long = shown.text.len();
            let in_preview = |(width, rows)| whole(need, home, &beside(width, rows, cx)).2;
            // The list has a heading and a blank row.
            let room = usize::from(cx.rows).saturating_sub(if self.open { 2 } else { 0 });
            if long > START + 1 && cx.beside.is_some_and(in_preview) {
                shown.cut = true;
            } else if long > SHORT || shown.height(cx) > room {
                shown.cut = true;
                shown.choices = choices(need, false);
            }
        }
        let last = shown.choices.len() - 1;
        let first = if need.reply == Reply::Pane { last } else { 0 };
        shown.on = self.on.unwrap_or(first).min(last);
        shown
    }

    /// The items that stand with their answers while the queue is closed, and the place of the
    /// first of them. In a wide pane those are as many as fit.
    fn view<'a>(&self, items: &[&'a Need], home: &Home, cx: &Cx) -> (usize, Vec<Shown<'a>>) {
        let at = self.current(items);
        let shown = |need: &&'a Need| self.shown(need, home, cx);
        let Some(room) = cx.room else {
            return (at, items.get(at).map(shown).into_iter().collect());
        };
        let mut view: Vec<_> = items.iter().map(shown).collect();
        // Each has a blank row under it, except for the last one of all.
        let rows: Vec<_> = view.iter().map(|shown| shown.height(cx) + 1).collect();
        let room = usize::from(room);
        let mut first = 0;
        if rows.iter().sum::<usize>() > room + 1 {
            // One row is for the count of the rest.
            let (mut last, mut used) = (0, 1);
            while last < rows.len() && (last <= at || used + rows[last] <= room) {
                used += rows[last];
                last += 1;
            }
            while first < at && used > room {
                used -= rows[first];
                first += 1;
            }
            view.truncate(last);
            view.drain(..first);
        }
        (first, view)
    }

    /// The places of the items that the highlight can go to. The count stands for the others.
    fn reach(&self, items: &[&Need], home: &Home, cx: &Cx) -> Range<usize> {
        if self.open {
            return 0..items.len();
        }
        let (first, view) = self.view(items, home, cx);
        first..first + view.len()
    }

    /// Where the highlight goes when its item is done.
    fn next(&self, cx: &Cx) -> usize {
        if self.open || cx.room.is_some() {
            self.index
        } else {
            0
        }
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

    /// The first row that was never in view, while the person reads a request by itself.
    fn unread(&self, shown: &Shown<'_>, cx: &Cx) -> Option<usize> {
        self.page?;
        let read = self.read.get(&rows(shown.need, cx));
        (0..shown.text.len()).find(|row| read.is_none_or(|read| !read.contains(row)))
    }

    fn send(&mut self, shown: &Shown<'_>, given: Given, home: &Home, cx: &Cx) -> Did {
        if let Some(row) = self.unread(shown, cx) {
            self.page = Some((row, cx.width));
            return Did::And(Then::Say("Read these rows first.".into()));
        }
        let need = shown.need;
        let opens = opens(need, &given);
        if opens && self.is_sent(need, true, cx) {
            return Did::Done;
        }
        let version = version(need);
        self.refused.remove(&version);
        self.sent.push(Sent {
            version,
            from: need.from.clone(),
            until: cx.now + HIDE,
            opens,
            awaiting_text_reply: matches!(given, Given::Text(_)),
            field: None,
        });
        if !opens {
            self.stand(self.next(cx), home, cx);
        }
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
                let all = pills(need, &choices(need, true), None, &[], cx).len();
                let fits = 1 + shown.text.len() + all <= usize::from(cx.rows);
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
                    return self.send(shown, Given::One(answers[n].id.clone()), home, cx);
                }
            }
            Choice::Write if !self.writing => self.writing = true,
            Choice::Write | Choice::Send => {
                let ticked = self.ticks(need);
                // It stays until the item is gone, because the daemon may refuse the answer.
                let own = self
                    .written
                    .get(&version(need))
                    .map_or("", Field::text)
                    .trim();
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
                return self.send(shown, given, home, cx);
            }
            Choice::Later => return Did::And(self.put_off(need, home, cx)),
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

    /// The item goes behind all the others.
    fn put_off(&mut self, need: &Need, home: &Home, cx: &Cx) -> Then {
        if self.items(home, cx).len() < 2 {
            return Then::Say("Nothing else needs you.".into());
        }
        self.later.retain(|(id, _)| *id != need.id);
        self.later.push(version(need));
        self.stand(self.next(cx), home, cx);
        let need = need.id.clone();
        Then::Ask(HomeRequest::Later { need })
    }

    /// The choices of an item, and the field for a written answer. `here` is whether the
    /// highlight is on them.
    fn answers(&self, shown: &Shown<'_>, name: &str, here: bool, cx: &Cx) -> Vec<Line> {
        let need = shown.need;
        let text = need.reply == Reply::Text;
        let writes = here && self.writing && shown.choice() == Choice::Write;
        let empty = Field::default();
        let field = self.written.get(&version(need)).unwrap_or(&empty);
        let on = here.then_some(shown.on);
        let mut lines = pills(need, &shown.choices, on, self.ticks(need), cx);
        let takes = shown.choices.contains(&Choice::Write);
        if takes && text && field.is_empty() && cx.room.is_some() {
            hint(&mut lines, need);
            (lines[0].cursor, lines[0].marked) = (writes.then_some(0), writes);
        } else if takes && (text || writes || !field.is_empty()) {
            let cx = Cx {
                rows: WRITTEN,
                focused: writes,
                ..*cx
            };
            let mut field = field.lines(name, HINT, &cx);
            // Several items can have a field, so each tap names its own.
            for line in &mut field {
                let pieces = line.left.iter_mut().filter_map(|piece| match piece {
                    Piece::Text { tap, .. } => tap.as_mut(),
                    Piece::Bar { .. } | Piece::Curve(_) | Piece::Mark(_) => None,
                });
                for tap in line.tap.iter_mut().chain(pieces) {
                    tap.0 = format!("{} {}", tap.0, key(need));
                }
            }
            let blank = thumbs(&cx).then(Line::blank);
            let at = if text { 0 } else { lines.len() };
            lines.splice(at..at, blank.into_iter().chain(field));
        }
        for line in &mut lines {
            line.key = name.into();
            line.indent = indent(cx);
        }
        lines
    }

    /// An item in the queue, with its choices. `here` is whether it has the highlight.
    fn full(&self, shown: &Shown<'_>, here: bool, brief: bool, cx: &Cx) -> Vec<Line> {
        let need = shown.need;
        let mut lines = vec![Line {
            marked: here,
            ..title(need, &need.from, brief, cx)
        }];
        let all = shown.text.len();
        let shows = if shown.cut { all.min(START) } else { all };
        let text = shown.text[..shows].iter().cloned();
        lines.extend(text.map(|text| row(need, text, cx)));
        if shows < all {
            let words = match all - shows {
                1 => "1 more line".into(),
                more => format!("{more} more lines"),
            };
            lines.push(Line {
                more: !shown.choices.contains(&Choice::ShowAll),
                ..row(need, Piece::new(Tone::Dim, words), cx)
            });
        }
        let mut answers = self.answers(shown, &key(need), here, cx);
        if cx.room.is_some() {
            // A tap that isn't about an answer brings the item into the preview.
            for line in &mut answers {
                line.tap.get_or_insert_with(|| item(need));
            }
        }
        lines.extend(answers);
        lines
    }

    /// An item by itself, with all of its request. The loop shows rows with the same key
    /// together, so each page has a key of its own, which ends with the number of its first row.
    /// The last row of the request belongs to the answers.
    fn alone(&self, need: &Need, home: &Home, cx: &Cx) -> Vec<Line> {
        let shown = self.shown(need, home, cx);
        let at = self.reads(&shown, cx).unwrap_or(0);
        let mut lines = vec![Line {
            stick: Stick::Top,
            ..title(need, &need.from, brief([need], cx), cx)
        }];
        let name = rows(need, cx);
        let last = shown.text.len().saturating_sub(1);
        let end = format!("{name}/{last}");
        for (n, text) in shown.text.iter().enumerate() {
            let key = match n == last {
                true => end.clone(),
                false => format!("{name}/{}", n / page(cx) * page(cx)),
            };
            lines.push(Line {
                key,
                marked: cx.focused && n == at,
                tap: None,
                ..row(need, text.clone(), cx)
            });
        }
        let here = cx.focused && at == shown.text.len();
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
        let cx = &under(cx);
        if let Some(at) = self.waiting(home) {
            let mut lines = vec![Line::new(
                "waiting",
                vec![Piece::new(Tone::Title, &self.from)],
            )];
            let empty = Field::default();
            let field = self.written.get(at).unwrap_or(&empty);
            lines.extend(field.lines(
                "waiting",
                HINT,
                &Cx {
                    rows: WRITTEN,
                    ..*cx
                },
            ));
            return lines;
        }
        if let Some((from, field)) = self.finished() {
            let close = |key: &str, piece| Line {
                tap: Some(Tap(CLOSE_FINISHED.into())),
                ..Line::new(key, vec![piece])
            };
            let mut lines = vec![close(FINISHED, Piece::new(Tone::Title, from))];
            for text in wrap(NOTICE, cx.width.into(), 0) {
                lines.push(close(FINISHED, Piece::new(Tone::Dim, text)));
            }
            // The last row tells the person what Esc does.
            lines.last_mut().unwrap().asks = true;
            lines.extend(field.lines(
                FINISHED,
                HINT,
                &Cx {
                    rows: WRITTEN,
                    ..*cx
                },
            ));
            for line in &mut lines {
                line.indent = indent(cx);
            }
            let waiting = self.items(home, cx).len();
            if waiting > 0 {
                let count = Piece::new(Tone::Text, needs_you(waiting, ""));
                lines.extend([Line::blank(), close("rest", count)]);
            }
            return lines;
        }
        let items = self.items(home, cx);
        let current = self.current(&items);
        let Some(need) = items.get(current) else {
            return Vec::new();
        };
        if self.page.is_some() {
            return self.alone(need, home, cx);
        }
        let count = |words: String| Line {
            tap: Some(Tap("rest".into())),
            ..Line::new("rest", vec![Piece::new(Tone::Text, words)])
        };
        let mut lines = Vec::new();
        if !self.open {
            let (first, view) = self.view(&items, home, cx);
            let more = items.len() - view.len();
            let rest = self.rest && more > 0;
            let brief = brief(view.iter().map(|shown| shown.need), cx);
            for (n, shown) in view.iter().enumerate() {
                if n > 0 {
                    lines.push(Line::blank());
                }
                let here = cx.focused && !rest && first + n == current;
                lines.extend(self.full(shown, here, brief, cx));
            }
            if more > 0 {
                let mut count = count(needs_you(more, "more "));
                (count.marked, count.indent) = (cx.focused && rest, indent(cx));
                lines.extend([Line::blank(), count]);
            }
            return lines;
        }
        let mut heading = count(needs_you(items.len(), ""));
        heading.stick = Stick::Top;
        lines.push(heading);
        let brief = brief(items.iter().copied(), cx);
        for (n, need) in items.iter().enumerate() {
            lines.push(Line::blank());
            if n == current {
                let shown = self.shown(need, home, cx);
                lines.extend(self.full(&shown, cx.focused, brief, cx));
                continue;
            }
            let first = need.text.lines().next().unwrap_or_default();
            let mut text = row(need, Piece::new(Tone::Text, first), cx);
            if need.reply == Reply::Pane && session(need).is_some() {
                text.right.push(pill(Choice::Open, need, "Open", false));
            }
            lines.extend([title(need, &need.from, brief, cx), text]);
        }
        lines
    }

    /// What led to a request is in the session that asks.
    fn looks_at(&self, name: &str, home: &Home) -> Vec<String> {
        let need = home.needs.iter().find(|need| has(need, name));
        need.and_then(|need| need.session.clone())
            .into_iter()
            .collect()
    }

    fn preview(&self, name: &str, home: &Home, cx: &Cx) -> Vec<Line> {
        let mut items = self.items(home, cx).into_iter();
        let Some(need) = items.find(|need| has(need, name)) else {
            return Vec::new();
        };
        let cx = beside(cx.width, cx.rows, cx);
        let (mut lines, before, fits) = whole(need, home, &cx);
        // The answers come after the last word of the request, and both are in view together.
        // Otherwise the person reads it in the queue, page by page.
        let mut choices = choices(need, fits);
        choices.retain(|choice| *choice != Choice::ShowAll);
        let mut answers = pills(need, &choices, None, self.ticks(need), &cx);
        if need.reply == Reply::Text && choices.contains(&Choice::Write) {
            hint(&mut answers, need);
        }
        for line in &mut answers {
            line.indent = INDENT;
        }
        lines.extend(answers);
        let left = usize::from(cx.rows).saturating_sub(lines.len() + 1);
        let recent = need.session.as_ref().and_then(|id| home.recent(id));
        let more = recent.is_some_and(|recent| recent.more);
        let record = tiles::record(&before, cx.width + INDENT, left, more);
        if !record.is_empty() {
            lines.push(Line::blank());
            lines.extend(record);
        }
        for line in &mut lines {
            line.key = key(need);
        }
        lines
    }

    fn key(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        let cx = &under(cx);
        if let Some(field) = self.waiting_field(home) {
            if key == Key::plain(Code::Esc) {
                return Did::Pass;
            }
            field.key(
                key,
                &Cx {
                    rows: WRITTEN,
                    ..*cx
                },
            );
            return Did::Done;
        }
        if let Some(field) = self.finished_field() {
            if key == Key::plain(Code::Esc) {
                self.finished.pop_front();
                if self.finished.is_empty() {
                    self.stand(self.next(cx), home, cx);
                    // Esc from the prompt leaves the cursor there.
                    self.writing &= cx.focused;
                }
            } else {
                field.key(
                    key,
                    &Cx {
                        rows: WRITTEN,
                        ..*cx
                    },
                );
            }
            return Did::Done;
        }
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
        let reach = self.reach(&items, home, cx);
        self.rest &= reach.len() < items.len();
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
        let shown = self.shown(need, home, cx);
        let chooses = self.can_choose(&shown, cx);
        if chooses && shown.choice() == Choice::Write {
            // Someone who moved to "Other…" and types means the answer.
            let starts = need.reply != Reply::Text && key.letter().is_some();
            if self.writing || starts {
                let field = self.written.entry(version(need)).or_default();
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
        if let Code::Char('l' | 'L') = key.code {
            let then = self.put_off(need, home, cx);
            // The next letter can be part of the same word, so it can't go into a field.
            self.writing = false;
            return Did::Letter(Some(then));
        }
        let last = shown.choices.len() - 1;
        let to = |on| (Some(on), false);
        match (key.code, self.reads(&shown, cx)) {
            // The loop holds back Enter alone while an item is new, so no other key may do this.
            (Code::Enter, _) if chooses && !key.shift => return self.act(&shown, home, cx),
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
            (Code::Up, None) if (self.open || cx.room.is_some()) && index > 0 => {
                self.stand(index - 1, home, cx);
            }
            (Code::Down, None) if index + 1 < reach.end => self.stand(index + 1, home, cx),
            (Code::Down, None) if reach.len() < items.len() => self.rest = true,
            _ => return Did::Pass,
        }
        Did::Done
    }

    fn take_back(&mut self, asked: Option<&HomeRequest>, _home: &Home, _cx: &Cx) {
        if let Some(HomeRequest::Later { need }) = asked {
            self.later.retain(|(id, _)| id != need);
        }
    }

    fn tap(&mut self, tap: &Tap, home: &Home, cx: &Cx) -> Did {
        if self.finished().is_some() {
            if tap.0 == CLOSE_FINISHED {
                return self.key(Key::plain(Code::Esc), home, cx);
            }
            return Did::Done;
        }
        let cx = &under(cx);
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
            let shown = self.shown(need, home, cx);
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
        let drawn = Cx {
            rows: WRITTEN,
            ..under(cx)
        };
        if let Some(field) = self.waiting_field(home) {
            field.tap(tap, cell, &drawn);
            return Did::Done;
        }
        if let Some(field) = self.finished_field() {
            if field.tap(tap, cell, &drawn) {
                return Did::Done;
            }
            return self.tap(tap, home, cx);
        }
        for (index, need) in self.items(home, cx).into_iter().enumerate() {
            let own = format!(" {}", key(need));
            let Some(place) = tap.0.strip_suffix(&own) else {
                continue;
            };
            let field = self.written.entry(version(need)).or_default();
            if field.tap(&Tap(place.into()), cell, &drawn) {
                if !self.is_at(need) {
                    self.stand(index, home, cx);
                }
                let choices = self.shown(need, home, &under(cx)).choices;
                self.on = choices.iter().position(|c| *c == Choice::Write);
                (self.writing, self.rest) = (true, false);
                return Did::Done;
            }
        }
        self.tap(tap, home, cx)
    }

    fn paste(&mut self, text: &str, home: &Home, cx: &Cx) -> Did {
        if let Some(field) = self.waiting_field(home) {
            field.paste(text);
            return Did::Done;
        }
        if let Some(field) = self.finished_field() {
            field.paste(text);
            return Did::Done;
        }
        let cx = &under(cx);
        let items = self.items(home, cx);
        let Some(need) = items.get(self.current(&items)) else {
            return Did::Pass;
        };
        let shown = self.shown(need, home, cx);
        let on = shown.choice() == Choice::Write && self.can_choose(&shown, cx);
        let takes = self.writing || need.reply != Reply::Text;
        if self.rest || !on || !takes {
            return Did::Pass;
        }
        self.writing = true;
        self.written.entry(version(need)).or_default().paste(text);
        Did::Done
    }

    fn enter(&mut self, from: From, home: &Home, cx: &Cx) {
        if self.finished().is_some() {
            return;
        }
        let cx = &under(cx);
        self.stand(0, home, cx);
        if from == From::Below {
            let items = self.items(home, cx);
            let reach = self.reach(&items, home, cx);
            self.stand(reach.end.saturating_sub(1), home, cx);
            self.rest = reach.len() < items.len();
        }
    }

    fn leave(&mut self) {
        (self.at, self.index, self.on, self.page) = (None, 0, None, None);
        (self.rest, self.writing) = (false, false);
    }

    fn open(&self) -> bool {
        self.open || self.page.is_some() || self.finished().is_some()
    }

    fn was_in_view(&mut self, key: &str, nth: usize) {
        if let Some((rows, first)) = key.rsplit_once('/')
            && let Ok(first) = first.parse::<usize>()
        {
            let read = self.read.entry(rows.to_owned()).or_default();
            read.insert(first + nth);
        }
    }

    fn changed(&mut self, home: &Home, cx: &Cx) {
        let needs = &home.needs;
        self.later.retain(|v| needs.iter().any(|n| is(n, v)));
        self.ticked.retain(|v, _| needs.iter().any(|n| is(n, v)));
        let is_of = |need: &Need, rows: &str| {
            let width = rows.strip_prefix(&key(need));
            width.is_some_and(|width| width.starts_with(' '))
        };
        self.read
            .retain(|rows, _| needs.iter().any(|n| is_of(n, rows)));
        let cx = &under(cx);
        let items = self.items(home, cx);
        let selected = self
            .at
            .as_ref()
            .and_then(|(id, _)| items.iter().position(|need| need.id == *id));
        // A replacement can keep the ID and still offer a field of its own.
        let same = selected.filter(|&index| self.is_at(items[index]));
        if self.writing
            && !self.rest
            && let Some(at) = &self.at
            && !same.is_some_and(|i| choices(items[i], true).contains(&Choice::Write))
        {
            self.writing = false;
            let field = self.written.remove(at).unwrap_or_default();
            self.finished
                .push_front((std::mem::take(&mut self.from), field));
        }
        self.sent.retain_mut(|sent| {
            if needs.iter().any(|n| is(n, &sent.version)) {
                return true;
            }
            if sent.awaiting_text_reply && sent.field.is_none() {
                sent.field = self.written.remove(&sent.version);
            }
            sent.field.is_some()
        });
        self.refused.retain(|v, from| {
            if needs.iter().any(|n| is(n, v)) {
                return true;
            }
            if let Some(field) = self.written.remove(v)
                && !field.is_empty()
            {
                self.finished.push_back((std::mem::take(from), field));
            }
            false
        });
        self.written.retain(|v, _| needs.iter().any(|n| is(n, v)));
        if self.finished().is_some() {
            return;
        }
        self.rest &= self.reach(&items, home, cx).len() < items.len();
        if let Some(index) = same {
            self.index = index;
            self.from.clone_from(&items[index].from);
        } else if self.at.is_some() {
            self.stand(selected.unwrap_or_else(|| self.next(cx)), home, cx);
            // What the person types was not meant for this item.
            self.writing = false;
        } else {
            self.open &= !items.is_empty();
        }
    }

    /// An answered item comes back when the daemon has kept it until then.
    fn changes_at(&self, now: Secs) -> Option<Secs> {
        let back = self.sent.iter().map(|sent| sent.until);
        back.filter(|at| *at > now).min()
    }

    fn reply_to(&mut self, to: &HomeRequest, reply: HomeReply, home: &Home, _cx: &Cx) -> Did {
        let sent = match to {
            HomeRequest::Answer { need, seen, given } => self.sent.iter().position(|sent| {
                (&sent.version.0, &sent.version.1) == (need, seen)
                    && sent.awaiting_text_reply == matches!(given, Given::Text(_))
            }),
            _ => None,
        };
        let HomeReply::Refused { why, say } = reply else {
            if let Some(index) = sent {
                if self.sent[index].opens {
                    self.sent.remove(index);
                    return Did::And(Then::Say(GOES_ON.into()));
                }
                if self.sent[index].field.is_some() {
                    self.sent.remove(index);
                } else {
                    self.sent[index].awaiting_text_reply = false;
                }
            }
            return Did::Done;
        };
        // A refusal belongs to the version we sent, even if its ID has been reused.
        let say = if let Some(index) = sent {
            let sent = self.sent.remove(index);
            let message = format!("{}: {say}", sent.from);
            if sent.awaiting_text_reply {
                let ended = matches!(why, Refusal::Gone | Refusal::Changed);
                // A field already taken out of the list stays with the old question.
                if !ended && sent.field.is_none() && home.needs.iter().any(|n| is(n, &sent.version))
                {
                    self.refused.insert(sent.version, sent.from);
                } else if let Some(field) =
                    sent.field.or_else(|| self.written.remove(&sent.version))
                {
                    if self.at.as_ref() == Some(&sent.version) {
                        self.writing = false;
                    }
                    self.finished.push_back((sent.from, field));
                }
            }
            message
        } else if let HomeRequest::Later { need } = to {
            self.later.retain(|(id, _)| id != need);
            match home.needs.iter().find(|n| n.id == *need) {
                Some(n) => format!("{}: {say}", n.from),
                None => say,
            }
        } else {
            say
        };
        Did::And(Then::Say(say))
    }

    /// Keep the field and its title. The body of a request can contain a secret.
    fn save(&self) -> Value {
        let written = self.written.iter().filter(|(_, field)| !field.is_empty());
        let written: Value = written
            .map(|((id, seen), field)| (id.clone(), serde_json::json!([seen, field.save()])))
            .collect();
        let place = self
            .at
            .as_ref()
            .filter(|_| !self.rest && self.finished().is_none())
            .map(|at| Place {
                version: at.clone(),
                from: self.from.clone(),
                on: self.on,
                page: self.page,
                writing: self.writing,
                open: self.open,
            });
        if place.is_none() && self.finished.is_empty() && self.ticked.is_empty() {
            return written;
        }
        let finished: Vec<_> = self
            .finished
            .iter()
            .map(|(title, field)| (title, field.save()))
            .collect();
        let ticked: Vec<_> = self.ticked.iter().collect();
        serde_json::json!({ "written": written, "place": place, "finished": finished, "ticked": ticked })
    }

    fn restore(&mut self, mut saved: Value) {
        // Older screens saved just the map of drafts, with a pair for each ID.
        if saved["written"].is_object() {
            if let Ok(place) = serde_json::from_value::<Place>(saved["place"].take()) {
                self.at = Some(place.version);
                self.from = place.from;
                self.on = place.on;
                self.page = place.page;
                self.writing = place.writing;
                self.open = place.open;
            }
            if let Ok(fields) =
                serde_json::from_value::<Vec<(String, Value)>>(saved["finished"].take())
            {
                for (title, saved) in fields {
                    let mut field = Field::default();
                    field.restore(saved);
                    self.finished.push_back((title, field));
                }
            }
            if let Ok(ticked) = serde_json::from_value::<Vec<_>>(saved["ticked"].take()) {
                for (version, picks) in ticked {
                    self.ticked.insert(version, picks);
                }
            }
            saved = saved["written"].take();
        }
        let Value::Object(saved) = saved else {
            return;
        };
        for (id, value) in saved {
            // Older saves have only the ID. We cannot tell which question they answered.
            if let Ok((seen, field)) = serde_json::from_value::<(String, Value)>(value) {
                self.written.entry((id, seen)).or_default().restore(field);
            }
        }
    }
}

#[cfg(test)]
#[path = "queue_tests.rs"]
mod tests;
