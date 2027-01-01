// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What one session asks, in the last rows of its own terminal.
//!
//! An agent can ask through Vapor while its client goes on working, and the client draws nothing
//! of it. Whoever opened the session would look for the question in vain. So Vapor keeps a few
//! rows below the client and shows the item of the queue there, with the same answers, the same
//! keys, and the same guards. An answer in one place settles the other.
//!
//! What somebody types goes to the client until they turn to these rows, with [`CHORD`], with a
//! click, or with "Open" in the queue. A question that arrives takes no key.
//!
//! A click can be a whole answer, so it counts when the button goes up, as everywhere in Vapor.
//! Whoever slides off an answer has changed their mind.

mod details;

use super::{
    CLOSE_FINISHED, Choice, Deferred, Left, Queue, called, is, pills, sign, ticks, under, version,
    wait,
};
use crate::controls::PageFocus;
use crate::cursor::Field;
use crate::fit::Token;
use crate::keys::Input;
use crate::layout::{self, Frame, Margins, Scroll};
use crate::paint::Canvas;
use crate::pictures::{self, Picture};
use crate::screen::selection::{Selection, puts_back, text_rows};
use crate::targets::{self, HOLD, Hit, Targets};
use crate::theme::{Colors, Depth, Rgb, Theme};
use crate::view::{
    CellWidth, Code, Cx, Did, Foot, Head, Key, Line, Part, Piece, Tap, Then, Tone, Which,
};
use vapor_proto::below::{Details, is_part_of_form};
use vapor_proto::home::{Home, HomeReply, HomeRequest, Need, NeedKind, Reply, Secs};

/// Turns to the question, and back to the client. The client doesn't get this key while a
/// question stands below it.
pub const CHORD: Key = Key {
    ctrl: true,
    ..Key::plain(Code::Char('q'))
};
/// Open the visible summary. Once at a question this expands its request instead.
pub const DETAILS: Key = Key::plain(Code::F6);
const EXPAND: &str = "question.expand";

/// A terminal with fewer rows has none to spare.
const LOWEST: u16 = 8;
/// Somebody who answers gets this many rows, also when the client keeps only two.
const ANSWERS: u16 = 8;
/// How many seconds a message stays without a key.
const READ: Secs = 5;
/// How many seconds the rows and the keys wait for the next question of a form.
const NEXT: Secs = 2;
/// A click on the line above the question.
const TURN: &str = "turn-to-question";
/// For what somebody types when no answer has words of its own.
const SET: &str = "This question takes only the answers below.";

/// The rows below one session.
#[derive(Debug)]
pub struct Below {
    /// Only what this session asks.
    home: Home,
    queue: Queue,
    panel: details::Panel,
    theme: Theme,
    icon: Option<u32>,
    /// Encoding the same mark on each change of the clock costs more than
    /// drawing the text of the whole card. One client needs only one mark.
    badge: Option<(Picture, String)>,
    utc_offset: i32,
    now: Secs,
    /// The whole terminal, with the rows of the client.
    cols: u16,
    rows: u16,
    /// What somebody types comes here.
    here: bool,
    /// The versions that were put off here. By themselves, they have one row.
    later: Vec<Deferred>,
    folded: bool,
    frame: Frame,
    targets: Targets,
    /// The terminal has moved the rows since it got them.
    lost: bool,
    scroll: Scroll,
    /// The question that this was about.
    placed: Option<(String, String)>,
    height: u16,
    /// When Enter came last, or a click.
    pressed: Option<u64>,
    tapped: Option<(u64, Hit)>,
    waiting: Option<Waiting>,
    /// Why nothing happened, and until when that stands here. Without a time, it stays until
    /// somebody turns to the question.
    said: Option<(String, Option<Secs>)>,
    /// The deadline for the next field and the request that started the wait.
    next: Option<(Secs, u64)>,
    /// The link returns one reply per request, in order. Number both
    /// ends even when the intervening feed dropped the question entirely.
    asked: u64,
    replied: u64,
    /// The question went away under somebody's hands. Until then, what they write on isn't for
    /// the client, and not for another question.
    gone: u64,
    /// They closed it by hand, so this ends when they turn to the client.
    by_hand: bool,
    selection: Selection,
}

/// The button went down here, and not on text that somebody writes. The click counts when the
/// button goes up.
#[derive(Debug)]
struct Waiting {
    at: u64,
    cell: (u16, u16),
    hit: Option<Hit>,
}

impl Below {
    #[must_use]
    pub fn new(depth: Depth, utc_offset: i32) -> Self {
        Self {
            home: Home::empty(),
            panel: details::Panel::default(),
            queue: Queue {
                below: true,
                ..Queue::default()
            },
            theme: Theme {
                depth,
                ..Theme::default()
            },
            icon: None,
            badge: None,
            utc_offset,
            now: 0,
            cols: 0,
            rows: 0,
            here: false,
            later: Vec::new(),
            folded: false,
            frame: Frame::empty(0),
            targets: Targets::default(),
            lost: false,
            scroll: Scroll::default(),
            placed: None,
            height: 0,
            pressed: None,
            tapped: None,
            waiting: None,
            said: None,
            next: None,
            asked: 0,
            replied: 0,
            gone: 0,
            by_hand: false,
            selection: Selection::default(),
        }
    }

    /// The wrapper borrows the client's color reports. It never asks a
    /// question of the terminal that could put a reply into the editor.
    pub fn terminal(&mut self, colors: Option<Colors>, icon: Option<u32>) -> bool {
        let icon = icon.filter(|id| *id != 0 && self.theme.depth == Depth::Full);
        if (self.theme.colors, self.icon) == (colors, icon) {
            return false;
        }
        self.theme.colors = colors;
        self.icon = icon;
        self.badge = None;
        self.panel.again();
        self.place_details();
        true
    }

    /// The size of the whole terminal.
    pub fn resize(&mut self, cols: u16, rows: u16, ms: u64) {
        if (cols, rows) != (self.cols, self.rows) {
            let before = self.cx();
            (self.cols, self.rows) = (cols, rows);
            self.height = 0;
            let here = self.here();
            if self.here && self.queue.page.is_some() && self.room_for_questions() {
                let after = Cx {
                    rows: self.most(),
                    ..self.cx()
                };
                self.queue.fit_choices(&self.home, &before, &after);
            }
            // Other answers can come into view, and nobody has read them yet.
            self.again();
            if here && !self.here() {
                // There is no room for the question, and somebody may write on.
                self.gone = ms + HOLD;
            }
        }
    }

    /// The rows have moved on the terminal, so each of them counts as new.
    pub fn again(&mut self) {
        self.end_press();
        self.panel.again();
        self.targets = Targets::default();
        self.place(true);
    }

    /// The daemon's read-only part of Home. No change here resets an answer.
    pub fn details(&mut self, data: Option<Details>, ms: u64) -> bool {
        let open = self.panel.open;
        if !self.panel.set(data) {
            return false;
        }
        self.place_details();
        if open && !self.panel.open {
            self.gone = ms + HOLD;
        }
        true
    }

    pub const fn room_for_questions(&self) -> bool {
        self.rows >= LOWEST
    }

    pub const fn room_for_details(&self) -> bool {
        details::fits(self.cols, self.rows)
    }

    fn place_details(&mut self) {
        let mut cx = self.cx();
        cx.pictures = self.icon.is_some() && !self.panel.open;
        self.panel
            .place(&self.home, &cx, self.cols, self.rows, self.height);
        if let Some(id) = self.icon
            && let Some((_, _, mark)) = self.mark()
        {
            let color = self.theme.shades().map_or(Rgb([118; 3]), Colors::gray);
            let picture = Picture::Mark { mark, color };
            if self.badge.as_ref().is_none_or(|(old, _)| old != &picture) {
                let mut bytes = String::new();
                picture.send(id, pictures::CELL, &mut bytes);
                pictures::place_here(&mut bytes, (id, 1), (picture.cells(), 1));
                self.badge = Some((picture, bytes));
            }
        }
    }

    fn mark(&self) -> Option<(u16, u16, crate::view::Mark)> {
        if self.panel.height == 0 || self.panel.open {
            return None;
        }
        let head = self.panel.frame.rows.first()?;
        head.spots.iter().find_map(|spot| match spot.what {
            layout::What::Mark(mark) if spot.width >= mark.cells() => Some((spot.x, head.y, mark)),
            _ => None,
        })
    }

    /// The time of day, for the seconds that are left to answer.
    pub fn tick(&mut self, now: Secs, ms: u64) -> bool {
        if now != self.now {
            let minute = now / 60 != self.now / 60;
            if minute {
                self.panel.tick();
            }
            self.now = now;
            self.said
                .take_if(|(_, until)| until.is_some_and(|until| until <= now));
            if self.next.take_if(|(until, _)| *until <= now).is_some() {
                self.goes_away(ms);
            }
            // A sent answer hides its question while the daemon takes
            // it. Keep its timer running even with no rows visible.
            if self.height > 0 || !self.home.needs.is_empty() {
                let before = self.frame.clone();
                self.place(false);
                return self.frame != before || minute && self.panel.height > 0;
            }
            if minute && self.panel.height > 0 {
                let before = self.panel.frame.clone();
                self.place_details();
                return self.panel.frame != before;
            }
        }
        false
    }

    /// What the session asks, in the order of the queue.
    pub fn set(&mut self, needs: Vec<Need>, ms: u64) -> bool {
        let needs: Vec<_> = needs.into_iter().map(own).collect();
        if needs == self.home.needs {
            return false;
        }
        let (was, height) = (self.stands(), self.height);
        self.home.needs = needs;
        if let Some((_, until)) = &mut self.said {
            until.get_or_insert(self.now + READ);
        }
        let needs = &self.home.needs;
        self.later
            .retain(|item| needs.iter().any(|need| is(need, &item.version)));
        let cx = self.cx();
        self.queue.come_back(&self.home, &cx);
        self.queue.changed(&self.home, &cx);
        if self.is_asked() {
            self.next = None;
        }
        if self.next.is_none() {
            self.height = 0;
        }
        let stands = self.stands();
        if stands.is_none() || stands != was {
            self.goes_away(ms);
        }
        self.place_news(height);
        true
    }

    /// Lays out what the daemon said. The rows end where the terminal ends, so another `height`
    /// than before moves them away from under the pointer.
    fn place_news(&mut self, height: u16) {
        self.place(true);
        if self.height != height {
            self.end_press();
        }
    }

    /// Nothing stands here any more of what somebody turned to.
    fn goes_away(&mut self, ms: u64) {
        if self.here {
            (self.gone, self.by_hand) = (ms + HOLD, false);
            if self.next.is_none() && self.is_done() {
                self.leave();
            }
        }
    }

    /// The questions that stand here. Words whose question is gone can stand in front of them.
    pub fn needs(&self) -> impl Iterator<Item = &Need> {
        let stand = self.height > 0 && self.queue.finished().is_none();
        self.home.needs.iter().filter(move |_| stand)
    }

    pub const fn has_question(&self) -> bool {
        self.height > 0
    }

    pub const fn reading_details(&self) -> bool {
        self.panel.open
    }

    pub fn log_through(&self) -> Option<u64> {
        self.panel.log_through()
    }

    pub const fn has_details(&self) -> bool {
        self.panel.height > 0
    }

    /// The rows that the client can't have.
    pub const fn height(&self) -> u16 {
        self.height + self.panel.height
    }

    /// Whether what somebody types comes here.
    pub const fn here(&self) -> bool {
        self.here || self.panel.open
    }

    /// Whether somebody is at an answer. Another program in this terminal would lose it.
    pub fn busy(&self) -> bool {
        let ticked = self.queue.ticked.values().any(|picks| !picks.is_empty());
        self.here() || ticked || self.queue.has_draft() || !self.queue.sent.is_empty()
    }

    /// Somebody turns to the first question, or another screen sends them to this one. The Enter
    /// that they pressed there may still be down, so it doesn't count here.
    pub fn take(&mut self, need: Option<&str>, ms: u64) {
        let gone = |id| !self.home.needs.iter().any(|need| need.id == id);
        if self.height == 0 || self.here && need.is_none() || need.is_some_and(gone) {
            return;
        }
        if self.on().is_none() && self.queue.finished().is_none() && self.next.is_none() {
            // Only a message stands here, and it has no use for a key.
            return;
        }
        // Whoever comes for this question gets it before the words that another one left here.
        let cx = self.cx();
        let items = self.queue.items(&self.home, &cx);
        let opens = need.is_some_and(|id| items.iter().any(|need| need.id == id));
        self.queue.behind = opens || self.queue.finished().is_none();
        self.here = true;
        if need.is_some() {
            self.pressed = Some(ms);
            self.targets = Targets::default();
        }
        let cx = self.cx();
        self.queue.come_to(need, &self.home, &cx);
        self.scroll = Scroll::default();
        self.place(need.is_some());
    }

    /// The client gets the keys again. A written answer stays where it is.
    pub fn leave(&mut self) {
        self.panel.close();
        self.turn_away();
        self.place(false);
    }

    fn turn_away(&mut self) {
        if std::mem::take(&mut self.here) {
            // The focused question can use more than half a short pane.
            // Leave the reader and the client at least two rows apiece.
            self.height = if self.queue.page.is_some() {
                0
            } else {
                self.height.min(self.rows / 2)
            };
            if std::mem::take(&mut self.by_hand) {
                self.gone = 0;
            }
            // Nobody sees any more what is selected here.
            self.selection.moves_on();
            if let Some(field) = self.queue.field() {
                field.let_go();
            }
            self.queue.leave();
            self.scroll = Scroll::default();
        }
    }

    /// Takes what somebody typed or clicked, with rows that count from the first one here. What
    /// it returns is for the daemon.
    pub fn input(&mut self, mut input: Input, ms: u64) -> Option<HomeRequest> {
        if self.has_details() {
            match &mut input {
                Input::Key(CHORD) if self.has_question() => {
                    self.take(None, ms);
                    return None;
                }
                Input::Key(key) if self.panel.open => {
                    self.panel.key(*key);
                    self.place_details();
                    return None;
                }
                Input::Key(DETAILS) => {
                    self.end_press();
                    self.panel.toggle();
                    self.place_details();
                    return None;
                }
                Input::Paste(_) | Input::PasteStopped(_) | Input::PasteEnd if self.panel.open => {
                    return None;
                }
                Input::Press { row, .. }
                | Input::Release { row, .. }
                | Input::Drag { row, .. }
                | Input::Wheel { row, .. }
                | Input::Point { row, .. }
                | Input::Tap { row, .. } => {
                    if *row < self.panel.height {
                        self.end_press();
                        if !self.lost {
                            self.panel.pointer(input, ms);
                        }
                        self.place_details();
                        return None;
                    }
                    self.panel.cancel_press();
                    *row -= self.panel.height;
                }
                _ => {}
            }
        }
        if !self.here && matches!(input, Input::Paste(_) | Input::PasteStopped(_)) {
            // Its question went away, and somebody may write on.
            self.gone = ms + HOLD;
            return None;
        }
        if self.height == 0 {
            return None;
        }
        let request = match input {
            Input::Press { col, row } => self.press((col, row), ms),
            Input::Drag { col, row } => {
                self.drag((col, row), ms);
                None
            }
            Input::Release { col, row } => {
                // The steps before it can be missing.
                self.drag((col, row), ms);
                let press = self.lift(true);
                press.and_then(|press| self.click(&press, (col, row), ms))
            }
            // Without its button, the pointer only looks around. Nobody saw it go up.
            Input::Point { .. } => {
                self.lift(false);
                None
            }
            // The button is down on the text, and more of it comes into view.
            Input::Wheel { col, row, .. } if self.selection.is_down() => {
                let request = self.go_on(input, ms);
                if self.selection.is_growing() {
                    self.reach((col, row), ms);
                }
                request
            }
            input => {
                self.end_press();
                if self.selection.moves_on() {
                    self.place(false);
                }
                self.go_on(input, ms)
            }
        };
        if self.selection.note_cut(self.queue.field()) {
            self.place(false);
        }
        request
    }

    fn go_on(&mut self, input: Input, ms: u64) -> Option<HomeRequest> {
        match input {
            Input::Key(key) if self.here => return self.key(key, ms),
            Input::Key(CHORD) => self.take(None, ms),
            Input::Paste(text) | Input::PasteStopped(text) => self.paste(&text, ms),
            Input::Wheel { by, .. } => {
                (self.scroll.free, self.scroll.tapped) = (true, None);
                let offset = &mut self.scroll.offset;
                *offset = offset.saturating_add_signed(by.into());
                self.place(false);
            }
            _ => {}
        }
        None
    }

    /// What somebody has copied or cut since the last look, for the clipboard.
    pub fn copied(&mut self) -> Option<String> {
        self.selection.copied()
    }

    /// The pointer rests beyond the text with its button down, so more of the text comes. Says
    /// whether any did.
    pub fn pull(&mut self, ms: u64) -> bool {
        let cell = self.selection.pulls(ms);
        cell.is_some_and(|cell| self.reach(cell, ms))
    }

    /// Selects up to this cell.
    fn reach(&mut self, cell: (u16, u16), ms: u64) -> bool {
        let rows = text_rows(&self.frame);
        let field = self.queue.field();
        let more = self.selection.reach(cell, ms, &rows, field);
        if more {
            self.place(false);
        }
        more
    }

    fn drag(&mut self, cell: (u16, u16), ms: u64) {
        if self.selection.drags(cell, ms) {
            self.reach(cell, ms);
        }
    }

    /// The button went up, which somebody `saw` or not. Returns the click that waited for that.
    fn lift(&mut self, saw: bool) -> Option<Waiting> {
        if self.selection.lift(saw, self.queue.field()) {
            self.place(false);
        }
        self.waiting.take()
    }

    /// Every row can stand elsewhere now, so nothing goes on from the last press.
    fn end_press(&mut self) {
        self.selection.end(self.queue.field());
        self.waiting = None;
    }

    /// Whether these rows have a say in the next key, also when they have just gone.
    pub fn listens(&self, ms: u64) -> bool {
        self.height() > 0 || ms < self.gone || self.is_again(ms)
    }

    /// Whether a key that comes after a question still belongs to it. A second Enter, or one
    /// that is held down, would otherwise send what stands in the client's prompt.
    pub fn drops(&mut self, key: Key, ms: u64) -> bool {
        if self.here {
            return false;
        }
        let enter = key.code == Code::Enter;
        let again = enter && self.is_again(ms);
        if again {
            self.pressed = Some(ms);
        }
        self.writes_on(key, ms) || again || ms < self.gone
    }

    /// Whether a paste that begins still belongs to a question that has just gone.
    pub const fn drops_paste(&self, ms: u64) -> bool {
        !self.here && ms < self.gone
    }

    /// Somebody writes on although the question is gone. A pause ends that.
    fn writes_on(&mut self, key: Key, ms: u64) -> bool {
        let writes = key.letter().is_some() || key.code == Code::Enter;
        let on = writes && ms < self.gone;
        if on {
            self.gone = ms + HOLD;
        }
        on
    }

    /// What the daemon says to a request from here. A question that it refused an answer for is
    /// back, maybe long after somebody looked, so the reason stays with it. On another question,
    /// it would be wrong before long.
    pub fn reply(&mut self, to: &HomeRequest, reply: HomeReply, ms: u64) {
        let height = self.height;
        if self.replied == self.asked {
            return;
        }
        self.replied += 1;
        let number = Some(self.replied);
        let mut back = None;
        if matches!(reply, HomeReply::Refused { .. }) {
            back = match to {
                HomeRequest::Answer { need, seen, .. }
                    if self.queue.sent.iter().any(|sent| sent.awaits(to, number)) =>
                {
                    Some((need.clone(), seen.clone()))
                }
                HomeRequest::Later { need } => self
                    .later
                    .iter()
                    .find(|item| item.number == number && item.version.0 == *need)
                    .map(|item| item.version.clone()),
                _ => None,
            };
            self.later
                .retain(|item| item.number > number || Some(&item.version) != back.as_ref());
        }
        let cx = self.cx();
        let did = self
            .queue
            .reply_to_number(to, number, reply, &self.home, &cx);
        self.queue.come_back(&self.home, &cx);
        self.sort();
        if let Did::And(Then::Say(words)) = did {
            let stays = back.is_some() && self.on() == back;
            self.said = Some((words, (!stays).then_some(self.now + READ)));
            // [queue.changed] An older refusal can arrive between fields.
            // End the wait only for its own reply or a request that came back.
            if let Some((_, request)) = self.next
                && (self.replied == request || !self.is_done())
            {
                self.next = None;
                self.goes_away(ms);
            }
        }
        self.place_news(height);
    }

    /// The terminal has taken the rows. Only from here on can somebody have read them.
    pub fn shown(&mut self, ms: u64) {
        self.panel.targets.shown(ms);
        self.targets.shown(ms);
        self.lost = false;
    }

    /// The terminal has moved the rows, and nobody can tell where to. Until it gets them anew,
    /// nobody can see which answer has the highlight.
    pub fn lost(&mut self) {
        self.panel.cancel_press();
        self.lost = true;
    }

    /// The rows from top to bottom, without anything that moves to another row.
    pub fn print(&self) -> Vec<String> {
        self.render().0
    }

    /// Each badge stays in its own row. The dock removes this image by
    /// its private ID when the row moves or goes away.
    pub fn render(&self) -> (Vec<String>, Option<u32>) {
        let mut rows = Vec::with_capacity(self.height().into());
        let mut placed = None;
        if self.panel.height > 0 {
            self.draw(&self.panel.frame, self.panel.height, &mut rows);
            if let Some((_, bytes)) = &self.badge
                && let Some((x, y, _)) = self.mark()
            {
                use std::fmt::Write;
                let _ = write!(rows[usize::from(y)], "\x1b[{}G{bytes}", x + 1);
                placed = self.icon;
            }
        }
        if self.height > 0 {
            self.draw(&self.frame, self.height, &mut rows);
        }
        (rows, placed)
    }

    fn draw(&self, frame: &Frame, height: u16, rows: &mut Vec<String>) {
        let mut canvas = Canvas::new(frame, height, &self.theme);
        let end = Margins::of(self.cols).across().end;
        canvas.grid.extend(end, 0);
        if let Some(cursor) = canvas.cursor {
            canvas.grid.point(cursor);
        }
        rows.extend((0..height).map(|y| canvas.grid.row(y)));
    }

    fn cx(&self) -> Cx {
        Cx {
            width: Margins::of(self.cols).width,
            rows: self.most() - u16::from(self.pager()),
            focused: self.here,
            now: self.now,
            utc_offset: self.utc_offset,
            pictures: false,
            room: Some(0),
            tall: false,
            foot: false,
            tiles: false,
            beside: None,
        }
    }

    fn pager(&self) -> bool {
        self.here && self.queue.page.is_some() && self.most() >= 7 && self.cols >= 12
    }

    /// The most rows that a question takes. The client keeps at least two.
    fn most(&self) -> u16 {
        let half = self.rows / 2;
        if self.here && self.queue.page.is_some() {
            self.rows.saturating_sub(2)
        } else if self.here {
            half.max(ANSWERS.min(self.rows.saturating_sub(2)))
        } else {
            half
        }
    }

    /// The question that stands here.
    fn on(&self) -> Option<(String, String)> {
        self.queue.opened(&self.home, &self.cx()).0.map(version)
    }

    /// The version of the question that stands here, or of the one whose words do.
    fn stands(&self) -> Option<(String, String)> {
        match self.queue.finished() {
            Some(left) => left.of.clone(),
            None => self.on(),
        }
    }

    /// Everything here was put off, and nobody has come back to it.
    fn is_folded(&self) -> bool {
        !self.here && self.next.is_none() && self.is_done()
    }

    /// Nothing is left that somebody hasn't answered or put off.
    fn is_done(&self) -> bool {
        self.queue.finished().is_none() && !self.is_asked()
    }

    /// The session waits for an answer that nobody has given or put off.
    fn is_asked(&self) -> bool {
        let cx = self.cx();
        let items = self.queue.items(&self.home, &cx);
        let off = |need: &&Need| self.later.iter().any(|item| is(need, &item.version));
        !items.iter().all(off)
    }

    /// What the session asks comes first. Words without a question wait behind it, unless
    /// somebody is at them.
    fn sort(&mut self) {
        if !self.here {
            self.queue.behind = self.is_asked();
        }
    }

    fn is_again(&self, ms: u64) -> bool {
        self.pressed.is_some_and(|at| ms < at + HOLD)
    }

    fn say(&mut self, words: String) {
        self.said = Some((words, Some(self.now + READ)));
    }

    /// Lays the rows out after any change, so that the guard always knows what stands there.
    fn place(&mut self, by_daemon: bool) {
        self.sort();
        self.queue.forget_ticks(&self.home);
        self.queue.let_go_unseen();
        let folded = self.is_folded();
        if std::mem::replace(&mut self.folded, folded) != folded {
            self.height = 0;
        }
        let lines = self.lines();
        if lines.is_empty() {
            // Nobody can type into rows that aren't there.
            self.turn_away();
            self.height = 0;
        } else {
            // The client draws everything again when its size changes. So the rows only become
            // more, until something else is asked.
            let rows = u16::try_from(lines.len()).unwrap_or(u16::MAX);
            self.height = rows.min(self.most()).max(self.height);
        }
        let stands = self.stands();
        if self.placed != stands {
            // Another question begins at its first line.
            (self.placed, self.scroll) = (stands, Scroll::default());
        }
        let margins = Margins::of(self.cols);
        // Only a request that overflows needs to give up a row for paging.
        let controls = self.pager() && lines.len() > usize::from(self.most());
        let room = self.height.saturating_sub(controls.into());
        self.frame = layout::alone(Which::Queue, lines, margins, room, &mut self.scroll);
        if controls {
            self.frame.page_controls(Which::Queue, margins, room);
        }
        self.targets.top = self.rows.saturating_sub(self.height);
        self.targets.prepare(&self.frame, by_daemon);
        self.place_details();
    }

    fn lines(&mut self) -> Vec<Line> {
        let cx = self.cx();
        let items = self.queue.items(&self.home, &under(&cx));
        let clear = items.is_empty() && self.queue.finished().is_none();
        let waits = self.next.is_some();
        if !self.room_for_questions() || clear && self.said.is_none() && !waits {
            return Vec::new();
        }
        let field = self.queue.field();
        let selected = field.and_then(|field| self.selection.foot(Some(field)));
        let rule = self.rule(&cx, selected.unwrap_or_default());
        if clear || waits || self.is_folded() {
            return vec![rule];
        }
        let mut lines = self.queue.lines(&self.home, &cx);
        // The line has the words of the title.
        lines.splice(..1.min(lines.len()), [rule]);
        if !self.here {
            // Whoever isn't at these words yet can only turn to them.
            let taps = lines.iter_mut().filter_map(|line| line.tap.as_mut());
            for tap in taps.filter(|tap| tap.0 == CLOSE_FINISHED) {
                *tap = Tap(TURN.into());
            }
        }
        let has = |line: &Line| line.marked || line.cursor.is_some();
        if self.here && !lines.iter().any(has) {
            let lit = |piece: &Piece| matches!(piece, Piece::Text { tone: Tone::On, .. });
            let on = lines.iter().position(|line| line.left.iter().any(lit));
            if let Some(line) = lines.get_mut(on.unwrap_or(1)) {
                line.marked = true;
            }
        }
        lines
    }

    /// The line between the client and the question. It says what is asked, and what the keys do.
    /// While something is `selected`, those are about that.
    fn rule(&self, cx: &Cx, selected: Foot) -> Line {
        let dim = |text: &str| Token::new(Tone::Dim, text);
        let chord = "Ctrl+Q";
        let turn = |does| {
            let action = dim(does).gap(" ");
            vec![
                Token::new(Tone::Text, chord),
                if cx.width < 32 {
                    action.or(6, "")
                } else {
                    action
                },
            ]
        };
        let (need, at, count) = self.queue.opened(&self.home, cx);
        let sign = need.map_or_else(|| Piece::new(Tone::Text, "?"), sign);
        let line = |mut head: Head| {
            // A message takes the place of the title, and leaves the keys where they are.
            if let Some((words, _)) = &self.said {
                head.left = vec![Token::title(Tone::Text, words, words.width())];
            }
            let mut rows = head.rows(cx.width, false, self.here);
            rows.pop().unwrap_or_default()
        };
        let tone = if self.here { Tone::Title } else { Tone::Text };
        if self.next.is_some() {
            let sign = Piece::new(Tone::Text, "?");
            return line(Head::about(sign, vec![Token::new(tone, "Question")]));
        }
        if let Some(Left { from, .. }) = self.queue.finished() {
            let right = if !self.here {
                turn("open")
            } else if selected.right.is_empty() {
                vec![dim("Esc close")]
            } else {
                selected.right
            };
            let mut left = vec![Token::new(tone, from)];
            left.extend(selected.left);
            let head = Head::about(sign, left).right(right);
            return line(head.tap(if self.here { CLOSE_FINISHED } else { TURN }));
        }
        let Some(need) = need else {
            return line(Head::about(sign, Vec::new()));
        };
        let first = if !self.here && self.folded {
            super::compact_text(need).lines().next().unwrap_or_default()
        } else {
            ""
        };
        // [queue.first] On a folded row the question mark says what this
        // is. Use the generic label's space for the actual question.
        let prompt =
            need.kind == NeedKind::Question && !need.care && !need.failed && !first.is_empty();
        let name = if prompt {
            // Keep the key and its two-cell gap even in a narrow split.
            let room = usize::from(Head::room(cx.width)).saturating_sub(chord.width() + 2);
            Token::title(tone, first, first.width().min(room.clamp(4, 10)))
        } else if need.care {
            Token::new(tone, called(need)).or(4, "High risk")
        } else {
            Token::new(tone, called(need)).or(7, "")
        };
        let mut left = vec![name];
        if count > 1 {
            left.push(dim(&format!("{} of {count}", at + 1)).or(2, ""));
        }
        if let Some(until) = need.until {
            let (tone, short) = super::remaining(until.saturating_sub(self.now));
            let time = if prompt {
                // Leave room for ten cells of the question and Ctrl+Q
                // even at 40 columns and with "59 min" on the clock.
                Token::new(tone, short).cells(6).gap(" ")
            } else {
                let (left_over, cells) = wait(need, self.now);
                Token::of(left_over).cells(cells).or(1, short)
            };
            left.push(time.or(5, ""));
        }
        if !self.here {
            if !prompt && !first.is_empty() {
                left.push(Token::title(Tone::Dim, first, 0).gap("  "));
            }
            let mut right = turn("answer");
            if !self.folded {
                right.insert(0, dim("Expand").or(1, "").tap(EXPAND));
            }
            return line(Head::about(sign, left).right(right).tap(TURN));
        }
        let mut foot = self.queue.foot(&self.home, cx);
        // The queue has a separate key row. Here there is just one Esc
        // button, and the page count can move to the controls below.
        let review = |t: &Token| t.does().is_some_and(|tap| tap.0 == "Esc");
        let reviewing = foot.right.iter().any(review);
        foot.right.retain(|t| !review(t));
        if self.queue.page.is_some() || cx.width < 36 {
            foot.left = foot.left.into_iter().map(|t| t.until(3)).collect();
        }
        left.extend(if selected.left.is_empty() {
            foot.left
        } else {
            selected.left
        });
        let mut right = selected.right;
        if right.is_empty() {
            let name = if self.queue.page.is_some() {
                "F6 fold"
            } else {
                "F6 expand"
            };
            let short = cx.width <= 42;
            // A selected answer already says what Enter will do. With
            // no selection, keep the keys that choose an answer ahead
            // of the longer labels on F6 and Esc.
            let (fold, action) =
                if short && !self.queue.writing && foot.right.iter().any(Token::is_enter) {
                    (6, 3)
                } else {
                    (3, 6)
                };
            right.push(Token::new(Tone::Text, name).or(fold, "F6").tap(EXPAND));
            let arrows = self.queue.arrows(&self.home, cx);
            right.extend(arrows.iter().map(|arrows| dim(arrows).or(2, "")));
            right.extend(foot.right.into_iter().map(|token| {
                if short {
                    token.gap(" ").until(action)
                } else {
                    token
                }
            }));
            if !self.queue.writing || reviewing {
                let back = dim("Esc back").or(4, "Esc").or(5, "").tap("Esc");
                right.push(if short { back.gap(" ") } else { back });
            }
        }
        line(Head::about(sign, left).right(right).tap(TURN))
    }

    /// Expand even a request that fits inline. Keep the queue's existing
    /// version, read tracking, choices, and drafts. Expansion never sends.
    fn expand(&mut self, ms: u64) {
        if self.next.is_some() || self.queue.finished().is_some() {
            return;
        }
        self.take(None, ms);
        if !self.here {
            return;
        }
        self.note_read(ms);
        if self.queue.page.take().is_none() {
            let mut cx = self.cx();
            let (Some(need), ..) = self.queue.opened(&self.home, &cx) else {
                return;
            };
            // Use Show all's focus and read rules, with the space the
            // expanded request will have after the next terminal resize.
            cx.rows = self.rows.saturating_sub(2);
            let cx = under(&cx);
            let shown = self.queue.shown(need, &self.home, &cx);
            let keep = self.queue.on;
            self.queue
                .perform(Choice::ShowAll(shown.text.len()), &shown, &self.home, &cx);
            self.queue.on = keep;
        }
        // Retain a deliberate choice, in particular Reject. An expansion
        // button itself is never a choice of the underlying request.
        if matches!(
            self.queue.on,
            Some(Choice::ShowAll(_) | Choice::ShowAnswers)
        ) {
            self.queue.on = None;
        }
        self.scroll = Scroll::default();
        self.height = 0;
        self.pressed = Some(ms);
        self.end_press();
        self.targets = Targets::default();
        self.place(true);
    }

    fn key(&mut self, key: Key, ms: u64) -> Option<HomeRequest> {
        if self.next.is_none() && self.selection.key(key, self.queue.field()) {
            self.place(false);
            return None;
        }
        if key == DETAILS || key == Key::plain(Code::Esc) && self.queue.page.is_some() {
            self.expand(ms);
            return None;
        }
        // Ctrl+C is the way out of anything. The next one is for the client.
        let out = key.ctrl && !key.alt && key.code == Code::Char('c');
        if key == CHORD || out || self.next.is_some() && key.code == Code::Esc {
            self.leave();
            return None;
        }
        if self.next.is_some() || self.writes_on(key, ms) {
            return None;
        }
        self.note_read(ms);
        self.said = None;
        let cx = self.cx();
        let plain = key == Key::plain(key.code);
        let space = key == Key::plain(Code::Char(' ')) && self.queue.field().is_none();
        let key = if space && self.queue.is_on_tick(&self.home, &cx) {
            Key::plain(Code::Enter)
        } else {
            key
        };
        let enter = key == Key::plain(Code::Enter);
        let again = self.is_again(ms);
        self.pressed = enter.then_some(ms);
        if self.queue.page.is_some()
            && plain
            && !self.queue.writing
            && let Some(pages) = self.frame.pages
            && matches!(key.code, Code::Home | Code::End)
        {
            pages.go(
                &mut self.scroll,
                if key.code == Code::Home { "Top" } else { "End" },
            );
            self.place(false);
            return None;
        }
        let free = self.scroll.follow();
        // It closes words whose question has gone, and nobody gets them back. Right after that,
        // it was meant for the question.
        let closes = key.code == Code::Esc && self.queue.finished().is_some();
        if enter && (again || !self.can_enter(free, ms)) || closes && !self.targets.steady(ms) {
            self.place(false);
            return None;
        }
        if plain
            && (free || targets::leaves_last_page(&self.frame, Which::Queue, key.code))
            && self
                .targets
                .resume_page(&self.frame, Which::Queue, key.code, &mut self.queue, &cx)
        {
            self.place(false);
            return None;
        }
        if key.letter().is_some() && !self.queue.writing {
            // No answer begins with a space.
            let takes = !space && self.queue.start_words(&self.home, &cx);
            let later = matches!(key.code, Code::Char('l' | 'L'));
            if !takes && !later {
                // Somebody who reads page by page hasn't come to the answers.
                if !space && self.queue.page.is_none() {
                    self.say(SET.into());
                }
                self.place(false);
                return None;
            }
        }
        if puts_back(&Input::Key(key)) {
            self.selection.lend(&mut self.queue);
        }
        let kept = self.queue.finished.len();
        let did = self.queue.key(key, &self.home, &cx);
        if self.queue.finished.len() < kept {
            self.closed(ms);
            return None;
        }
        if did == Did::Pass && key.code == Code::Esc {
            self.leave();
            return None;
        }
        self.done(did)
    }

    /// Somebody closed words without a question. Whatever stands there next is new to them, and
    /// what they write on isn't for that.
    fn closed(&mut self, ms: u64) {
        (self.targets, self.scroll) = (Targets::default(), Scroll::default());
        self.height = 0;
        self.queue.behind = self.is_asked();
        if self.queue.finished().is_none() {
            let cx = under(&self.cx());
            self.queue.stand(self.queue.index, &self.home, &cx);
        }
        if self.is_done() {
            self.leave();
        } else {
            (self.gone, self.by_hand) = (ms + HOLD, true);
            self.place(false);
        }
    }

    /// The rows of a long request that somebody has had in view. Its answers count after that.
    fn note_read(&mut self, ms: u64) {
        for (_, key, nth) in self.targets.in_view(ms) {
            self.queue.was_in_view(key, nth);
        }
    }

    /// The row with the highlight is in view, the terminal has it, and it hasn't come or changed
    /// by itself a moment ago.
    fn can_enter(&self, free: bool, ms: u64) -> bool {
        let Some(at) = self.frame.target() else {
            return false;
        };
        // Each letter changes the row that somebody writes in, and they know what they wrote.
        let writes = self.queue.writing || self.queue.finished().is_some();
        let hides = free && self.frame.rows[at].cut.hides();
        let sees = !self.lost && self.targets.is_out();
        !hides && (writes || sees) && self.targets.steady(ms)
    }

    fn paste(&mut self, text: &str, ms: u64) {
        if self.next.is_some() {
            return;
        }
        if ms < self.gone {
            self.gone = ms + HOLD;
            return;
        }
        (self.pressed, self.said) = (None, None);
        self.scroll.follow();
        let cx = self.cx();
        let takes = self.queue.writing || self.queue.start_words(&self.home, &cx);
        if !takes || self.queue.paste(text, &self.home, &cx) == Did::Pass {
            self.say(SET.into());
        }
        self.place(false);
    }

    /// Only the text that somebody writes takes a press at once. A drag goes on from there, and
    /// the next press takes the word.
    fn press(&mut self, cell: (u16, u16), ms: u64) -> Option<HomeRequest> {
        self.lift(false);
        let last = self.selection.last_press(cell, ms);
        let hit = targets::hit(&self.frame, cell.0, cell.1);
        if !matches!(&hit, Some(hit) if Field::row_of(&hit.tap).is_some()) {
            self.waiting = Some(Waiting { at: ms, cell, hit });
            return None;
        }
        self.selection.moves_on();
        if last.is_some_and(|last| self.selection.grab(last, ms, self.queue.field())) {
            self.place(false);
            return None;
        }
        let height = self.height;
        let request = self.tap(hit, ms, ms);
        self.place(false);
        if self.queue.field().is_some_and(|field| field.is_held()) {
            // More rows begin further up on the terminal, and the pointer stays where it is.
            let row = cell.1 + self.height.saturating_sub(height);
            self.selection.hold((cell.0, row), ms, &self.frame);
        }
        request
    }

    /// The button went up in this cell. That is a click where it went down, unless the pointer
    /// has left what stood there.
    fn click(&mut self, press: &Waiting, cell: (u16, u16), ms: u64) -> Option<HomeRequest> {
        let button = press.hit.as_ref().is_some_and(|hit| hit.button);
        // A hand slips on a row of words. Whoever goes further drags over them.
        let slips = press.cell.0.abs_diff(cell.0) <= 3 && press.cell.1.abs_diff(cell.1) <= 1;
        if !button && !slips {
            return None;
        }
        let (col, row) = if button { cell } else { press.cell };
        let hit = targets::hit(&self.frame, col, row);
        if hit.as_ref().map(|hit| &hit.tap) != press.hit.as_ref().map(|hit| &hit.tap) {
            return None;
        }
        // Whoever taps twice hasn't read yet what stands there since the first tap.
        if !self.is_again(press.at) {
            self.selection.moves_on();
        }
        let request = self.tap(hit, press.at, ms);
        // A click on its label opens a folded paste.
        if let Some(field) = self.queue.field() {
            field.release(true);
        }
        self.place(false);
        request
    }

    /// The button went down on this `at` that time. What came or changed since then is not what
    /// somebody aimed at.
    fn tap(&mut self, hit: Option<Hit>, at: u64, ms: u64) -> Option<HomeRequest> {
        self.note_read(at);
        self.pressed = Some(ms);
        let Some(hit) = hit else {
            // A second click on an answer finds its row blank while the next question of the form
            // is on its way. It wasn't meant for that one.
            let mut rows = 0..self.frame.rows.len();
            if rows.all(|row| self.targets.settled(row, at)) {
                self.take(None, ms);
            }
            return None;
        };
        // Two presses in one row of the text can be about two words.
        let types = Field::row_of(&hit.tap).is_some();
        let last = self.tapped.replace((ms, hit.clone()));
        let again = last.is_some_and(|(then, last)| {
            at < then + HOLD && (last.row, &last.tap) == (hit.row, &hit.tap)
        });
        // The rows can come under a finger that is already on its way down.
        if again && !types || !self.targets.settled(hit.row, at) {
            return None;
        }
        if self.frame.rows[hit.row].key == crate::controls::PAGES
            && let Some(pages) = self.frame.pages
        {
            pages.go(&mut self.scroll, &hit.tap.0);
            self.place(false);
            return None;
        }
        if hit.tap.0 == EXPAND || hit.tap.0 == "Esc" && self.queue.page.is_some() {
            self.expand(ms);
            return None;
        }
        if hit.tap.0 == "Esc" && self.here && !self.queue.writing {
            self.leave();
            return None;
        }
        if let Some(key) = self.selection.key_of(&hit.tap.0, ms) {
            self.key(key, ms);
            // For what stands there next, this was a tap and no key.
            self.pressed = Some(ms);
            return None;
        }
        let row = &self.frame.rows[hit.row];
        let tap = if self.targets.has_read(hit.row, at) {
            Some(hit.tap)
        } else {
            row.tap.clone()
        };
        let Some(tap) = tap.filter(|tap| tap.0 != TURN && !self.folded) else {
            self.take(None, ms);
            return None;
        };
        let above = row.cut.above;
        (self.scroll.free, self.scroll.tapped) = (true, None);
        if let Some(above) = above {
            self.scroll.offset = above;
            self.place(false);
            return None;
        }
        let item = row.key.clone();
        let first = self.frame.rows.iter().find(|row| row.key == item);
        let first = first.map_or(0, |row| usize::from(row.y));
        self.scroll.tapped = Some((Which::Queue, item, first + self.scroll.offset));
        self.said = None;
        let was = std::mem::replace(&mut self.here, true);
        let cx = self.cx();
        let kept = self.queue.finished.len();
        let did = self.queue.tap_at(&tap, hit.cell, &self.home, &cx);
        if self.queue.finished.len() < kept {
            self.closed(ms);
            return None;
        }
        if !was && self.queue.at.is_none() {
            // With the keys here, the question has the rows for its answers.
            self.queue.come_to(None, &self.home, &cx);
        }
        let request = self.done(did);
        // One click is a whole answer. What somebody types next is for the client, as before.
        if request.is_some() && !was {
            self.leave();
        }
        request
    }

    fn done(&mut self, did: Did) -> Option<HomeRequest> {
        let request = match did {
            Did::And(then) | Did::Letter(Some(then)) => match then {
                Then::Ask(request) => {
                    self.asked += 1;
                    self.queue.request_sent(&request, self.asked);
                    Some(request)
                }
                Then::Say(words) => {
                    self.say(words);
                    None
                }
                _ => None,
            },
            _ => None,
        };
        let of = |id: &str| self.home.needs.iter().find(|need| need.id == id);
        let mut more = false;
        match &request {
            Some(HomeRequest::Later { need }) => {
                if let Some(item) = of(need) {
                    Deferred::put(&mut self.later, item, Some(self.asked));
                }
            }
            Some(HomeRequest::Answer { need, .. }) => more = of(need).is_some_and(is_part_of_form),
            _ => {}
        }
        if more && self.is_done() {
            self.next = Some((self.now + NEXT, self.asked));
            self.place(false);
        } else if request.is_some() && self.is_done() {
            self.leave();
        } else {
            self.place(false);
        }
        request
    }
}

/// The session stands right above. Omit its title and the way there,
/// but keep the client so even a folded row can read the right field.
fn own(need: Need) -> Need {
    Need {
        from: called(&need).into(),
        session: None,
        mission: None,
        ..need
    }
}

impl Queue {
    /// The item that is open, its place, and how many there are.
    fn opened<'a>(&self, home: &'a Home, cx: &Cx) -> (Option<&'a Need>, usize, usize) {
        let items = self.items(home, &under(cx));
        let at = self.current(&items);
        let need = items.get(at).copied();
        (need.filter(|_| self.finished().is_none()), at, items.len())
    }

    /// Rex can finish sizing the pane just after F6. Keep the selected
    /// answer if all the words and choices fit at the new width. Otherwise
    /// the reader starts at the first line, as on any change of width.
    fn fit_choices(&mut self, home: &Home, before: &Cx, after: &Cx) {
        if before.width == after.width {
            return;
        }
        let Some(need) = self.opened(home, before).0 else {
            return;
        };
        let before = under(before);
        if !self.can_choose(&self.shown(need, home, &before), &before) {
            return;
        }
        let after = under(after);
        let old = self.page.replace(PageFocus::Above {
            row: 0,
            width: after.width,
        });
        if self.alone(need, home, &after).len() > usize::from(after.rows) {
            self.page = old;
        }
    }

    /// What is selected shows only in the field that somebody writes in. In any other one, the
    /// next letter would take the place of words that nobody sees selected.
    fn let_go_unseen(&mut self) {
        let at = self.at.as_ref().filter(|_| self.writing);
        for (of, field) in &mut self.written {
            if Some(of) != at {
                field.let_go();
            }
        }
    }

    /// Ticks stay with the words that somebody wrote beside them, also without their question.
    fn forget_ticks(&mut self, home: &Home) {
        let (finished, sent) = (&self.finished, &self.sent);
        self.ticked.retain(|v, _| {
            home.needs.iter().any(|need| is(need, v))
                || finished.iter().any(|left| left.of.as_ref() == Some(v))
                || sent.iter().any(|to| to.version == *v && to.field.is_some())
        });
    }

    /// The daemon was away for a while, and its question is back. So are the words that somebody
    /// had begun for it, and whoever is at them writes on.
    fn come_back(&mut self, home: &Home, cx: &Cx) {
        let front = cx.focused && self.finished().is_some();
        for at in 0..self.finished.len() {
            let Some(left) = self.finished.pop_front() else {
                break;
            };
            let need = home.needs.iter().find(|need| {
                left.of.as_ref().is_some_and(|of| is(need, of))
                    // Erasing a draft leaves an empty field with a live cursor.
                    && !(self.writing && self.is_at(need))
                    && self.written.get(&version(need)).is_none_or(Field::is_empty)
                    // While an answer to it is on its way, the question is hidden.
                    && !self.sent.iter().any(|sent| is(need, &sent.version))
            });
            let Some(need) = need else {
                self.finished.push_back(left);
                continue;
            };
            self.written.insert(version(need), left.field);
            if front && at == 0 {
                let cx = &under(cx);
                (self.at, self.from) = (Some(version(need)), left.from);
                (self.on, self.page) = (Some(Choice::Write), None);
                (self.writing, self.behind) = (true, true);
                let shown = self.shown(need, home, cx);
                // The field of an expanded question stands above its text.
                let long = !shown.choices.contains(&Choice::Write);
                self.page = long.then_some(super::PageFocus::Above {
                    row: 0,
                    width: cx.width,
                });
            }
        }
    }

    /// Somebody turns to this item, or to the first one.
    fn come_to(&mut self, id: Option<&str>, home: &Home, cx: &Cx) {
        if self.finished().is_some() {
            return;
        }
        let cx = &under(cx);
        let items = self.items(home, cx);
        let at = id.and_then(|id| items.iter().position(|need| need.id == id));
        self.stand(at.unwrap_or(0), home, cx);
    }

    /// The highlight is on one of several answers that go together. Space ticks it, as in the
    /// clients.
    fn is_on_tick(&self, home: &Home, cx: &Cx) -> bool {
        let Some(need) = self.opened(home, cx).0 else {
            return false;
        };
        let cx = &under(cx);
        let shown = self.shown(need, home, cx);
        self.can_choose(&shown, cx)
            && matches!(shown.choice(), Some(Choice::Answer(n)) if ticks(need, n))
    }

    /// Nothing else has a use for what somebody types, so it goes into the answer. Says whether
    /// the question takes any words.
    fn start_words(&mut self, home: &Home, cx: &Cx) -> bool {
        if self.finished().is_some() {
            return true;
        }
        let (Some(need), index, _) = self.opened(home, cx) else {
            return false;
        };
        let cx = &under(cx);
        let shown = self.shown(need, home, cx);
        if !self.can_choose(&shown, cx) || !shown.choices.contains(&Choice::Write) {
            return false;
        }
        if !self.is_at(need) {
            self.stand(index, home, cx);
        }
        self.on = Some(Choice::Write);
        self.writing |= need.reply == Reply::Text;
        true
    }

    /// The arrows that lead from one choice to another, or to another question.
    fn arrows(&self, home: &Home, cx: &Cx) -> Option<&'static str> {
        let (need, _, count) = self.opened(home, cx);
        let need = need?;
        let cx = &under(cx);
        let shown = self.shown(need, home, cx);
        if shown.on.is_none() || self.edits(&shown) || !self.can_choose(&shown, cx) {
            return None;
        }
        let rows = pills(need, &shown.choices, shown.on, self.ticks(need), cx);
        match (shown.choices.len() > 1, rows.len() > 1 || count > 1) {
            (true, true) => Some("←↑↓→"),
            (true, false) => Some("←→"),
            (false, true) => Some("↑↓"),
            (false, false) => None,
        }
    }
}

#[cfg(test)]
#[path = "below_tests.rs"]
mod tests;
