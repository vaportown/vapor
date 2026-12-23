// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the screen shows, and what each key, tap, and daemon event does to it.
//!
//! It never waits, writes, or reads a clock. The loop in `run.rs` tells it the time, carries
//! out its [`Effect`]s, and draws its [`Frame`]s.

use crate::keys::Input;
use crate::layout::{self, Cut, Frame, Margins, Scroll, Stack};
use crate::link::FromDaemon;
use crate::run::Exit;
use crate::saved::{Saved, SavedLook};
use crate::targets::{self, HOLD, Hit, Targets};
use crate::view::{
    CHOICE, Code, Cx, Did, From, Key, Line, Part, Piece, Then, Tone, Which, cut, wrap,
};
use crate::{first_run, missions, prompt, queue, sessions, usage};
use std::collections::{HashMap, VecDeque};
use vapor_proto::home::{Home, HomeEvent, HomeReply, HomeRequest, Outlook, Secs};

/// The parts from top to bottom, and first run, which takes the place of usage.
pub type Parts = [Box<dyn Part>; 6];

const FIRST_RUN: usize = 5;
const NAMES: [&str; 6] = [
    "prompt",
    "queue",
    "sessions",
    "missions",
    "usage",
    "first_run",
];
const ALL: [Which; 5] = [
    Which::Prompt,
    Which::Queue,
    Which::Sessions,
    Which::Missions,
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
        Box::<usage::Usage>::default(),
        Box::<first_run::FirstRun>::default(),
    ]
}

/// What the loop has to do outside the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Send this request. The reply carries the number.
    Ask(u64, HomeRequest),
    /// Open this text in the person's editor for the part with this number.
    Edit(usize, String),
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
    /// `home` came from the daemon or from the last run. An empty one is not a first run.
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
    part: usize,
    request: HomeRequest,
}

impl Screen {
    pub fn new(mut parts: Parts, saved: Option<Saved>, block: Option<String>) -> Self {
        let mut home = None;
        if let Some(saved) = saved {
            home = saved.home;
            for (name, value) in saved.parts {
                if let Some(i) = NAMES.iter().position(|n| *n == name) {
                    parts[i].restore(value);
                }
            }
        }
        Self {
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
            prompt_rows: 1,
            room: 1,
            frame: Frame {
                margins: Margins::of(80),
                rows: Vec::new(),
                thumb: 0..0,
            },
            targets: Targets::default(),
            stale: true,
            by_daemon: false,
        }
    }

    /// The time on the wall, for ages and for the hour that a limit returns.
    pub fn clock(&mut self, now: Secs, utc_offset: i32) {
        self.now = now;
        self.utc_offset = utc_offset;
        (self.by_daemon, self.stale) = (true, true);
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        // Text has other rows on another width, so the place where the person read is gone.
        self.scroll.free &= cols == self.cols;
        (self.cols, self.rows) = (cols, rows);
        self.stale = true;
    }

    /// When something that waits may change the screen. Nothing does while the person types.
    pub fn wake_at(&self) -> Option<u64> {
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

    fn first_run(&self) -> bool {
        self.known && self.home.usage.outlook == Outlook::NotSetUp
    }

    fn slot(&self, which: Which) -> usize {
        match which {
            Which::Usage if self.first_run() => FIRST_RUN,
            which => which as usize,
        }
    }

    fn cx(&self, which: Which) -> Cx {
        Cx {
            width: Margins::of(self.cols).width,
            rows: match which {
                Which::Prompt => self.prompt_rows,
                _ => self.room,
            },
            focused: self.focus == which,
            now: self.now,
            utc_offset: self.utc_offset,
        }
    }

    fn lines(&self, which: Which) -> Vec<Line> {
        if which != Which::Prompt && !self.known {
            return Vec::new();
        }
        self.parts[self.slot(which)].lines(&self.home, &self.cx(which))
    }

    /// The part that has the screen under the prompt. Of two open ones, that is the one with
    /// the highlight, or else the one that had it before.
    fn open_part(&self) -> Option<Which> {
        [Some(self.focus), self.open]
            .into_iter()
            .flatten()
            .chain(ALL)
            .find(|w| *w != Which::Prompt && self.known && self.parts[self.slot(*w)].open())
    }

    // ---- The frame ----

    /// Lays out what is on screen. Taps and Enter are judged by the newest frame.
    pub fn frame(&mut self) -> &Frame {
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
        if let Some(away) = self.away.as_ref().filter(|away| away.say_at.is_none()) {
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
        self.frame = stack.place(self.cols, self.rows, &mut self.scroll);
        self.targets.note(&self.frame, self.ms, self.by_daemon);
        self.by_daemon = false;
        self.stale = false;
        &self.frame
    }

    // ---- What the person does ----

    pub fn input(&mut self, input: Input, ms: u64) {
        self.ms = ms;
        // Keys that arrive together each act on what the one before them did.
        if self.stale {
            self.frame();
        }
        self.stale = true;
        match input {
            Input::Key(key) => self.key(key),
            Input::Paste(text) => self.paste(&text),
            Input::Tap { col, row } => self.tap(col, row),
            Input::Wheel(by) => {
                self.still_until = ms + HOLD;
                self.scroll.free = true;
                self.scroll.offset = self.scroll.offset.saturating_add_signed(isize::from(by));
            }
            // What the terminal says about itself is for the painter.
            Input::Ink(_) | Input::Paper(_) | Input::NewColors | Input::Pictures => {}
        }
    }

    fn key(&mut self, key: Key) {
        let enter = key == Key::plain(Code::Enter);
        let again = self.pressed.is_some_and(|at| self.ms < at + HOLD);
        self.pressed = enter.then_some(self.ms);
        self.still_until = self.ms + HOLD;
        self.touched = true;
        let free = std::mem::take(&mut self.scroll.free);
        if enter && (again || !self.can_enter(free)) {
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
            self.done(self.slot(which), did);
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
                    self.done(self.slot(open), did);
                }
            }
            Code::Char(_) | Code::Tab | Code::Backspace | Code::Delete
                if self.focus != Which::Prompt && which == self.focus =>
            {
                self.move_to(Which::Prompt);
                let did = self.offer(Which::Prompt, key);
                self.done(Which::Prompt as usize, did);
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
        if which != Which::Prompt && !self.known {
            return Did::Pass;
        }
        let (slot, cx) = (self.slot(which), self.cx(which));
        self.parts[slot].key(key, &self.home, &cx)
    }

    fn paste(&mut self, text: &str) {
        self.still_until = self.ms + HOLD;
        self.touched = true;
        self.pressed = None;
        self.quitting = false;
        self.scroll.free = false;
        self.hush();
        let (mut slot, mut cx) = (self.slot(self.focus), self.cx(self.focus));
        let mut did = self.parts[slot].paste(text, &self.home, &cx);
        if did == Did::Pass && self.focus != Which::Prompt {
            self.move_to(Which::Prompt);
            (slot, cx) = (Which::Prompt as usize, self.cx(Which::Prompt));
            did = self.parts[slot].paste(text, &self.home, &cx);
        }
        self.done(slot, did);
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
        // The rows stay where the finger found them.
        self.scroll.free = true;
        let above = self.frame.rows[hit.row].cut.above;
        if let Some(offset) = above.filter(|_| hit.which != Which::Prompt) {
            // The tap may be about words that are out of view. They come into view first.
            self.scroll.offset = offset;
            return;
        }
        self.hush();
        self.move_to(hit.which);
        let (slot, cx) = (self.slot(hit.which), self.cx(hit.which));
        let did = self.parts[slot].tap_at(&hit.tap, hit.cell, &self.home, &cx);
        self.done(slot, did);
    }

    /// The person's editor closed. Without text, nothing was saved, and `words` say why.
    pub fn edited(&mut self, part: usize, text: Result<String, String>) {
        match text {
            Ok(text) => {
                let cx = self.cx(self.which(part));
                let did = self.parts[part].edited(text, &self.home, &cx);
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

    fn change(&mut self, event: HomeEvent) {
        let had = self.slot(self.focus);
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
        for slot in 0..self.parts.len() {
            let cx = self.cx(self.which(slot));
            self.parts[slot].changed(&self.home, &cx);
        }
        if self.slot(self.focus) != had {
            // First run is over, or the last login is gone. The prompt is the next step.
            self.parts[had].leave();
            self.focus = Which::Prompt;
            let cx = self.cx(Which::Prompt);
            self.parts[0].enter(From::Below, &self.home, &cx);
        }
        if !self.touched && self.first_run() {
            // Someone new starts with the button that adds a harness.
            self.move_to(Which::Usage);
        }
        self.keep_focus();
    }

    fn reply(&mut self, number: u64, reply: HomeReply) {
        let Some(Asked { part, request }) = self.asked.remove(&number) else {
            return;
        };
        (self.by_daemon, self.stale) = (true, true);
        let cx = self.cx(self.which(part));
        let did = self.parts[part].reply_to(&request, reply, &self.home, &cx);
        if let Did::And(Then::Say(words)) = did {
            self.say(words, self.ms + READ);
            self.keep_focus();
        } else {
            self.done(part, did);
        }
    }

    // ---- What follows ----

    fn which(&self, part: usize) -> Which {
        ALL.get(part).copied().unwrap_or(Which::Usage)
    }

    fn done(&mut self, part: usize, did: Did) {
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

    fn ask(&mut self, part: usize, mut request: HomeRequest) {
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
        let old = self.slot(self.focus);
        self.parts[old].leave();
        self.focus = which;
        let (slot, cx) = (self.slot(which), self.cx(which));
        self.parts[slot].enter(from, &self.home, &cx);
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
