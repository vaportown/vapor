// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [screen.select] Selecting, copying, and cutting in the text field with the cursor, and in text
//! to read. It works the same in every part, and a part only gives out its field in
//! [`Part::field`].
//!
//! A press on a field or a button reaches the part at once, as a whole click. When that puts the
//! text cursor under the pointer, the field holds the place, and a drag goes on from there.
//!
//! Anywhere else, a press can begin a drag over the words, so the click counts when the button
//! goes up.

use super::reading::{Reading, Target};
use super::*;
use crate::cursor::{self, Field, Reach};
use crate::select::Grain;
use unicode_segmentation::UnicodeSegmentation;

/// How often a pointer that rests beyond the text brings the next rows of it.
const PACE: u64 = 60;
/// The further out it rests, the more rows come at once, up to this many.
const MOST: i32 = 5;
/// The pointer may slip into the next cell while somebody clicks.
const SLIP: u64 = 150;
/// Events of the daemon wait this long for the next step of somebody who holds the button.
const GRIP: u64 = 5_000;

#[derive(Debug, Default)]
pub(super) struct Selection {
    /// What any field cut or copied last. Ctrl+Y puts it into each of them.
    cut: cursor::Cut,
    press: Option<Press>,
    /// The press was on empty space, so the cursor stands at the end of the text instead of
    /// under the pointer.
    beside: bool,
    /// What the last copy or cut took, until the person goes on, and whether Ctrl+Y brings it back
    /// to where it was.
    taken: Option<(String, bool)>,
    /// The text to read under the press, and what is selected of it.
    reading: Option<Reading>,
    /// When the words about a selection were tapped last.
    tapped: Option<u64>,
}

/// The left button went down in a field, or on text to read.
#[derive(Debug, Clone, Copy)]
struct Press {
    at: u64,
    cell: (u16, u16),
    clicks: u8,
    down: bool,
    /// It was on text to read.
    reads: bool,
    /// The pointer went on, so this is not a click.
    drags: bool,
    /// How many rows further down the text stands since the part took the click, which can close
    /// a list. The pointer goes on from the letter that it was on.
    moved: i32,
    /// Where the pointer rests beyond the text, and when the next rows come.
    pull: Option<((u16, u16), u64)>,
}

impl Selection {
    pub(super) fn wake_at(&self) -> Option<u64> {
        Some(self.press?.pull?.1)
    }

    /// Whether a click waits for the button to go up.
    #[cfg(test)]
    pub(super) fn waits(&self) -> bool {
        self.press.is_some_and(|press| press.reads && press.down)
    }

    /// The button is down, or somebody has just copied or cut.
    pub(super) fn goes_on(&self) -> bool {
        self.taken.is_some() || self.press.is_some_and(|press| press.down)
    }

    /// What was copied or cut a moment ago. When nobody saw the button go up, nothing was, and
    /// this is how much of the text to read is selected.
    pub(super) fn note(&self) -> Option<String> {
        if let Some((words, _)) = &self.taken {
            return Some(words.clone());
        }
        let up = self.press.is_some_and(|press| !press.down);
        let text = self.read().filter(|_| up)?;
        Some(format!("{} selected", amount(&text)))
    }

    /// Whether anything is selected of a text to read.
    pub(super) fn reads(&self) -> bool {
        self.reading.as_ref().is_some_and(Reading::selects)
    }

    /// The words that are selected of a text to read.
    fn read(&self) -> Option<String> {
        let text = self.reading.as_ref()?.text();
        (!text.is_empty()).then_some(text)
    }

    /// What stands beside a field: the same, or how much of it is selected.
    pub(super) fn says(&self, field: Option<&Field>) -> Option<String> {
        if let Some(note) = self.note() {
            return Some(note);
        }
        let field = field?;
        if let Some(text) = field.selected() {
            return Some(format!("{} selected", amount(text)));
        }
        let all = || format!("Ctrl+A again selects {}", amount(field.text()));
        field.offers_all().then(all)
    }

    /// A press on empty space put the cursor at the end of the text. A drag goes on from there.
    pub(super) fn beside(&mut self) {
        self.beside = true;
    }

    /// Whether this is one more quick tap in the row where the words about a selection stood.
    /// Whoever taps there twice means those words, and not what takes their place.
    pub(super) fn taps_again(&mut self, arrived: u64) -> bool {
        let again = self.tapped.is_some_and(|at| arrived < at + HOLD);
        if again {
            self.tapped = Some(arrived);
        }
        again
    }
}

/// How much text that is, in words. Each frame says it, and a paste can have megabytes.
fn amount(text: &str) -> String {
    let (n, what) = if text.contains('\n') {
        (text.lines().count(), "line")
    } else if text.len() < 4096 {
        (text.graphemes(true).count(), "letter")
    } else {
        (text.chars().count(), "letter")
    };
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

// What a tap on the words about a selection does.
const COPY: &str = "selection/copy";
const CUT: &str = "selection/cut";
const DROP: &str = "selection/drop";
const BACK: &str = "selection/back";
const ALL: &str = "selection/all";

impl Screen {
    pub(crate) fn input_with(&mut self, input: Input, ms: u64, arrived: u64, more: &mut More) {
        match input {
            Input::Press { col, row } => self.press((col, row), ms, arrived),
            // A slow connection brings many at once, and only the last place counts.
            Input::Drag { .. } if matches!(more.peek(), Some(Input::Drag { .. })) => {}
            Input::Drag { col, row } => self.drag((col, row), ms, arrived),
            Input::Release { col, row } => {
                // The steps before it can be missing.
                self.drag((col, row), ms, arrived);
                self.lift(true, ms, arrived);
            }
            Input::Key(key) if self.reading_key(key, ms, arrived) => {}
            input => {
                let wheel = match input {
                    Input::Wheel { col, row, .. } => Some((col, row)),
                    _ => None,
                };
                match input {
                    // Without its button, the pointer only looks around. Nobody saw it go up.
                    Input::Point { .. } => self.lift(false, ms, arrived),
                    // What is selected of a text scrolls with it.
                    Input::Wheel { .. } if self.selection.reading.is_some() => {}
                    Input::Focus(_)
                    | Input::Ink(_)
                    | Input::Paper(_)
                    | Input::NewColors
                    | Input::Pictures => {}
                    _ => {
                        self.end_press();
                        self.selection.taken = None;
                    }
                }
                if let Input::Key(key) = &input
                    && key.ctrl
                    && key.code == Code::Char('y')
                {
                    self.lend();
                }
                let click = matches!(input, Input::Tap { .. });
                self.take(input, ms, arrived, more);
                if click {
                    self.stale |= self.field().is_some_and(|field| field.release(true));
                }
                if let Some(cell) = wheel
                    && let Some(press) = self.selection.press
                    && press.reads
                    && press.down
                    && press.drags
                {
                    self.busy(ms, arrived);
                    self.read_to(cell);
                }
            }
        }
        if let Some((cut, clipboard)) = self.field().and_then(Field::take_cut) {
            if let Some(text) = clipboard {
                self.selection.taken = Some((format!("Cut {}", amount(cut.text())), true));
                self.effects.push(Effect::Copy(text));
            }
            self.selection.cut = cut;
        }
    }

    /// The text field of each part and of the open reply.
    fn fields(&mut self) -> impl Iterator<Item = &mut Field> {
        let parts = self.parts.iter_mut().filter_map(|part| part.field());
        parts.chain(self.replies.field())
    }

    /// The text field with the cursor.
    fn field(&mut self) -> Option<&mut Field> {
        if self.replies.open() {
            self.replies.field()
        } else if self.folded(self.focus) {
            None
        } else {
            self.parts[self.focus as usize].field()
        }
    }

    /// Each row of that field in the frame: its place, and the first letter on it.
    fn text_rows(&self) -> Vec<(&Row, usize)> {
        let typed = self.frame.rows.iter().find(|row| row.cursor.is_some());
        let same = |row: &&Row| typed.is_some_and(|typed| row.item() == typed.item());
        let rows = self.frame.rows.iter().filter(same);
        rows.filter_map(|row| Some((row, Field::row_of(row.tap.as_ref()?)?)))
            .collect()
    }

    /// The highlight goes elsewhere, where nobody sees what is selected here.
    pub(super) fn let_go(&mut self) {
        if let Some(field) = self.field() {
            field.let_go();
        }
    }

    /// Somebody works with the text, so events of the daemon wait and the highlight stays.
    fn busy(&mut self, ms: u64, arrived: u64) {
        (self.ms, self.last_key) = (ms, arrived);
        self.idle.cancel();
        self.catch_up();
        self.keep_still();
        (self.touched, self.quitting) = (true, false);
    }

    /// No row moves under a button that is down, nor right after it went up.
    fn keep_still(&mut self) {
        let down = self.selection.press.is_some_and(|press| press.down);
        self.still_until = self.ms + if down { GRIP } else { HOLD };
    }

    /// In a field and on a button, a press does at once what a click does there.
    fn press(&mut self, cell: (u16, u16), ms: u64, arrived: u64) {
        self.lift(false, ms, arrived);
        if self.is_foot(cell) && self.selection.taps_again(arrived) {
            return;
        }
        let aim = self.aim(cell, arrived);
        let reading = self.reading_at(cell, arrived);
        // These words are about what is selected.
        if !aim.is_some_and(|((_, _, tap), _)| matches!(tap.0.as_str(), COPY | DROP)) {
            self.stop_reading();
            // Without them, the text could move under a button that is down.
            if reading.is_none() {
                self.selection.taken = None;
            }
        }
        let last = self.selection.press.take().filter(|last| {
            let near = last.cell.1 == cell.1 && last.cell.0.abs_diff(cell.0) <= 1;
            near && arrived < last.at + HOLD && self.paste_notice.is_none()
        });
        if let Some(reading) = reading {
            // On a row that a click opens, each click is the first one.
            let again = last.filter(|last| last.reads && reading.target.is_none());
            let clicks = again.map_or(1, |last| last.clicks.saturating_add(1));
            self.selection.press = Some(Press {
                at: arrived,
                cell,
                clicks,
                down: true,
                reads: true,
                drags: clicks > 1,
                moved: 0,
                pull: None,
            });
            self.selection.reading = Some(reading);
            self.ms = ms;
            self.keep_still();
            if clicks > 1 {
                self.start_reading(ms, arrived);
                if let Some(reading) = &mut self.selection.reading {
                    reading.grab(Grain::of_clicks(clicks));
                    reading.show(&mut self.frame);
                }
            }
            return;
        }
        if let Some(last) = last.filter(|last| !last.reads) {
            self.busy(ms, arrived);
            let clicks = last.clicks.saturating_add(1);
            // Empty space has no word.
            let beside = self.selection.beside;
            if let Some(field) = self.field() {
                field.grab(if beside {
                    Grain::Letter
                } else {
                    Grain::of_clicks(clicks)
                });
                self.selection.press = Some(Press {
                    at: arrived,
                    clicks,
                    down: true,
                    drags: false,
                    ..last
                });
                self.keep_still();
                self.stale = true;
                return;
            }
        }
        self.selection.beside = false;
        let (col, row) = cell;
        let tap = Input::Tap { col, row };
        self.take(tap, ms, arrived, &mut Vec::new().drain(..).peekable());
        if !self.field().is_some_and(|field| field.is_held()) {
            return;
        }
        self.catch_up();
        let typed = self.frame.rows.iter().find(|row| row.cursor.is_some());
        let moved = typed.map_or(0, |typed| i32::from(typed.y) - i32::from(row));
        self.selection.press = Some(Press {
            at: arrived,
            cell,
            clicks: 1,
            down: true,
            reads: false,
            drags: false,
            moved: if self.selection.beside { 0 } else { moved },
            pull: None,
        });
        self.keep_still();
    }

    /// Whether the words about a selection have their place in this row.
    fn is_foot(&self, (col, row): (u16, u16)) -> bool {
        let row = self.frame.at(col, row).map(|at| &self.frame.rows[at]);
        row.is_some_and(|row| row.form == Form::Foot || row.key == "buttons")
    }

    /// What a click in this cell hits, and whether the person had the time to see it.
    fn aim(&self, (col, row): (u16, u16), arrived: u64) -> Option<(Target, bool)> {
        let (frame, targets) = self.seen(arrived);
        let hit = targets::hit(frame, col, row)?;
        let settled = targets.settled(hit.row, arrived);
        let key = frame.rows[hit.row].key.clone();
        Some(((hit.which, key, hit.tap), settled))
    }

    /// The text to read under a press. A field is not, nor is a button, nor empty space.
    fn reading_at(&self, cell: (u16, u16), arrived: u64) -> Option<Reading> {
        let (frame, _) = self.seen(arrived);
        let hit = targets::hit(frame, cell.0, cell.1);
        let at_once = hit.is_some_and(|hit| {
            let whole = frame.rows[hit.row].tap.as_ref() == Some(&hit.tap);
            !whole || Field::row_of(&hit.tap).is_some()
        });
        if at_once || self.paste_notice.is_some() {
            return None;
        }
        let mut reading = Reading::new(frame, cell)?;
        if let Some((target, settled)) = self.aim(cell, arrived) {
            (reading.target, reading.settled) = (Some(target), settled);
        }
        Some(reading)
    }

    fn drag(&mut self, cell: (u16, u16), ms: u64, arrived: u64) {
        let Some(press) = self.selection.press.as_mut().filter(|press| press.down) else {
            return;
        };
        let (across, down) = (press.cell.0.abs_diff(cell.0), press.cell.1.abs_diff(cell.1));
        let late = arrived >= press.at + SLIP;
        let begins = if press.reads {
            // A click that slips has to open the row and must not copy a few letters of it.
            let opens = matches!(&self.selection.reading, Some(r) if r.target.is_some());
            down > 1 || across > 3 || late && (down > 0 || across > u16::from(opens))
        } else {
            down > 0 || across > 1 || late && across > 0
        };
        if !begins && !press.drags {
            return;
        }
        let first = !std::mem::replace(&mut press.drags, true);
        if !press.reads {
            self.busy(ms, arrived);
            self.reach(cell);
            return;
        }
        if first {
            self.start_reading(ms, arrived);
        } else {
            self.busy(ms, arrived);
        }
        self.read_to(cell);
    }

    /// From here on, something of the text to read is selected, and nothing else is.
    fn start_reading(&mut self, ms: u64, arrived: u64) {
        self.busy(ms, arrived);
        for field in self.fields() {
            field.let_go();
        }
        self.stale = true;
    }

    /// Nothing of a text to read is selected any more. The frame stays the same otherwise, so a
    /// click that comes with this press still finds what the person saw.
    fn stop_reading(&mut self) {
        // While a press waits, the marks in the frame are those of a field.
        if self.selection.reads() {
            self.frame.rows.iter_mut().for_each(|r| r.selected = None);
        }
        self.selection.reading = None;
    }

    /// The button went up. When somebody `saw` that, it was a click, or the end of a drag.
    fn lift(&mut self, saw: bool, ms: u64, arrived: u64) {
        let Some(press) = self.selection.press.filter(|press| press.down) else {
            return;
        };
        if saw {
            self.busy(ms, arrived);
        }
        if !press.reads {
            return self.let_up(saw);
        }
        self.selection.press = Some(Press {
            down: false,
            pull: None,
            ..press
        });
        self.ms = ms;
        self.keep_still();
        if press.drags {
            self.stale = true;
            self.selection.taken = None;
            match self.selection.read() {
                None => self.stop_reading(),
                Some(text) if saw => self.copied(cursor::Cut::quote(text)),
                // Meanwhile, somebody may have copied something else.
                Some(_) => {}
            }
            return;
        }
        let Some(reading) = self.selection.reading.take() else {
            return;
        };
        // After a click on words that open nothing, a second one still finds the same word.
        if reading.target.is_some() {
            self.selection.taken = None;
        }
        // A row that came under the pointer meanwhile is not what the person aimed at. A frame
        // that was on its way can have moved it, and a quick click still finds it.
        let quick = arrived < press.at + HOLD;
        let same = |at| self.aim(press.cell, at).map(|(target, _)| target) == reading.target;
        let there = same(arrived);
        if there && (saw || quick) || quick && same(press.at) {
            // Holding the button down gives nobody the time to read what the press was on.
            let late = there && reading.settled;
            let arrived = if late { arrived } else { press.at };
            let (col, row) = press.cell;
            let mut nothing = Vec::new();
            let more = &mut nothing.drain(..).peekable();
            self.take(Input::Tap { col, row }, ms, arrived, more);
            self.stale |= self.field().is_some_and(|field| field.release(true));
        }
    }

    /// In a field, a click opens a folded paste.
    fn let_up(&mut self, saw: bool) {
        let Some(press) = self.selection.press.as_mut().filter(|press| press.down) else {
            return;
        };
        (press.down, press.pull) = (false, None);
        let click = saw && !press.drags;
        if self.field().is_some_and(|field| field.release(click)) {
            // Other letters stand here now, so the next click begins anew.
            self.selection.press = None;
            self.stale = true;
        }
        self.keep_still();
    }

    /// Every row can stand elsewhere now, so nothing goes on from the last press.
    pub(super) fn end_press(&mut self) {
        self.stop_reading();
        self.let_up(false);
        self.selection.press = None;
    }

    /// Another frame has the same text. What is selected of it stays, unless other words came.
    pub(super) fn reread(&mut self) {
        let down = self.selection.press.filter(|press| press.down);
        let frame = &mut self.frame;
        let gone = |reading: &mut Reading| down.is_none() && !reading.stays(frame);
        self.selection.reading.take_if(gone);
        if let Some(reading) = &mut self.selection.reading {
            reading.see(frame);
            if down.is_none_or(|press| press.drags) {
                reading.show(frame);
            }
        }
    }

    /// Selects the text to read up to this cell. Beyond the rows in view, the next ones come.
    fn read_to(&mut self, cell: (u16, u16)) {
        let Some(press) = self.selection.press else {
            return;
        };
        let under = |this: &Self| this.selection.reading.as_ref()?.under(&this.frame, cell);
        let Some((mut to, beyond)) = under(self) else {
            return;
        };
        let feed = self.side.feed.showing() && self.columns.region(press.cell.0) == Region::Side;
        let scrolls = matches!(&self.selection.reading, Some(r) if r.scrolls());
        let mut pull = None;
        if beyond != 0 && scrolls && !feed && self.panel.is_none() {
            // However much the pointer moves out there, the rows come at their own pace.
            if let Some((_, due)) = press.pull.filter(|(_, due)| self.ms < *due) {
                pull = Some((cell, due));
            } else {
                let (col, row) = press.cell;
                let by = beyond.clamp(-MOST, MOST) as i16;
                let mut nothing = Vec::new();
                let more = &mut nothing.drain(..).peekable();
                self.take(Input::Wheel { by, col, row }, self.ms, self.last_key, more);
                self.catch_up();
                self.keep_still();
                let Some((now, _)) = under(self) else {
                    return;
                };
                pull = (now != to).then_some((cell, self.ms + PACE));
                to = now;
            }
        }
        self.selection.press = Some(Press { pull, ..press });
        if let Some(reading) = &mut self.selection.reading {
            reading.reach(to);
            reading.show(&mut self.frame);
        }
    }

    /// This is on the clipboard then, and within reach of Ctrl+Y.
    fn copied(&mut self, cut: cursor::Cut) {
        self.selection.taken = Some((format!("Copied {}", amount(cut.text())), false));
        self.effects.push(Effect::Copy(cut.text().to_owned()));
        self.selection.cut = cut;
    }

    /// Copying, and Esc on what is selected of a text to read, come before the keys of a page.
    /// While somebody dictates, Esc and Ctrl+C are about the voice.
    fn reading_key(&mut self, key: Key, ms: u64, arrived: u64) -> bool {
        let stays = key.code == Code::Copy;
        let copies = stays || key.code == Code::Char('c') && key.ctrl && !key.alt;
        let ours = copies || key == Key::plain(Code::Esc);
        let selects = self.selection.press.is_none_or(|press| press.drags);
        if !ours || !selects || self.selection.reading.is_none() || self.speaks() {
            return false;
        }
        (self.ms, self.last_key) = (ms, arrived);
        self.selection.taken = None;
        if copies && let Some(text) = self.selection.read() {
            self.copied(cursor::Cut::quote(text));
        }
        if !stays {
            self.end_press();
        }
        self.keep_still();
        (self.touched, self.quitting, self.stale) = (true, false, true);
        true
    }

    /// Selects up to this cell. Beyond the rows in view, the next ones come.
    fn reach(&mut self, cell: (u16, u16)) {
        let Some(press) = self.selection.press else {
            return;
        };
        let rows = self.text_rows();
        let y = i32::from(cell.1) + press.moved;
        let above = |(row, _): &&(&Row, usize)| i32::from(row.y) <= y;
        let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
            return;
        };
        let (to, times) = match rows.iter().rfind(above) {
            None => (Reach::Above, i32::from(first.0.y) - y),
            Some(_) if y > i32::from(last.0.y) => (Reach::Below, y - i32::from(last.0.y)),
            Some((_, letter)) => (Reach::Row(*letter), 1),
        };
        let inside = matches!(to, Reach::Row(_));
        let col = cell.0.saturating_sub(first.0.start);
        // However much the pointer moves out there, the rows come at their own pace.
        if !inside
            && let Some((_, due)) = press.pull
            && self.ms < due
        {
            self.selection.press = Some(Press {
                pull: Some((cell, due)),
                ..press
            });
            return;
        }
        let Some(field) = self.field() else {
            return;
        };
        let mut changed = false;
        for _ in 0..times.min(MOST) {
            changed |= field.drag(to, col);
        }
        self.stale |= changed;
        self.selection.press = Some(Press {
            pull: (changed && !inside).then_some((cell, self.ms + PACE)),
            ..press
        });
    }

    /// The pointer rests beyond the text, and it is time for the next rows.
    pub(super) fn pull(&mut self) {
        if let Some(press) = self.selection.press
            && let Some((cell, due)) = press.pull
            && self.ms >= due
        {
            self.catch_up();
            self.keep_still();
            if press.reads {
                self.read_to(cell);
            } else {
                self.reach(cell);
            }
        }
    }

    /// Copying, and Esc on a selection, are the same in every field, so no part has keys for
    /// them. While somebody dictates, Esc and Ctrl+C are about the voice.
    pub(super) fn selection_key(&mut self, input: &Input) -> bool {
        let Input::Key(key) = input else {
            return false;
        };
        // Cmd+C leaves the selection. Ctrl+C ends it, and pressed again it does what it always
        // does.
        let stays = key.code == Code::Copy;
        let copies = stays || key.code == Code::Char('c') && key.ctrl && !key.alt;
        if !copies && *key != Key::plain(Code::Esc) {
            return false;
        }
        if self.speaks() {
            return stays;
        }
        let Some((field, cut)) = self.field().and_then(|field| {
            let cut = field.copy()?;
            Some((field, cut))
        }) else {
            return stays;
        };
        if !stays {
            field.let_go();
        }
        if copies {
            self.copied(cut);
        }
        self.still_until = self.ms + HOLD;
        (self.touched, self.quitting) = (true, false);
        true
    }

    /// Somebody dictates, so the row below the text is about that.
    fn speaks(&self) -> bool {
        if self.replies.open() {
            return self.replies.voice.is_open();
        }
        matches!(self.focus, Which::Prompt | Which::Queue)
            && self.parts[self.focus as usize].is_busy()
    }

    /// The last row while something is selected, and right after it was copied or cut.
    pub(super) fn selection_foot(&mut self) -> Option<Foot> {
        if self.replies.open() || self.speaks() {
            return None;
        }
        let reads = self.selection.reads();
        let typing = !reads && self.help.is_none() && !self.folded(self.focus);
        let field = match typing {
            true => self.parts[self.focus as usize].field(),
            false => None,
        };
        let field = field.as_deref();
        let says = Token::new(Tone::Text, self.selection.says(field)?);
        // Copying and cutting stay where a finger is the only way to them. The names of their
        // keys go before the folder does.
        let key = |words, short| Token::new(Tone::Dim, words).or(20, short);
        let copy = key("Ctrl+C copy", "⌃C copy").or(55, "copy").tap(COPY);
        let drop = Token::new(Tone::Dim, "Esc deselect").or(10, "").tap(DROP);
        let (says, keys) = match (field.and_then(Field::selected), &self.selection.taken) {
            (Some(text), _) => {
                let cut = key("Ctrl+X cut", "⌃X cut").or(55, "cut").tap(CUT);
                (says.or(50, amount(text)), vec![copy, cut, drop])
            }
            // As long as the highlight shows, Esc is about that.
            (_, Some(_)) if reads => (says, vec![drop]),
            _ if reads => (says, vec![copy, drop]),
            (_, Some((_, true))) => {
                let back = key("Ctrl+Y put back", "⌃Y put back").tap(BACK);
                (says, vec![back])
            }
            (_, Some(_)) => (says, Vec::new()),
            _ => (says.or(20, "⌃A again: all").or(60, "").tap(ALL), Vec::new()),
        };
        Some(Foot {
            left: vec![says],
            right: keys,
        })
    }

    /// The same beside the buttons of a reply, where there is less room.
    pub(super) fn selection_buttons(narrow: bool) -> [Piece; 2] {
        let words = if narrow {
            [" Copy ", " Cut "]
        } else {
            [" Ctrl+C Copy ", " Ctrl+X Cut "]
        };
        let [copy, cut] = words;
        [
            Piece::tap(Tone::Text, copy, COPY),
            Piece::tap(Tone::Text, cut, CUT),
        ]
    }

    /// A tap on the words about a selection does what their key does. False for another tap.
    pub(super) fn selection_tap(&mut self, tap: &str, arrived: u64) -> bool {
        let key = Key {
            ctrl: tap == BACK,
            ..Key::plain(match tap {
                COPY => Code::Copy,
                CUT => Code::Cut,
                DROP => Code::Esc,
                BACK => Code::Char('y'),
                ALL => Code::All,
                _ => return false,
            })
        };
        self.selection.tapped = Some(arrived);
        // Whoever taps a word that went away meanwhile must not close anything with Esc.
        let ours = self.reading_key(key, self.ms, arrived) || self.selection_key(&Input::Key(key));
        if !ours && key.code != Code::Esc {
            if tap == BACK {
                self.lend();
            }
            if self.replies.open() {
                self.detail_key(key, arrived);
            } else {
                self.key(key, arrived);
            }
        }
        // For what stands there next, this was a tap and no key.
        self.pressed = Some(arrived);
        true
    }

    /// Gives every field what was cut. Outside of a field, Ctrl+Y goes to the prompt, too.
    fn lend(&mut self) {
        let cut = std::mem::take(&mut self.selection.cut);
        self.fields().for_each(|field| field.lend(&cut));
        self.selection.cut = cut;
    }
}
