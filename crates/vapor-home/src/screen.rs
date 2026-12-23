// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the screen shows, and what each key, tap, and daemon event does to it.
//!
//! It never waits, writes, or reads a clock. The loop in `run.rs` tells it the time, carries
//! out its [`Effect`]s, and draws its [`Frame`]s.

use crate::keys::Input;
use crate::layout::{self, Cut, Frame, Margins, Region, Scroll, Stack};
use crate::link::FromDaemon;
use crate::run::Exit;
use crate::saved::{Saved, SavedLook};
use crate::targets::{self, HOLD, Hit, Targets};
use crate::view::{
    CHOICE, Code, Cx, Did, From, Key, Line, Part, Piece, Then, Tone, Which, cut, wrap,
};
use crate::{first_run, missions, prompt, queue, sessions, usage};
use std::collections::{HashMap, VecDeque};
use vapor_proto::home::{Home, HomeEvent, HomeReply, HomeRequest, Need, Outlook, Secs};

/// The parts from top to bottom. Each stands at the number of its [`Which`].
pub type Parts = [Box<dyn Part>; 6];

const NAMES: [&str; 6] = [
    "prompt",
    "queue",
    "sessions",
    "missions",
    "first_run",
    "usage",
];
const ALL: [Which; 6] = [
    Which::Prompt,
    Which::Queue,
    Which::Sessions,
    Which::Missions,
    Which::Setup,
    Which::Usage,
];
/// Words that a reply brought stay this long, also while the person types on.
const READ: u64 = 1_000;

/// The parts that ship.
pub fn parts() -> Parts {
    [
        Box::<prompt::Prompt>::default(),
        Box::<queue::Queue>::default(),
        Box::<sessions::Sessions>::default(),
        Box::<missions::Missions>::default(),
        Box::<first_run::FirstRun>::default(),
        Box::<usage::Usage>::default(),
    ]
}

/// What the loop has to do outside the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Send this request. The reply carries the number.
    Ask(u64, HomeRequest),
    /// Open this text in the person's editor for this part.
    Edit(Which, String),
    /// A change of the daemon's state went missing, so the feed has to start again.
    Reopen,
    /// Something started from the prompt.
    Started,
    End(Exit),
}

/// A daemon that restarts is back before this, and then nothing has to move.
const PATIENCE: u64 = 3_000;

/// Why the daemon doesn't answer.
#[derive(Debug)]
struct Away {
    words: String,
    stuck: bool,
    /// When to say so. Nothing once the words are on screen.
    say_at: Option<u64>,
}

/// A part, and the key of the lines that belong to one of its items.
type Item = (Which, String);

/// The column beside the list. It shows more about one item.
#[derive(Debug, Default)]
struct Side {
    /// Its first cell. There is none while the pane has a single column.
    from: Option<u16>,
    /// The item that the pointer came to last. A key forgets it.
    pointed: Option<Item>,
    shown: Option<Item>,
    scroll: Scroll,
}

/// Words in the place of the choice line.
#[derive(Debug)]
struct Said {
    words: String,
    /// The next key takes them away, but not before this time.
    until: u64,
}

pub struct Screen {
    parts: Parts,
    home: Home,
    /// `home` came from the daemon or from the last run. Before that, only setup knows
    /// anything.
    known: bool,
    focus: Which,
    /// The part that had the screen in the last frame.
    open: Option<Which>,
    /// The Rex block that shows this screen.
    block: Option<String>,
    cols: u16,
    rows: u16,
    now: Secs,
    utc_offset: i32,
    ms: u64,

    said: Option<Said>,
    away: Option<Away>,
    /// Ctrl+C was the last key, on an empty prompt.
    quitting: bool,
    /// The person has done something, so the highlight stays where it is.
    touched: bool,
    /// When Enter or a tap was the last thing the person did.
    pressed: Option<u64>,
    /// The last tap, for a second one on the same spot.
    tapped: Option<(u64, Hit)>,
    /// Until then, events of the daemon wait here.
    still_until: u64,
    held: VecDeque<FromDaemon>,
    /// A change went missing. Later ones don't fit until the feed starts again.
    missed: bool,
    asked: HashMap<u64, Asked>,
    asked_so_far: u64,
    effects: Vec<Effect>,

    scroll: Scroll,
    side: Side,
    /// Rows of text that the prompt may show, and rows that the parts under it have.
    prompt_rows: u16,
    room: u16,
    frame: Frame,
    targets: Targets,
    /// Something changed since the last frame, and whether the daemon was the cause.
    stale: bool,
    by_daemon: bool,
}

#[derive(Debug)]
struct Asked {
    part: Which,
    request: HomeRequest,
}

impl Screen {
    pub fn new(mut parts: Parts, saved: Option<Saved>, block: Option<String>) -> Self {
        let mut home = None;
        let mut resume = None;
        if let Some(saved) = saved {
            home = saved.home;
            for (name, value) in saved.parts {
                if let Some(i) = NAMES.iter().position(|n| *n == name) {
                    if i == Which::Prompt as usize {
                        resume = prompt::resume(&value);
                    }
                    parts[i].restore(value);
                }
            }
        }
        let mut screen = Self {
            parts,
            known: home.is_some(),
            home: home.unwrap_or_else(Home::empty),
            focus: Which::Prompt,
            open: None,
            block,
            cols: 80,
            rows: 24,
            now: 0,
            utc_offset: 0,
            ms: 0,
            said: None,
            away: None,
            quitting: false,
            touched: false,
            pressed: None,
            tapped: None,
            still_until: 0,
            held: VecDeque::new(),
            missed: false,
            asked: HashMap::new(),
            asked_so_far: 0,
            effects: Vec::new(),
            scroll: Scroll::default(),
            side: Side::default(),
            prompt_rows: 1,
            room: 1,
            frame: Frame::empty(80),
            targets: Targets::default(),
            stale: true,
            by_daemon: false,
        };
        if let Some(request) = resume {
            screen.ask(Which::Prompt, request);
        }
        screen
    }

    /// The time on the wall. The parts count in seconds with it, so the loop tells it before
    /// anything else.
    pub fn clock(&mut self, now: Secs, utc_offset: i32) {
        if (now, utc_offset) != (self.now, self.utc_offset) {
            (self.now, self.utc_offset) = (now, utc_offset);
            (self.by_daemon, self.stale) = (true, true);
        }
    }

    /// In how many seconds the rows change by themselves: at the next full minute, or before
    /// that when a part says so.
    pub fn changes_in(&self) -> Secs {
        let parts = self.parts.iter();
        let next = parts.filter_map(|part| part.changes_at(self.now));
        let next = next.filter_map(|at| at.checked_sub(self.now).filter(|wait| *wait > 0));
        next.fold(60 - self.now % 60, Secs::min)
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        // Text has other rows on another width, so the place where the person read is gone.
        self.scroll.free &= cols == self.cols;
        (self.cols, self.rows) = (cols, rows);
        self.stale = true;
    }

    /// When something that waits may change the screen. Nothing does while the person types.
    pub fn wake_at(&self) -> Option<u64> {
        if !self.effects.is_empty() {
            return Some(0);
        }
        let held = self.held.front().map(|_| 0);
        let away = self.away.as_ref().and_then(|away| away.say_at);
        Some(held.or(away)?.max(self.still_until))
    }

    pub fn effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    pub fn save(&self, look: Option<SavedLook>) -> Saved {
        let parts = NAMES
            .iter()
            .zip(&self.parts)
            .map(|(name, part)| ((*name).to_owned(), part.save()))
            .filter(|(_, value)| !value.is_null())
            .collect();
        Saved::new(self.known.then(|| self.home.clone()), parts, look)
    }

    // ---- The parts ----

    /// No login is set up, so there is nothing to choose and no usage to show.
    fn first_run(&self) -> bool {
        self.home.usage.outlook == Outlook::NotSetUp
            && (self.known || !self.lines(Which::Setup).is_empty())
    }

    /// The column with the prompt and the lists.
    fn margins(&self) -> Margins {
        Margins::of(self.side.from.unwrap_or(self.cols))
    }

    fn cx(&self, which: Which) -> Cx {
        Cx {
            width: self.margins().width,
            rows: match which {
                Which::Prompt => self.prompt_rows,
                _ => self.room,
            },
            room: None,
            tiles: false,
            beside: None,
            focused: self.focus == which,
            now: self.now,
            utc_offset: self.utc_offset,
        }
    }

    fn lines(&self, which: Which) -> Vec<Line> {
        let hidden = match which {
            Which::Prompt | Which::Setup => false,
            Which::Usage if self.home.usage.outlook == Outlook::NotSetUp => true,
            _ => !self.known,
        };
        if hidden {
            return Vec::new();
        }
        self.parts[which as usize].lines(&self.home, &self.cx(which))
    }

    /// The part that has the screen under the prompt. Of two open ones, that is the one with
    /// the highlight, or else the one that had it before.
    fn open_part(&self) -> Option<Which> {
        [Some(self.focus), self.open]
            .into_iter()
            .flatten()
            .chain(ALL)
            .find(|w| *w != Which::Prompt && self.known && self.parts[*w as usize].open())
    }

    // ---- The frame ----

    /// Lays out what is on screen. Taps and Enter are judged by the newest frame.
    pub fn frame(&mut self) -> &Frame {
        if !std::mem::take(&mut self.stale) {
            return &self.frame;
        }
        let open = self.open_part();
        if open != self.open {
            self.open = open;
            self.scroll = Scroll::default();
        }
        let narrow = self.cx(Which::Prompt).narrow();
        let rows = usize::from(self.rows);

        self.prompt_rows = if open.is_some() {
            1
        } else {
            (self.rows / 3).max(1)
        };
        let mut head = self.lines(Which::Prompt);
        // A tall board takes rows from a long prompt.
        let over = (head.len() + 1).saturating_sub(rows);
        if over > 0 && self.prompt_rows > 1 {
            let over = u16::try_from(over).unwrap_or(u16::MAX);
            self.prompt_rows = self.prompt_rows.saturating_sub(over).max(1);
            head = self.lines(Which::Prompt);
        }
        let choice = head.iter().position(|l| l.key == CHOICE);
        let board = choice.map_or_else(Vec::new, |at| head.split_off(at + 1));
        let has_board = !board.iter().all(layout::is_blank);
        let open = open.filter(|_| !has_board);
        if open.is_some() || self.first_run() {
            head.retain(|l| !layout::is_blank(l));
            if narrow || self.first_run() {
                head.retain(|l| l.key != CHOICE);
            }
        }
        let width = usize::from(self.cx(Which::Prompt).width);
        // A provider's error can be any length.
        let most = (rows / 3).max(3);
        if let Some(said) = &self.said {
            speak(&mut head, few(&said.words, width, most));
        }
        // Before the daemon ever ran, setup says what to do about it.
        let setup = !self.known && !self.lines(Which::Setup).is_empty();
        let away = self.away.as_ref().filter(|_| !setup);
        if let Some(away) = away.filter(|away| away.say_at.is_none()) {
            let tone = if away.stuck { Tone::Low } else { Tone::Dim };
            let line = |row| Line::new("offline", vec![Piece::new(tone, row)]);
            head.extend(few(&away.words, width, most).into_iter().map(line));
        }

        let used = 2 + head.len();
        self.room = u16::try_from(rows.saturating_sub(used)).unwrap_or(1).max(1);
        let parts = ALL[1..]
            .iter()
            .filter(|w| self.open.is_none_or(|o| o == **w))
            .map(|w| (*w, self.lines(*w)))
            .collect();
        let stack = Stack {
            head,
            board: if has_board { board } else { Vec::new() },
            parts,
            open: open.is_some(),
        };
        self.frame = stack.place_in(self.margins(), self.rows, &mut self.scroll);
        self.beside();
        self.targets.note(&self.frame, self.ms, self.by_daemon);
        self.by_daemon = false;
        &self.frame
    }

    /// Adds the column that shows more about the item under the pointer, or else about the
    /// one with the highlight.
    fn beside(&mut self) {
        let Some(from) = self.side.from else {
            return;
        };
        let margins = Margins::at(from, self.cols.saturating_sub(from));
        let items = [self.side.pointed.clone(), self.highlighted()];
        let items = items.into_iter().flatten();
        let mut found = items.map(|item| (self.preview(&item), item));
        let (lines, item) = found.find(|(lines, _)| !lines.is_empty()).unzip();
        if item != self.side.shown {
            self.side.scroll = Scroll::default();
        }
        let which = item.as_ref().map_or(Which::Prompt, |item| item.0);
        self.side.shown = item;
        // Enter does something else than usual for a moment, so a row says what.
        let hidden = self.hidden_request();
        let rows = self.rows - hidden.as_ref().map_or(0, |_| self.rows.min(2));
        let (lines, scroll) = (lines.unwrap_or_default(), &mut self.side.scroll);
        self.frame.beside(margins, rows, which, lines, scroll);
        if let Some(title) = hidden {
            let words = Piece::new(Tone::Dim, format!("Enter: show {title}"));
            let last = self.rows.saturating_sub(1);
            self.frame.foot(margins, last, Line::new("", vec![words]));
        }
    }

    fn highlighted(&self) -> Option<Item> {
        let row = &self.frame.rows[self.frame.target()?];
        Some((row.which, row.key.clone()))
    }

    /// The title of the highlighted request, while the pointer has brought something else into
    /// the preview. Someone who reads that must not answer the request with Enter.
    fn hidden_request(&self) -> Option<String> {
        let shown = self.side.shown.as_ref();
        let shown = shown.filter(|_| self.side.pointed.is_some())?;
        let item = self.highlighted().filter(|item| item != shown)?;
        let (which, key) = (item.0, item.1.as_str());
        let mut rows = self.frame.rows.iter();
        rows.find(|row| row.asks && row.item() == (Region::Main, which, key))?;
        // A long request has a key for each of its pages, which starts with its own.
        let of = |need: &&Need| {
            let rest = key.strip_prefix(need.id.as_str());
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
        };
        let need = self.home.needs.iter().find(of);
        Some(need.map_or_else(|| "the request".into(), |need| need.from.clone()))
    }

    /// More about this item. Not every item has more.
    fn preview(&self, (which, key): &Item) -> Vec<Line> {
        let Some(from) = self.side.from.filter(|_| !key.is_empty()) else {
            return Vec::new();
        };
        let cx = Cx {
            width: Margins::at(from, self.cols.saturating_sub(from)).width,
            rows: self.rows.saturating_sub(1),
            focused: false,
            ..self.cx(*which)
        };
        self.parts[*which as usize].preview(key, &self.home, &cx)
    }

    // ---- What the person does ----

    pub fn input(&mut self, input: Input, ms: u64) {
        self.ms = ms;
        // Keys that arrive together each act on what the one before them did.
        self.frame();
        self.stale = !matches!(input, Input::Point { .. });
        match input {
            Input::Key(key) => self.key(key),
            Input::Paste(text) => self.paste(&text),
            Input::Tap { col, row } => self.tap(col, row),
            Input::Point { col, row } => self.point(col, row),
            Input::Wheel { by, col } => {
                self.still_until = ms + HOLD;
                let scroll = match self.side.from {
                    Some(from) if col >= from => &mut self.side.scroll,
                    _ => &mut self.scroll,
                };
                scroll.free = true;
                scroll.offset = scroll.offset.saturating_add_signed(isize::from(by));
            }
            // What the terminal says about itself is for the painter.
            Input::Ink(_) | Input::Paper(_) | Input::NewColors | Input::Pictures => {}
        }
    }

    /// The pointer came to this cell. Only the preview follows it. The highlight and the text
    /// cursor stay where they are, because Enter can approve a command.
    fn point(&mut self, col: u16, row: u16) {
        let Some(at) = self.frame.at(col, row) else {
            return;
        };
        let row = &self.frame.rows[at];
        let item = (row.which, row.key.clone());
        let new = row.region == Region::Main && self.side.pointed.as_ref() != Some(&item);
        // On the way from one item to the next, the preview stays.
        if new && !self.preview(&item).is_empty() {
            self.side.pointed = Some(item);
            self.stale = true;
        }
    }

    fn key(&mut self, key: Key) {
        let hidden = self.hidden_request().is_some();
        self.side.pointed = None;
        let enter = key == Key::plain(Code::Enter);
        let again = self.pressed.is_some_and(|at| self.ms < at + HOLD);
        self.pressed = enter.then_some(self.ms);
        self.still_until = self.ms + HOLD;
        self.touched = true;
        let free = std::mem::take(&mut self.scroll.free);
        if enter && (again || hidden || !self.can_enter(free)) {
            return;
        }
        self.hush();
        let quitting = std::mem::take(&mut self.quitting);
        let ctrl = |c| key.ctrl && !key.alt && key.code == Code::Char(c);
        let which = if ctrl('c') {
            Which::Prompt
        } else if ctrl('f') {
            Which::Sessions
        } else {
            self.focus
        };
        let did = self.offer(which, key);
        if did != Did::Pass {
            self.move_to(which);
            self.done(which, did);
            return;
        }
        match key.code {
            _ if ctrl('c') && quitting => self.effects.push(Effect::End(Exit::Quit)),
            _ if ctrl('c') => {
                self.quitting = true;
                self.say("Press Ctrl+C again to quit.".into(), 0);
            }
            Code::Up | Code::Down if key == Key::plain(key.code) => {
                self.step(key.code == Code::Down);
            }
            Code::Esc if self.focus != Which::Prompt => self.move_to(Which::Prompt),
            // The prompt has nothing to close, but a list under it does.
            Code::Esc => {
                if let Some(open) = self.open_part() {
                    let did = self.offer(open, key);
                    self.done(open, did);
                }
            }
            Code::Char(_) | Code::Tab | Code::Backspace | Code::Delete
                if self.focus != Which::Prompt && which == self.focus =>
            {
                self.move_to(Which::Prompt);
                let did = self.offer(Which::Prompt, key);
                self.done(Which::Prompt, did);
            }
            _ => {}
        }
    }

    /// The item with the highlight is in view and hasn't come or changed by itself a moment
    /// ago. The wheel may have left a part of it behind an edge.
    fn can_enter(&self, scrolled: bool) -> bool {
        let target = self.frame.target().map(|i| self.frame.rows[i].cut);
        self.focus == Which::Prompt
            || target.is_some_and(|cut| !scrolled || cut == Cut::default())
                && self.targets.steady(self.ms)
    }

    fn offer(&mut self, which: Which, key: Key) -> Did {
        if !(self.known || matches!(which, Which::Prompt | Which::Setup)) {
            return Did::Pass;
        }
        let cx = self.cx(which);
        self.parts[which as usize].key(key, &self.home, &cx)
    }

    fn paste(&mut self, text: &str) {
        self.still_until = self.ms + HOLD;
        self.touched = true;
        self.pressed = None;
        self.quitting = false;
        self.scroll.free = false;
        self.side.pointed = None;
        self.hush();
        let mut cx = self.cx(self.focus);
        let mut did = self.parts[self.focus as usize].paste(text, &self.home, &cx);
        if did == Did::Pass && self.focus != Which::Prompt {
            self.move_to(Which::Prompt);
            cx = self.cx(Which::Prompt);
            did = self.parts[Which::Prompt as usize].paste(text, &self.home, &cx);
        }
        self.done(self.focus, did);
    }

    fn tap(&mut self, col: u16, row: u16) {
        self.still_until = self.ms + HOLD;
        self.touched = true;
        self.pressed = Some(self.ms);
        self.quitting = false;
        let Some(hit) = targets::hit(&self.frame, col, row) else {
            return;
        };
        let again = self
            .tapped
            .replace((self.ms, hit.clone()))
            .is_some_and(|(at, last)| {
                self.ms < at + HOLD
                    && (last.which, last.row, last.tap) == (hit.which, hit.row, hit.tap.clone())
            });
        // Typing and the board never wait. Elsewhere a double tap is one tap, and a row that
        // has just moved under the finger is not what the person aimed at.
        if hit.which != Which::Prompt && (again || !self.targets.settled(hit.row, self.ms)) {
            return;
        }
        let row = &self.frame.rows[hit.row];
        let (region, above) = (row.region, row.cut.above);
        let scroll = match region {
            Region::Main => &mut self.scroll,
            Region::Side => &mut self.side.scroll,
        };
        // The rows stay where the finger found them.
        scroll.free = true;
        if let Some(offset) = above.filter(|_| hit.which != Which::Prompt) {
            // The tap may be about words that are out of view. They come into view first.
            scroll.offset = offset;
            return;
        }
        if region == Region::Main {
            // A finger doesn't point before it taps.
            self.side.pointed = None;
        }
        self.hush();
        self.move_to(hit.which);
        let cx = self.cx(hit.which);
        let did = self.parts[hit.which as usize].tap_at(&hit.tap, hit.cell, &self.home, &cx);
        self.done(hit.which, did);
    }

    /// The person's editor closed. Without text, nothing was saved, and `words` say why.
    pub fn edited(&mut self, part: Which, text: Result<String, String>) {
        self.stale = true;
        match text {
            Ok(text) => {
                let cx = self.cx(part);
                let did = self.parts[part as usize].edited(text, &self.home, &cx);
                self.done(part, did);
            }
            Err(words) => self.say(words, 0),
        }
    }

    // ---- What the daemon does ----

    pub fn daemon(&mut self, from: FromDaemon, ms: u64) {
        self.ms = ms;
        match from {
            FromDaemon::Reply(number, reply) => self.reply(number, reply),
            other => {
                self.held.push_back(other);
                self.settle(ms);
            }
        }
    }

    /// Takes in what waited, once the screen has been still for a moment.
    pub fn settle(&mut self, ms: u64) {
        self.ms = ms;
        if ms < self.still_until {
            return;
        }
        while let Some(event) = self.held.pop_front() {
            (self.by_daemon, self.stale) = (true, true);
            match event {
                FromDaemon::Offline { words, stuck } => {
                    let waits = match self.away.take() {
                        Some(away) => away.say_at,
                        None => Some(ms + PATIENCE),
                    };
                    let say_at = waits.filter(|_| !stuck);
                    self.away = Some(Away {
                        words,
                        stuck,
                        say_at,
                    });
                }
                FromDaemon::Restart => self.effects.push(Effect::End(Exit::Restart)),
                FromDaemon::Event(event) => {
                    self.away = None;
                    self.change(event);
                }
                FromDaemon::Reply(number, reply) => self.reply(number, reply),
            }
        }
        if let Some(away) = &mut self.away
            && away.say_at.take_if(|at| ms >= *at).is_some()
        {
            (self.by_daemon, self.stale) = (true, true);
        }
    }

    /// Setup found out something about this computer.
    pub fn learned(&mut self, ms: u64) {
        self.ms = ms;
        (self.by_daemon, self.stale) = (true, true);
        self.welcome();
    }

    /// Someone new starts with the button that adds a harness.
    fn welcome(&mut self) {
        if !self.touched && self.first_run() {
            self.move_to(Which::Setup);
        }
        self.keep_focus();
    }

    fn change(&mut self, event: HomeEvent) {
        let new = self.first_run();
        match event {
            HomeEvent::All(home) => {
                self.home = *home;
                self.known = true;
                self.missed = false;
            }
            HomeEvent::Change(_) if self.missed => return,
            HomeEvent::Change(change) => {
                if self.home.apply(*change).is_err() {
                    self.missed = true;
                    self.effects.push(Effect::Reopen);
                    return;
                }
            }
        }
        for which in ALL {
            let cx = self.cx(which);
            self.parts[which as usize].changed(&self.home, &cx);
        }
        if new && !self.first_run() && self.focus == Which::Setup {
            // The first login is there. The prompt is the next step.
            self.move_to(Which::Prompt);
        }
        self.welcome();
    }

    fn reply(&mut self, number: u64, reply: HomeReply) {
        let Some(Asked { part, request }) = self.asked.remove(&number) else {
            return;
        };
        (self.by_daemon, self.stale) = (true, true);
        let cx = self.cx(part);
        let did = self.parts[part as usize].reply_to(&request, reply, &self.home, &cx);
        if let Did::And(Then::Say(words)) = did {
            self.say(words, self.ms + READ);
            self.keep_focus();
        } else {
            self.done(part, did);
        }
    }

    // ---- What follows ----

    fn done(&mut self, part: Which, did: Did) {
        match did {
            Did::Pass | Did::Done => {}
            Did::And(Then::Ask(request)) => self.ask(part, request),
            Did::And(Then::Focus(which)) => self.move_to(which),
            Did::And(Then::Say(words)) => self.say(words, 0),
            Did::And(Then::Edit(text)) => self.effects.push(Effect::Edit(part, text)),
            Did::And(Then::Quit) => self.effects.push(Effect::End(Exit::Quit)),
        }
        self.keep_focus();
    }

    fn ask(&mut self, part: Which, mut request: HomeRequest) {
        if let HomeRequest::Open { from, .. } = &mut request {
            *from = from.take().or_else(|| self.block.clone());
        }
        let find = |r: &HomeRequest| matches!(r, HomeRequest::FindClosed { .. });
        if find(&request) {
            // Only the newest search still matters.
            self.asked
                .retain(|_, a| !(a.part == part && find(&a.request)));
        }
        if matches!(request, HomeRequest::Start { .. }) {
            self.effects.push(Effect::Started);
        }
        self.asked_so_far += 1;
        let asked = Asked {
            part,
            request: request.clone(),
        };
        self.asked.insert(self.asked_so_far, asked);
        self.effects.push(Effect::Ask(self.asked_so_far, request));
    }

    fn say(&mut self, words: String, until: u64) {
        self.said = Some(Said { words, until });
    }

    fn hush(&mut self) {
        self.said.take_if(|said| self.ms >= said.until);
    }

    fn move_to(&mut self, which: Which) {
        let from = if (which as usize) > (self.focus as usize) {
            From::Above
        } else {
            From::Below
        };
        if which == self.focus {
            return;
        }
        self.parts[self.focus as usize].leave();
        self.focus = which;
        let cx = self.cx(which);
        self.parts[which as usize].enter(from, &self.home, &cx);
    }

    /// Moves the highlight to the next part that shows something.
    fn step(&mut self, down: bool) {
        let open = self.open_part();
        let shown: Vec<_> = ALL
            .into_iter()
            .filter(|w| {
                *w == Which::Prompt
                    || *w == self.focus
                    || (open.is_none_or(|o| o == *w) && !self.lines(*w).is_empty())
            })
            .collect();
        let at = shown.iter().position(|w| *w == self.focus).unwrap_or(0);
        let next = if down {
            shown.get(at + 1)
        } else {
            at.checked_sub(1).and_then(|i| shown.get(i))
        };
        if let Some(next) = next {
            self.move_to(*next);
        }
    }

    /// A part that has nothing left to show can't keep the highlight.
    fn keep_focus(&mut self) {
        if self.focus != Which::Prompt && self.lines(self.focus).is_empty() {
            self.move_to(Which::Prompt);
        }
    }
}

/// The words in at most this many rows.
fn few(words: &str, width: usize, most: usize) -> Vec<String> {
    let mut rows = wrap(words, width, 0);
    if rows.len() > most {
        rows.truncate(most);
        if let Some(last) = rows.last_mut() {
            *last = cut(&format!("{last}…"), width);
        }
    }
    rows
}

/// Puts words in the place of the choice line, or under the prompt when that is hidden.
fn speak(head: &mut Vec<Line>, rows: Vec<String>) {
    let rows = rows
        .into_iter()
        .map(|row| Line::new(CHOICE, vec![Piece::new(Tone::Text, row)]));
    match head.iter().position(|l| l.key == CHOICE) {
        Some(at) => {
            head.splice(at..=at, rows);
        }
        None => head.extend(rows),
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod whole;
