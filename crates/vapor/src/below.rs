// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What this session asks through Vapor, below its client, for the threads that share it.
//!
//! The link to the daemon brings the questions and takes the answers back
//! ([`crate::client`]). The session's loop draws them ([`crate::swap`]). The thread that reads
//! the person's terminal hands over their keys first of all: an answer to a question is no
//! typing in the client, so it never counts as a draft or holds up a switch.

mod opencode;

use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::{mpsc, watch};
use vapor_home::keys::{Input, Parser};
use vapor_home::queue::below::{Below, CHORD, DETAILS};
use vapor_home::theme::{Colors, Depth, Rgb};
use vapor_home::view::{Code, Key};
use vapor_proto::below::{Asks, Details, Draft, Fetch, Writing};
use vapor_proto::home::{HomeReply, HomeRequest};
use vapor_vt::{TerminalInput, terminal_inputs};

/// After this much silence Ctrl+Q can focus the question during a client paste.
/// A paste into the card itself settles after the same pause.
const PASTE: u64 = 10_000;
/// Somebody who came for a question and didn't get it for so long does something else.
const CAME: u64 = 10_000;
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";
/// Escape, as newer terminals send it.
const ESCAPE: &[u8] = b"\x1b[27u";

/// The rows below one client. Every copy is the same rows.
#[derive(Clone)]
pub(crate) struct Rows(Arc<Shared>);

struct Shared {
    state: Mutex<State>,
    /// One clock for all threads. In a test it goes on only when the test says so.
    #[cfg(not(test))]
    began: std::time::Instant,
    #[cfg(test)]
    clock: std::sync::atomic::AtomicU64,
    told: watch::Sender<Told>,
    requests: mpsc::UnboundedSender<HomeRequest>,
    /// Until the link takes it.
    asked: Mutex<Option<mpsc::UnboundedReceiver<HomeRequest>>>,
}

/// What the link has to know.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Told {
    /// Rises when the daemon may have something new.
    pub(crate) hint: u64,
    /// The questions that stand in the terminal.
    pub(crate) shows: Vec<String>,
    /// The words themselves are never broadcast.
    pub(crate) writing: Vec<Writing>,
    /// Questions fit in narrower splits than the session reader.
    pub(crate) questions_fit: bool,
    pub(crate) details_fit: bool,
    pub(crate) expanded: bool,
    pub(crate) log_through: Option<u64>,
}

/// What stands in the rows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Card {
    /// Zero for the empty one that a session starts with.
    pub(crate) version: u64,
    pub(crate) lines: Vec<String>,
    pub(crate) icon: Option<u32>,
    /// The person's keys go here, and not to the client.
    pub(crate) keys: bool,
}

struct State {
    card: Below,
    /// Retain a requested copy only until its next edit. Every key
    /// before the first read belongs to a single offer.
    copies: Vec<(Writing, Draft)>,
    opencode: opencode::Reader,
    icon: Option<u32>,
    ink: Option<Rgb>,
    paper: Option<Rgb>,
    /// Rises with each change that can show in a row.
    version: u64,
    now: u64,
    size: (u16, u16),
    /// The rows of the client, while the terminal shows the card below them.
    above: Option<u16>,
    /// The terminal says in pixels where the pointer is, and not in cells.
    pixels: bool,
    /// How high and wide a cell is in pixels. The terminal has told the client.
    cell: Option<(u16, u16)>,
    parser: Parser,
    /// When the last piece of a paste to the client came. The rest of it belongs there too.
    paste: Option<u64>,
    /// When the card got something last.
    fed: u64,
    /// Who got the button that is down. A drag ends where it began.
    button: Option<Side>,
    /// Somebody came for this question, at this time. It gets the keys once it stands here and no
    /// paste to the client goes on. A session that opens again has its terminal later than its
    /// questions.
    came: Option<(String, u64)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Client,
    Card,
}

impl Default for Rows {
    fn default() -> Self {
        let var = |name| std::env::var(name).unwrap_or_default();
        let direct = var("TMUX").is_empty() && var("STY").is_empty();
        let pictures = direct
            && (matches!(var("TERM_PROGRAM").as_str(), "rex" | "kitty")
                || var("TERM") == "xterm-kitty");
        Self::terminal(Depth::from_env(), pictures)
    }
}

impl Rows {
    fn terminal(depth: Depth, pictures: bool) -> Self {
        let offset = vapor_os::terminal::utc_offset(vapor_os::time::now_secs());
        let (requests, asked) = mpsc::unbounded_channel();
        // The client shares this terminal. Keep away from its small image
        // numbers and remove only the one image this wrapper puts there.
        let icon = (pictures && depth == Depth::Full)
            .then(|| 0x5600_0000 | (std::process::id() & 0x00ff_ffff));
        let mut card = Below::new(depth, offset.unwrap_or(0));
        card.terminal(None, icon);
        Self(Arc::new(Shared {
            state: Mutex::new(State {
                card,
                copies: Vec::new(),
                opencode: opencode::Reader::default(),
                icon,
                ink: None,
                paper: None,
                version: 0,
                now: 0,
                size: (0, 0),
                above: None,
                pixels: false,
                cell: None,
                parser: Parser::default(),
                paste: None,
                fed: 0,
                button: None,
                came: None,
            }),
            #[cfg(not(test))]
            began: std::time::Instant::now(),
            #[cfg(test)]
            clock: Default::default(),
            told: watch::Sender::default(),
            requests,
            asked: Mutex::new(Some(asked)),
        }))
    }
}

impl State {
    // A draft typed below the client takes precedence over a copy
    // of the same question in the client's own terminal.
    fn drafts(&self) -> impl Iterator<Item = (&vapor_proto::home::Need, &str, &[usize])> {
        self.card.drafts().chain(
            self.opencode
                .draft()
                .filter(|(n, _, _)| !self.card.drafts().any(|(card, _, _)| card.id == n.id)),
        )
    }
}

impl Rows {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn ms(&self) -> u64 {
        #[cfg(not(test))]
        let ms = u64::try_from(self.0.began.elapsed().as_millis()).unwrap_or(u64::MAX);
        #[cfg(test)]
        let ms = self.0.clock.load(std::sync::atomic::Ordering::Relaxed);
        ms
    }

    /// Says which questions stand in the terminal, which has the latest card.
    fn tell(&self, state: &mut State) {
        let on_screen = state.above.is_some();
        let shows = state.card.needs().filter(|_| on_screen);
        let shows: Vec<_> = shows.map(|need| need.id.clone()).collect();
        self.0.told.send_if_modified(|told| {
            let mut writing = Vec::new();
            for (need, text, picks) in state.drafts() {
                let old = told
                    .writing
                    .iter()
                    .find(|w| w.need == need.id && w.seen == need.seen);
                let changed = state
                    .copies
                    .iter()
                    .any(|(w, d)| Some(w) == old && (d.text.0 != text || d.picks != picks));
                let revision = old
                    .filter(|_| !changed)
                    .map_or(state.version, |w| w.revision);
                writing.push(Writing {
                    need: need.id.clone(),
                    seen: need.seen.clone(),
                    revision,
                });
            }
            state.copies.retain(|(w, _)| writing.contains(w));
            let expanded = on_screen && state.card.reading_details();
            let log_through = state.card.log_through().filter(|_| on_screen);
            let new = told.shows != shows
                || told.writing != writing
                || told.expanded != expanded
                || told.log_through != log_through;
            told.writing = writing;
            told.log_through = log_through;
            told.shows = shows;
            told.expanded = expanded;
            new
        });
    }

    // ---- For the loop, which draws ----

    /// The size of the whole terminal. Without rows, nothing stands here, and every key goes to
    /// the client.
    pub(crate) fn resize(&self, cols: u16, rows: u16) {
        let ms = self.ms();
        let mut state = self.state();
        if state.size != (cols, rows) {
            state.size = (cols, rows);
            state.card.resize(cols, rows, ms);
            let questions = state.card.room_for_questions();
            let details = state.card.room_for_details();
            self.0.told.send_if_modified(|t| {
                let changed = (t.questions_fit, t.details_fit) != (questions, details);
                t.questions_fit = questions;
                t.details_fit = details;
                changed
            });
            state.open(ms);
            state.version += 1;
        }
    }

    /// The terminal has had another size, and its rows have moved meanwhile.
    pub(crate) fn again(&self) {
        let mut state = self.state();
        state.card.again();
        state.version += 1;
    }

    /// The time of day, for what is left to answer. A selection beyond the text in view goes on
    /// more often than that.
    pub(crate) fn tick(&self, now: u64) {
        let mut state = self.state();
        let ms = self.ms();
        let more = state.card.pull(ms);
        state.version += u64::from(more);
        if state.now != now {
            state.now = now;
            let mut changed = state.card.tick(now, ms);
            if state.parser.pasting() && ms > state.fed + PASTE {
                let mut inputs = Vec::new();
                state.parser.settle(&mut inputs);
                changed |= state.enter(&mut inputs, ms, &self.0.requests);
            }
            state.version += u64::from(changed);
        }
    }

    /// What has to stand below the client, unless that is still this version.
    pub(crate) fn card(&self, has: u64) -> Option<Card> {
        let state = self.state();
        (has != state.version).then(|| {
            let (lines, icon) = state.card.render();
            Card {
                version: state.version,
                lines,
                icon,
                keys: state.card.here(),
            }
        })
    }

    /// What somebody has copied or cut in the card since the last look, for the clipboard.
    pub(crate) fn copied(&self) -> Option<String> {
        self.state().card.copied()
    }

    /// The terminal shows this version of the card below so many rows of the client, or none.
    /// `pixels` says how it reports the pointer.
    pub(crate) fn shown(&self, version: u64, above: Option<u16>, pixels: bool) {
        let ms = self.ms();
        let mut state = self.state();
        state.above = above;
        state.pixels = pixels;
        // Nobody can have read what came since.
        let latest = state.version == version;
        if latest {
            state.card.shown(ms);
        }
        if latest || above.is_none() {
            self.tell(&mut state);
        }
    }

    /// The terminal has another size than these rows were laid out for, so nobody can tell where
    /// they are. Until the next look, neither a click there nor Enter on an answer answers
    /// anything. Words that somebody types still do.
    pub(crate) fn lost(&self) {
        let mut state = self.state();
        state.card.lost();
        if state.above.take().is_some() {
            self.tell(&mut state);
        }
    }

    /// Whether somebody is at an answer, so that another program can't take over here.
    pub(crate) fn busy(&self) -> bool {
        let state = self.state();
        state.card.busy() || state.parser.pasting()
    }

    // ---- For the link to the daemon ----

    pub(crate) fn details(&self, data: Option<Details>) {
        let mut state = self.state();
        if state.card.details(data, self.ms()) {
            state.version += 1;
        }
    }

    /// What the session asks, from the daemon.
    pub(crate) fn set(&self, asks: Asks) {
        let ms = self.ms();
        let mut state = self.state();
        let had_editor = state.opencode.draft().is_some();
        state.opencode.set(&asks);
        let changed = state.card.set(asks.needs, ms);
        if had_editor && state.opencode.draft().is_none() {
            self.tell(&mut state);
        }
        if let Some(need) = asks.opened {
            state.came = Some((need, ms));
        }
        let opened = state.open(ms);
        state.version += u64::from(changed || opened);
    }

    pub(crate) fn reply(&self, to: &HomeRequest, reply: HomeReply) {
        let ms = self.ms();
        let mut state = self.state();
        state.card.reply(to, reply, ms);
        state.version += 1;
    }

    /// The daemon may have something new for this session.
    pub(crate) fn hint(&self) {
        self.0.told.send_modify(|told| told.hint += 1);
    }

    pub(crate) fn told(&self) -> watch::Receiver<Told> {
        self.0.told.subscribe()
    }

    /// A person in Home asked for this exact question. A changed
    /// version, an unfinished paste, or a lost form cancels the read.
    pub(crate) fn draft(&self, fetch: Fetch) -> Option<Draft> {
        let mut state = self.state();
        if state.parser.pasting() {
            return None;
        }
        self.tell(&mut state);
        let who = fetch.writing;
        if !self.0.told.borrow().writing.contains(&who) {
            return None;
        }
        let (_, text, picks) = state
            .drafts()
            .find(|(n, _, _)| n.id == who.need && n.seen == who.seen)?;
        let draft = Draft {
            request: fetch.request,
            text: vapor_proto::home::AnswerDraft(text.to_owned()),
            picks: picks.to_vec(),
        };
        state.copies.retain(|(w, _)| *w != who);
        state.copies.push((who, draft.clone()));
        Some(draft)
    }

    /// The answers on their way to the daemon. Only one link takes them.
    pub(crate) fn requests(&self) -> Option<mpsc::UnboundedReceiver<HomeRequest>> {
        self.0
            .asked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    // ---- For the thread that reads the terminal ----

    /// Whether the next read has to come here whole, before the client gets any of it.
    pub(crate) fn listens(&self) -> bool {
        self.state().listens(self.ms())
    }

    /// The client gets all of this.
    pub(crate) fn passes(&self, read: &[u8]) {
        let ms = self.ms();
        let mut state = self.state();
        state.button = None;
        for (_, part) in terminal_inputs(read) {
            state.passes(part, ms);
        }
    }

    /// Takes out what is for the card and returns the rest, for the client. `alone` says that
    /// the rest of a sequence never came, so a lone Escape is that key.
    pub(crate) fn sort(&self, read: &[u8], alone: bool) -> Vec<u8> {
        // Escape and one letter are a key with Alt. Nobody types more than that without an end.
        let half = alone && read.len() > 2;
        let alone = alone || read == ESCAPE;
        let ms = self.ms();
        let mut state = self.state();
        // Only a separate Ctrl+Q after a pause can take the keyboard from a
        // stalled paste. The client keeps its end marker even then.
        if state.paste.is_some_and(|at| ms > at + PASTE)
            && !state.card.here()
            && state.card.has_question()
            && read_key(read) == Some(CHORD)
            && terminal_inputs(read)
                .flat_map(|(_, part)| pieces(part))
                .nth(1)
                .is_none()
        {
            state.card.take(None, ms);
            state.version += 1;
            return Vec::new();
        }
        let (mut inputs, mut rest) = (Vec::new(), Vec::with_capacity(read.len()));
        let mut changed = false;
        for (kind, part) in terminal_inputs(read) {
            let to_card = state.parser.pasting();
            let to_client = state.paste.is_some() && (!state.card.here() || part == PASTE_END);
            if !to_card && (half || kind == TerminalInput::Report || to_client) {
                state.passes(part, ms);
                rest.extend_from_slice(part);
            } else if !to_card && kind == TerminalInput::Pointer {
                state.point(part, &mut inputs, &mut rest);
                changed |= state.enter(&mut inputs, ms, &self.0.requests);
            } else {
                // What one key does decides who gets the next.
                for piece in pieces(part) {
                    state.key(piece, alone, ms, &mut inputs, &mut rest);
                    changed |= state.enter(&mut inputs, ms, &self.0.requests);
                }
            }
        }
        changed |= state.open(ms);
        state.version += u64::from(changed);
        rest
    }
}

impl State {
    fn listens(&self, ms: u64) -> bool {
        // The client hasn't heard of a button that went down on the card.
        self.card.listens(ms) || self.parser.pasting() || self.button == Some(Side::Card)
    }

    /// Turns to the question that somebody came for. Says whether anything can look different.
    fn open(&mut self, ms: u64) -> bool {
        if !self.card.has_question() || self.paste.is_some() {
            return false;
        }
        let came = self.came.take().filter(|(_, at)| ms <= *at + CAME);
        if let Some((need, _)) = &came {
            self.card.take(Some(need), ms);
        }
        came.is_some()
    }

    /// The client gets this part. Observe paste boundaries, cell size and
    /// colors without requesting any new reports.
    fn passes(&mut self, part: &[u8], ms: u64) {
        self.cell = read_cell(part).or(self.cell);
        // Listen to the client's own OSC reports without taking a byte
        // from it or interpreting pasted text as a change of theme.
        if self.paste.is_none()
            && part.len() <= 64
            && (part.starts_with(b"\x1b]10;") || part.starts_with(b"\x1b]11;"))
        {
            let mut reports = Vec::new();
            Parser::default().feed(part, &mut reports);
            match reports.as_slice() {
                [Input::Ink(ink)] => self.ink = Some(*ink),
                [Input::Paper(paper)] => self.paper = Some(*paper),
                _ => {}
            }
            if let (Some(ink), Some(paper)) = (self.ink, self.paper)
                && self.card.terminal(Some(Colors { ink, paper }), self.icon)
            {
                self.version += 1;
            }
        }
        self.paste = match part {
            PASTE_START => Some(ms),
            PASTE_END => None,
            _ => self.paste.map(|_| ms),
        };
    }

    /// Gives one key, or letters in a row, to the card or to the client.
    fn key(
        &mut self,
        piece: &[u8],
        alone: bool,
        ms: u64,
        inputs: &mut Vec<Input>,
        rest: &mut Vec<u8>,
    ) {
        let pasting = self.parser.pasting();
        if pasting || self.card.here() {
            self.fed = ms;
            self.parser.feed(piece, inputs);
            // Pasted text can hold an Escape and go on. Only the key stops a paste.
            let ends = if pasting {
                alone && matches!(piece, b"\x1b" | ESCAPE)
            } else {
                alone || piece == b"\x1b"
            };
            if ends {
                self.parser.settle(inputs);
            }
            return;
        }
        if self.parser.waiting() {
            // Half a letter came before the question went away.
            self.parser = Parser::default();
        }
        if self.paste.is_none() {
            if piece == PASTE_START && self.card.drops_paste(ms) {
                self.fed = ms;
                return self.parser.feed(piece, inputs);
            }
            if let Some(key) = read_key(piece) {
                if key == CHORD && self.card.has_question()
                    || key == DETAILS && self.card.has_details() && self.above.is_some()
                {
                    return inputs.push(Input::Key(key));
                }
                if self.card.drops(key, ms) {
                    return;
                }
            }
        }
        self.passes(piece, ms);
        rest.extend_from_slice(piece);
    }

    /// Gives a report of the pointer to the side where it is, or where its button went down.
    fn point(&mut self, part: &[u8], inputs: &mut Vec<Input>, rest: &mut Vec<u8>) {
        // Supported clients ask for this form only, in cells or in pixels, and get any other as
        // it is.
        let cell = if self.pixels { self.cell } else { Some((1, 1)) };
        let (Some(at), Some((height, width))) = (Pointer::read(part), cell) else {
            return rest.extend_from_slice(part);
        };
        let row = at.row.saturating_sub(1) / height + 1;
        let above = self.above.unwrap_or(u16::MAX);
        let here = if row > above {
            Side::Card
        } else {
            Side::Client
        };
        let wheel = at.button & 64 != 0;
        let moves = at.button & 32 != 0;
        // Where a button went down before the card came, there was only the client.
        let side = if at.up {
            self.button.take().unwrap_or(Side::Client)
        } else if wheel || moves && at.button & 3 == 3 {
            here
        } else if moves {
            self.button.unwrap_or(Side::Client)
        } else {
            *self.button.insert(here)
        };
        match side {
            // The client has no rows below its last one.
            Side::Client if row > above => {
                let row = above.saturating_mul(height);
                rest.extend(Pointer { row, ..at }.write().bytes());
            }
            Side::Client => rest.extend_from_slice(part),
            Side::Card => {
                // The card counts from its own first row, also before the terminal shows that it
                // has more of them.
                let top = self.size.1.saturating_sub(self.card.height());
                // A drag can go on above the card. A button that goes up there clicks on nothing,
                // so the card only hears that it is no longer down.
                let off = at.up && (here == Side::Client || row <= top);
                if row <= top && !at.up && !wheel && !moves {
                    // It has fewer rows than the terminal still keeps for it.
                    return;
                }
                let at = Pointer {
                    row: row.saturating_sub(top).max(1),
                    col: at.col.saturating_sub(1) / width + 1,
                    button: if off { 35 } else { at.button },
                    up: at.up && !off,
                };
                Parser::default().feed(at.write().as_bytes(), inputs);
            }
        }
    }

    /// Carries out what somebody did in the card. Says whether anything can look different.
    fn enter(
        &mut self,
        inputs: &mut Vec<Input>,
        ms: u64,
        requests: &mpsc::UnboundedSender<HomeRequest>,
    ) -> bool {
        let mut changed = false;
        for input in inputs.drain(..) {
            changed |= !matches!(input, Input::Point { .. });
            if let Some(request) = self.card.input(input, ms) {
                // The link lives as long as the session.
                let _ = requests.send(request);
            }
        }
        changed
    }
}

/// One key each, or letters in a row. A control character is a key of its own.
fn pieces(mut part: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        let len = match part {
            [] => return None,
            [0x1b, ..] => part.len(),
            [first, ..] if first.is_ascii_control() => 1,
            _ => {
                let end = part.iter().position(u8::is_ascii_control);
                end.unwrap_or(part.len())
            }
        };
        let (piece, next) = part.split_at(len);
        part = next;
        Some(piece)
    })
}

/// The key that this is. The first letter stands for all letters in a row.
fn read_key(piece: &[u8]) -> Option<Key> {
    if piece == b"\x1b" {
        return Some(Key::plain(Code::Esc));
    }
    let mut inputs = Vec::new();
    Parser::default().feed(&piece[..piece.len().min(64)], &mut inputs);
    inputs.into_iter().find_map(|input| match input {
        Input::Key(key) => Some(key),
        _ => None,
    })
}

/// How high and wide a cell is, in the answer of a terminal that a client asked for it.
fn read_cell(part: &[u8]) -> Option<(u16, u16)> {
    let cell = part.strip_prefix(b"\x1b[6;")?.strip_suffix(b"t")?;
    let (height, width) = std::str::from_utf8(cell).ok()?.split_once(';')?;
    let cell = (height.parse().ok()?, width.parse().ok()?);
    (cell.0 > 0 && cell.1 > 0).then_some(cell)
}

/// `CSI < button ; column ; row M`, or `m` when the button goes up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pointer {
    button: u16,
    col: u16,
    row: u16,
    up: bool,
}

impl Pointer {
    fn read(part: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(part).ok()?.strip_prefix("\x1b[<")?;
        let (fields, up) = match text.strip_suffix('m') {
            Some(fields) => (fields, true),
            None => (text.strip_suffix('M')?, false),
        };
        let numbers: Result<Vec<u16>, _> = fields.split(';').map(str::parse).collect();
        let &[button, col, row] = numbers.ok()?.as_slice() else {
            return None;
        };
        Some(Self {
            button,
            col,
            row,
            up,
        })
    }

    fn write(self) -> String {
        let last = if self.up { 'm' } else { 'M' };
        format!("\x1b[<{};{};{}{last}", self.button, self.col, self.row)
    }
}

#[cfg(test)]
#[path = "below_tests.rs"]
pub(crate) mod tests;
