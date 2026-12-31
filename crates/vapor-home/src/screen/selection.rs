// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [screen.select] Selecting, copying, and cutting in the text field with the cursor, and in text
//! to read. It works the same in every part, and a part only gives out its field in
//! [`Part::field`].
//!
//! In a field, a press puts the text cursor under the pointer at once. The field holds the place,
//! and a drag goes on from there. Empty space can be for a field, so it takes a press at once, too.
//!
//! Anywhere else, a press changes nothing. The click counts when the button goes up, so a drag can
//! select the words, and whoever slides off a button has changed their mind.
//!
//! [`Selection`] has the rules for one field, wherever it stands. The question below a session has
//! the same ones, see [`crate::queue::below`]. This screen adds which part has the field, what is
//! selected in text to read, and what waits while somebody works with the text.

use super::reading::{self, Reading};
use super::*;
use crate::cursor::{self, Field, Reach};
use crate::select::Grain;
use crate::view::Tap;
use unicode_segmentation::UnicodeSegmentation;

/// How often a pointer that rests beyond the text brings the next rows of it.
const PACE: u64 = 60;
/// The further out it rests, the more rows come at once, up to this many.
const MOST: usize = 5;
/// The pointer may slip into the next cell while somebody clicks.
const SLIP: u64 = 150;
/// Events of the daemon wait this long for the next step of somebody who holds the button.
const GRIP: u64 = 5_000;
/// This long after a highlight went away by itself, Ctrl+C and Esc still mean it.
const LOST: u64 = 2_000;

type Cell = (u16, u16);

#[derive(Debug, Default)]
pub(crate) struct Selection {
    /// What any field cut or copied last. Ctrl+Y puts it into each of them.
    cut: cursor::Cut,
    /// What went to the clipboard last, for when it comes back as a paste.
    clip: cursor::Cut,
    press: Option<Press>,
    /// What stands under the press, as long as the click waits for the button to go up.
    waiting: Option<Waiting>,
    /// The text that the last click was on. A second one takes a word only if it is still there.
    clicked: Option<Reading>,
    /// The press was on empty space, so the cursor stands at the end of the text instead of
    /// under the pointer.
    beside: bool,
    /// What the last copy or cut took, until the person goes on, and whether Ctrl+Y brings it back
    /// to where it was.
    taken: Option<(String, bool)>,
    /// What is selected of a text to read. It always belongs to the frame as it is.
    reading: Option<Reading>,
    /// What was selected until its highlight went away by itself, and since when nobody sees it.
    lost: Option<(Option<u64>, String)>,
    /// What the terminal has to put on the clipboard now.
    copied: Option<String>,
    /// When the words about a selection were tapped last.
    tapped: Option<u64>,
}

/// What a press was on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum On {
    /// A text field, or empty space that is for one.
    Field,
    /// Text to read. A click there can open the row.
    Words,
    Button,
}

/// The left button went down.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Press {
    at: u64,
    cell: Cell,
    clicks: u8,
    down: bool,
    on: On,
    /// A click there does something, or the one right before it did. So each of them is the first.
    acts: bool,
    /// The pointer went on, so this is not a click.
    drags: bool,
    /// The cell that the last step selected up to.
    to: Option<Cell>,
    /// How many rows further down the text stands since the part took the click, which can close
    /// a list. The pointer goes on from the letter that it was on.
    moved: i32,
    /// Where the pointer rests beyond the text, and when the next rows come.
    pull: Option<(Cell, u64)>,
}

impl Press {
    /// One click, with the button up.
    fn new(on: On, cell: Cell, at: u64) -> Self {
        Self {
            at,
            cell,
            clicks: 1,
            down: false,
            on,
            acts: true,
            drags: false,
            to: None,
            moved: 0,
            pull: None,
        }
    }

    /// Whether a pointer in this cell of a field drags. It may slip a little during a click.
    fn leaves(&self, cell: Cell, arrived: u64) -> bool {
        let across = self.cell.0.abs_diff(cell.0);
        self.cell.1 != cell.1 || across > 1 || across == 1 && arrived >= self.at + SLIP
    }

    /// It selects something: as a drag, or as one of the quick clicks in a text to read.
    fn selects(&self) -> bool {
        self.drags || self.on == On::Words && self.clicks > 1
    }
}

/// What a click hits: the item that the row belongs to, and what a tap there does.
type Target = (Which, String, Tap);

/// What stands under a press that waits for the button to go up.
#[derive(Debug)]
struct Waiting {
    target: Option<Target>,
    /// The person had the time to see what stood there.
    settled: bool,
    /// That is text to read, and no button.
    words: bool,
    /// The text, as long as its words are still there. Nothing of it is selected yet.
    reading: Option<Reading>,
}

/// One row of a field in a frame.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TextRow {
    y: u16,
    /// The cell where its text can begin.
    start: u16,
    /// The first letter on it.
    letter: usize,
}

/// The rows of the field with the text cursor.
pub(crate) fn text_rows(frame: &Frame) -> Vec<TextRow> {
    let typed = frame.rows.iter().find(|row| row.cursor.is_some());
    let same = |row: &&Row| typed.is_some_and(|typed| row.item() == typed.item());
    let rows = frame.rows.iter().filter(same);
    let rows = rows.filter_map(|row| {
        Some(TextRow {
            y: row.y,
            start: row.start,
            letter: Field::row_of(row.tap.as_ref()?)?,
        })
    });
    rows.collect()
}

/// Whether this can bring back what was cut or copied. The field needs it first.
pub(crate) fn puts_back(input: &Input) -> bool {
    match input {
        Input::Key(key) => key.ctrl && key.code == Code::Char('y'),
        input => matches!(input, Input::Paste(_) | Input::PasteStopped(_)),
    }
}

impl Selection {
    /// The terminal has taken the frame. From now on, everybody can see which highlight is gone.
    pub(super) fn shown(&mut self, ms: u64) {
        if let Some((since, _)) = &mut self.lost {
            since.get_or_insert(ms);
        }
    }

    pub(super) fn wake_at(&self) -> Option<u64> {
        Some(self.press?.pull?.1)
    }

    /// What the click is on that waits for the button to go up.
    #[cfg(test)]
    pub(super) fn waits(&self) -> Option<On> {
        self.waiting.as_ref().and(self.press).map(|press| press.on)
    }

    pub(crate) fn is_down(&self) -> bool {
        self.press.is_some_and(|press| press.down)
    }

    /// The button is down, and what it selects is highlighted already.
    pub(crate) fn is_growing(&self) -> bool {
        self.press
            .is_some_and(|press| press.down && press.selects())
    }

    /// Whether a quick click waits that is about the frame before the one shown at this time.
    pub(super) fn waits_since(&self, shown: u64, ms: u64) -> bool {
        let quick = |press: Press| press.at < shown && ms < press.at + HOLD;
        self.waiting.is_some() && self.press.is_some_and(quick)
    }

    /// The button is down, or somebody has just copied or cut.
    pub(super) fn goes_on(&self) -> bool {
        self.taken.is_some() || self.is_down()
    }

    /// What was copied or cut a moment ago, or how much of a text to read is selected.
    pub(super) fn note(&self) -> Option<String> {
        if let Some((words, _)) = &self.taken {
            return Some(words.clone());
        }
        // The note has its place in a row that stands still. Somebody can be dragging over it.
        let here = |reading: &Reading| reading.stands_still() && self.is_growing();
        if self.reading.as_ref().is_some_and(here) {
            return None;
        }
        Some(format!("{} selected", amount(&self.read()?)))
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

    /// What the terminal has to put on the clipboard since the last look.
    pub(crate) fn copied(&mut self) -> Option<String> {
        self.copied.take()
    }

    /// Somebody goes on, so nobody has to read what the last copy or cut took. Says whether that
    /// stood there.
    pub(crate) fn moves_on(&mut self) -> bool {
        self.taken.take().is_some()
    }

    /// The press right before this one, if both can be a double click. The next one begins anew.
    pub(crate) fn last_press(&mut self, cell: Cell, arrived: u64) -> Option<Press> {
        self.press.take().filter(|last| {
            let near = last.cell.1 == cell.1 && last.cell.0.abs_diff(cell.0) <= 1;
            // A drag was no click.
            near && !last.drags && arrived < last.at + HOLD
        })
    }

    /// One more press in the field that the `last` one held takes the word there, and then the
    /// line. False without a field.
    pub(crate) fn grab(&mut self, last: Press, arrived: u64, field: Option<&mut Field>) -> bool {
        let Some(field) = field else {
            return false;
        };
        let clicks = last.clicks.saturating_add(1);
        // Empty space has no word.
        field.grab(if self.beside {
            Grain::Letter
        } else {
            Grain::of_clicks(clicks)
        });
        self.press = Some(Press {
            at: arrived,
            clicks,
            down: true,
            ..last
        });
        true
    }

    /// A press has put the cursor into a field, and this is the frame since. A drag goes on from
    /// there.
    pub(crate) fn hold(&mut self, cell: Cell, arrived: u64, frame: &Frame) {
        let typed = frame.rows.iter().find(|row| row.cursor.is_some());
        let moved = typed.map_or(0, |typed| i32::from(typed.y) - i32::from(cell.1));
        self.press = Some(Press {
            down: true,
            moved: if self.beside { 0 } else { moved },
            ..Press::new(On::Field, cell, arrived)
        });
    }

    /// The pointer is here with its button down in a field. Says whether that is a drag.
    pub(crate) fn drags(&mut self, cell: Cell, arrived: u64) -> bool {
        let Some(press) = self.press.as_mut().filter(|press| press.down) else {
            return false;
        };
        press.drags |= press.leaves(cell, arrived);
        press.drags
    }

    /// The button went up. When somebody `saw` that at the place of the press, it was a click,
    /// which opens a folded paste in a field. Says whether it did.
    pub(crate) fn lift(&mut self, saw: bool, field: Option<&mut Field>) -> bool {
        let Some(press) = self.press.as_mut().filter(|press| press.down) else {
            return false;
        };
        (press.down, press.pull) = (false, None);
        let click = saw && !press.drags;
        let opened = field.is_some_and(|field| field.release(click));
        if opened {
            // Other letters stand here now, so the next click begins anew.
            self.press = None;
        }
        opened
    }

    /// Every row can stand elsewhere now, so nothing goes on from the last press.
    pub(crate) fn end(&mut self, field: Option<&mut Field>) {
        self.lift(false, field);
        self.press = None;
    }

    /// The pointer rests at this cell beyond the text, and it is time for the next rows.
    pub(crate) fn pulls(&mut self, ms: u64) -> Option<Cell> {
        let (cell, _) = self.press.as_mut()?.pull.take_if(|(_, due)| ms >= *due)?;
        Some(cell)
    }

    /// Selects up to this cell of a field. Beyond the rows in view, the next ones come. Says
    /// whether anything else is selected now.
    pub(crate) fn reach(
        &mut self,
        cell: Cell,
        ms: u64,
        rows: &[TextRow],
        field: Option<&mut Field>,
    ) -> bool {
        let (Some(press), Some(first), Some(last)) = (self.press, rows.first(), rows.last()) else {
            return false;
        };
        let y = i32::from(cell.1) + press.moved;
        let (to, times) = match rows.iter().rfind(|row| i32::from(row.y) <= y) {
            None => (Reach::Above, i32::from(first.y) - y),
            Some(_) if y > i32::from(last.y) => (Reach::Below, y - i32::from(last.y)),
            Some(row) => (Reach::Row(row.letter), 1),
        };
        let inside = matches!(to, Reach::Row(_));
        let col = cell.0.saturating_sub(first.start);
        // However much the pointer moves out there, the rows come at their own pace.
        if !inside
            && let Some((_, due)) = press.pull
            && ms < due
        {
            self.press = Some(Press {
                pull: Some((cell, due)),
                ..press
            });
            return false;
        }
        let Some(field) = field else {
            return false;
        };
        let mut changed = false;
        for _ in 0..times.min(MOST as i32) {
            changed |= field.drag(to, col);
        }
        self.press = Some(Press {
            pull: (changed && !inside).then_some((cell, ms + PACE)),
            ..press
        });
        changed
    }

    /// This is on the clipboard then, and within reach of Ctrl+Y.
    pub(super) fn copies(&mut self, cut: cursor::Cut) {
        self.taken = Some((format!("Copied {}", amount(cut.text())), false));
        self.copied = Some(cut.text().to_owned());
        (self.clip, self.cut) = (cut.clone(), cut);
    }

    /// Copying, and Esc on a selection, are the same in every field, so no part has keys for
    /// them. False when the key is about something else.
    pub(crate) fn key(&mut self, key: Key, field: Option<&mut Field>) -> bool {
        // Cmd+C leaves the selection. Ctrl+C ends it, and pressed again it does what it always
        // does.
        let stays = key.code == Code::Copy;
        let copies = stays || key.code == Code::Char('c') && key.ctrl && !key.alt;
        if !copies && key != Key::plain(Code::Esc) {
            return false;
        }
        let Some((field, cut)) = field.and_then(|field| {
            let cut = field.copy()?;
            Some((field, cut))
        }) else {
            return stays;
        };
        if !stays {
            field.let_go();
        }
        if copies {
            self.copies(cut);
        }
        true
    }

    /// Keeps what the field has cut since the last look. Says whether that goes on the clipboard.
    pub(crate) fn note_cut(&mut self, field: Option<&mut Field>) -> bool {
        let Some((cut, clip)) = field.and_then(Field::take_cut) else {
            return false;
        };
        let copies = clip.is_some();
        if let Some(clip) = clip {
            self.taken = Some((format!("Cut {}", amount(cut.text())), true));
            self.copied = Some(clip.text().to_owned());
            self.clip = clip;
        }
        self.cut = cut;
        copies
    }

    /// Gives a part what was cut or copied last, see [`puts_back`].
    pub(crate) fn lend(&self, part: &mut dyn Part) {
        part.lend(&self.cut, &self.clip);
    }

    /// The words about this field or a text to read, and their keys. They stand there while
    /// something is selected and right after it was copied or cut.
    pub(crate) fn foot(&self, field: Option<&Field>) -> Option<Foot> {
        let reads = self.reads();
        let says = Token::new(Tone::Text, self.says(field)?);
        // Copying and cutting stay where a finger is the only way to them. The names of their
        // keys go before the folder does.
        let key = |words, short| Token::new(Tone::Dim, words).or(20, short);
        let copy = key("Ctrl+C copy", "⌃C copy").or(55, "copy").tap(COPY);
        let drop = Token::new(Tone::Dim, "Esc deselect").or(10, "").tap(DROP);
        let (says, keys) = match (field.and_then(Field::selected), &self.taken) {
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

    /// A tap on one of those words does what this key does. None for any other tap.
    pub(crate) fn key_of(&mut self, tap: &str, arrived: u64) -> Option<Key> {
        let key = Key {
            ctrl: tap == BACK,
            ..Key::plain(match tap {
                COPY => Code::Copy,
                CUT => Code::Cut,
                DROP => Code::Esc,
                BACK => Code::Char('y'),
                ALL => Code::All,
                _ => return None,
            })
        };
        self.tapped = Some(arrived);
        Some(key)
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
                self.lift(true, (col, row), ms, arrived);
            }
            Input::Key(key) if self.reading_key(key, ms, arrived) => {}
            input => {
                let wheel = match input {
                    Input::Wheel { col, row, .. } => Some((col, row)),
                    _ => None,
                };
                match input {
                    // Without its button, the pointer only looks around. Nobody saw it go up.
                    Input::Point { col, row } => self.lift(false, (col, row), ms, arrived),
                    // What is selected of a text scrolls with it, and a drag goes on.
                    Input::Wheel { .. }
                        if self.selection.reading.is_some() || self.selection.is_down() => {}
                    Input::Focus(_)
                    | Input::Ink(_)
                    | Input::Paper(_)
                    | Input::NewColors
                    | Input::Pictures => {}
                    _ => {
                        // Whoever scrolls can still mean a highlight that went.
                        let lost = self.selection.lost.take().filter(|_| wheel.is_some());
                        self.end_press();
                        self.selection.taken = None;
                        self.selection.lost = lost;
                    }
                }
                if puts_back(&input) {
                    self.lend();
                }
                let click = matches!(input, Input::Tap { .. });
                self.take(input, ms, arrived, more);
                if click {
                    self.stale |= self.field().is_some_and(|field| field.release(true));
                }
                if let Some(cell) = wheel
                    && self.selection.is_growing()
                {
                    self.busy(ms, arrived);
                    self.follow(cell);
                }
            }
        }
        self.with_field(Selection::note_cut);
        self.effects
            .extend(self.selection.copied().map(Effect::Copy));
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

    /// What the selection does with that field.
    fn with_field<T>(&mut self, does: impl FnOnce(&mut Selection, Option<&mut Field>) -> T) -> T {
        let mut selection = std::mem::take(&mut self.selection);
        let done = does(&mut selection, self.field());
        self.selection = selection;
        done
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
        self.still_until = self.ms + if self.selection.is_down() { GRIP } else { HOLD };
    }

    /// Only a field takes a press at once. Anywhere else, the click waits for the button to go up.
    fn press(&mut self, cell: (u16, u16), ms: u64, arrived: u64) {
        self.lift(false, cell, ms, arrived);
        if self.is_foot(cell) && self.selection.taps_again(arrived) {
            return;
        }
        self.selection.lost = None;
        let waiting = self.waiting_at(cell, arrived);
        let last = self.selection.last_press(cell, arrived);
        let Some(mut waiting) = waiting else {
            return self.press_field(cell, last, ms, arrived);
        };
        // The press was on what the person saw. That can be the frame before this one.
        let frame = &self.frame;
        waiting.reading.take_if(|reading| !reading.follow(frame));
        let on = if waiting.words { On::Words } else { On::Button };
        // A click can close a page, and then other words stand here.
        let clicked = self.selection.clicked.as_ref();
        let same = matches!((clicked, &waiting.reading), (Some(a), Some(b)) if a.begins_as(b));
        let acts = waiting.target.is_some() || last.is_some_and(|last| last.acts || !same);
        let clicks = match last {
            Some(last) if !acts => last.clicks.saturating_add(1),
            _ => 1,
        };
        self.selection.press = Some(Press {
            clicks,
            down: true,
            acts,
            to: (clicks > 1).then_some(cell),
            ..Press::new(on, cell, arrived)
        });
        self.selection.waiting = Some(waiting);
        self.ms = ms;
        self.keep_still();
        if clicks > 1 {
            self.start_reading(ms, arrived);
            if let Some(reading) = &mut self.selection.reading {
                reading.grab(Grain::of_clicks(clicks));
                reading.show(&mut self.frame);
            }
        }
    }

    /// The field takes this as a whole click, and holds the place for a drag.
    fn press_field(&mut self, cell: (u16, u16), last: Option<Press>, ms: u64, arrived: u64) {
        self.clicks_elsewhere(self.aim(cell, arrived).as_ref().map(|(target, _)| target));
        self.selection.taken = None;
        if let Some(last) = last.filter(|last| last.on == On::Field) {
            self.busy(ms, arrived);
            if self.with_field(|own, field| own.grab(last, arrived, field)) {
                self.keep_still();
                self.stale = true;
                return;
            }
        }
        self.selection.beside = false;
        let (col, row) = cell;
        let tap = Input::Tap { col, row };
        self.take(tap, ms, arrived, &mut Vec::new().drain(..).peekable());
        if self.field().is_some_and(|field| field.is_held()) {
            self.catch_up();
            self.selection.hold(cell, arrived, &self.frame);
            self.keep_still();
        } else {
            self.selection.press = Some(Press::new(On::Button, cell, arrived));
        }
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
        let settled = targets.settled(hit.row, arrived) && targets.has_read(hit.row, arrived);
        let key = frame.rows[hit.row].key.clone();
        Some(((hit.which, key, hit.tap), settled))
    }

    /// Whether a click in this cell hits the same as in the frame that the person saw.
    pub(super) fn is_as_seen(&self, (col, row): (u16, u16), arrived: u64) -> bool {
        targets::hit(&self.frame, col, row).is_some_and(|hit| {
            let key = &self.frame.rows[hit.row].key;
            let seen = self.aim((col, row), arrived);
            seen.is_some_and(|((which, of, tap), _)| (which, &of, tap) == (hit.which, key, hit.tap))
        })
    }

    /// What a click in this cell waits for. A field takes it at once, and so does empty space.
    fn waiting_at(&self, cell: (u16, u16), arrived: u64) -> Option<Waiting> {
        let (frame, _) = self.seen(arrived);
        let (col, y) = cell;
        let hit = targets::hit(frame, col, y);
        // The next press closes the notice about a paste. On a button, the release does.
        if self.paste_notice.is_some() && hit.is_none() {
            return None;
        }
        if matches!(&hit, Some(hit) if Field::row_of(&hit.tap).is_some()) {
            return None;
        }
        // A click previews a link, but a drag still selects the surrounding sentence.
        let button = hit
            .as_ref()
            .is_some_and(|hit| hit.button && !crate::markdown::WebLink::is_tap(&hit.tap));
        // The space beside the words below a reply belongs to the reply, as the rows above do.
        let row = frame.at(col, y).map(|at| &frame.rows[at]);
        let composer = self.replies.open() && !self.replies.read_only();
        let beside =
            composer && row.is_some_and(|row| row.key == "buttons" && !reading::is_word(row, col));
        let reading = (!button && !beside).then(|| Reading::new(frame, cell));
        let reading = reading.flatten();
        if hit.is_none() && reading.is_none() {
            return None;
        }
        let aim = self.aim(cell, arrived);
        let settled = aim.as_ref().is_none_or(|(_, settled)| *settled);
        Some(Waiting {
            target: aim.map(|(target, _)| target),
            settled,
            words: reading.is_some(),
            reading,
        })
    }

    fn drag(&mut self, cell: (u16, u16), ms: u64, arrived: u64) {
        let press = self.selection.press.as_mut();
        let Some(press) = press.filter(|press| press.down && press.on != On::Button) else {
            return;
        };
        let begins = if press.on == On::Words {
            let (across, down) = (press.cell.0.abs_diff(cell.0), press.cell.1.abs_diff(cell.1));
            let late = arrived >= press.at + SLIP;
            // A click that slips has to open the row and must not copy a few letters of it. The
            // next row can begin right beside the pointer.
            let opens = matches!(&self.selection.waiting, Some(w) if w.target.is_some());
            let near = down == 0 || arrived < press.at + HOLD;
            let slips = opens && near && across <= 1;
            down > 1 || across > 3 || late && !slips && (down > 0 || across > 0)
        } else {
            press.leaves(cell, arrived)
        };
        let goes_on = press.selects();
        if !begins && !goes_on {
            return;
        }
        press.drags |= begins;
        let words = press.on == On::Words;
        // Rows can move under a pointer that rests. It still means the letter that it was on.
        let rests = press.to.replace(cell) == Some(cell);
        if words && !goes_on {
            self.start_reading(ms, arrived);
        } else {
            self.busy(ms, arrived);
            if rests && words {
                return;
            }
        }
        self.follow(cell);
    }

    /// Selects up to where the pointer is.
    fn follow(&mut self, cell: (u16, u16)) {
        match self.selection.press.map(|press| press.on) {
            Some(On::Field) => self.reach(cell),
            Some(On::Words) => self.read_to(cell),
            _ => {}
        }
    }

    /// From here on, something of the text under the press is selected, and nothing else is.
    fn start_reading(&mut self, ms: u64, arrived: u64) {
        self.busy(ms, arrived);
        for field in self.fields() {
            field.let_go();
        }
        // What was copied before is another matter.
        self.selection.taken = None;
        self.selection.lost = None;
        let waiting = self.selection.waiting.as_mut();
        self.selection.reading = waiting.and_then(|waiting| waiting.reading.take());
        self.stale = true;
    }

    /// Nothing of a text to read is selected any more. The frame stays the same otherwise, so a
    /// click that comes next still finds what the person saw, and lays out the rest.
    fn stop_reading(&mut self) {
        if self.selection.reading.take().is_some() {
            self.frame.rows.iter_mut().for_each(|r| r.selected = None);
        }
    }

    /// A click ends what is selected of a text to read, unless it is on the words about that.
    fn clicks_elsewhere(&mut self, target: Option<&Target>) {
        if !target.is_some_and(|(_, _, tap)| matches!(tap.0.as_str(), COPY | DROP)) {
            self.stop_reading();
        }
    }

    /// The button went up, and the pointer is here. When somebody `saw` that, it was a click, or
    /// the end of a drag.
    fn lift(&mut self, saw: bool, cell: (u16, u16), ms: u64, arrived: u64) {
        let Some(press) = self.selection.press.filter(|press| press.down) else {
            return;
        };
        if saw {
            self.busy(ms, arrived);
        }
        if press.on == On::Field {
            return self.let_up(saw);
        }
        self.selection.press = Some(Press {
            down: false,
            pull: None,
            ..press
        });
        let waiting = self.selection.waiting.take();
        self.ms = ms;
        self.keep_still();
        if press.selects() {
            self.stale = true;
            self.selection.taken = None;
            // While somebody holds the button for long, new rows can push the words away.
            let lost = || Some(self.selection.lost.as_ref()?.1.clone()).filter(|t| !t.is_empty());
            match self.selection.read().or_else(lost) {
                None => self.stop_reading(),
                Some(text) if saw => self.selection.copies(cursor::Cut::quote(text)),
                // Meanwhile, somebody may have copied something else.
                Some(_) => {}
            }
            return;
        }
        let Some(waiting) = waiting else {
            return;
        };
        // A hand slips on a row. Whoever slides off a button has changed their mind.
        let link = waiting
            .target
            .as_ref()
            .is_some_and(|(_, _, tap)| crate::markdown::WebLink::is_tap(tap));
        let (col, row) = if press.on == On::Button || link {
            cell
        } else {
            press.cell
        };
        // A row that came under the pointer meanwhile is not what the person aimed at. A frame
        // that was on its way can have moved it, and a quick click still finds it.
        let quick = arrived < press.at + HOLD;
        let same = |at| self.aim((col, row), at).map(|(target, _)| target) == waiting.target;
        let there = same(arrived);
        if !(there && (saw || quick) || quick && same(press.at)) {
            return;
        }
        self.clicks_elsewhere(waiting.target.as_ref());
        // After a click on words that open nothing, a second one still finds the same word.
        if waiting.target.is_some() {
            self.selection.taken = None;
        }
        // Holding the button down gives nobody the time to read what the press was on.
        let late = there && waiting.settled;
        let arrived = if late { arrived } else { press.at };
        let mut nothing = Vec::new();
        let more = &mut nothing.drain(..).peekable();
        self.take(Input::Tap { col, row }, ms, arrived, more);
        self.selection.clicked = waiting.reading;
        self.stale |= self.field().is_some_and(|field| field.release(true));
    }

    fn let_up(&mut self, saw: bool) {
        if self.selection.is_down() {
            self.stale |= self.with_field(|own, field| own.lift(saw, field));
            self.keep_still();
        }
    }

    /// Every row can stand elsewhere now, so nothing goes on from the last press.
    pub(super) fn end_press(&mut self) {
        self.stop_reading();
        self.let_up(false);
        (self.selection.press, self.selection.waiting) = (None, None);
        self.selection.lost = None;
    }

    /// The pane has another size, and its text other rows. So a highlight goes away by itself.
    pub(super) fn resized(&mut self) {
        // Whoever drags the edge of a window changes its size many times.
        let lost = match self.selection.read() {
            Some(text) => Some((None, text)),
            None => self.selection.lost.take(),
        };
        self.end_press();
        self.selection.lost = lost;
    }

    /// Another frame has the same text. What is selected of it stays, unless other words came.
    /// Says whether the last row is still about what was selected before: it ended, or an age at
    /// the end of a row got longer.
    pub(super) fn reread(&mut self) -> bool {
        let count = |selection: &Selection| Some(amount(&selection.read()?));
        let counted = count(&self.selection);
        let frame = &mut self.frame;
        if let Some(waiting) = &mut self.selection.waiting {
            waiting.reading.take_if(|reading| !reading.follow(frame));
        }
        let reading = &mut self.selection.reading;
        let gone = reading.take_if(|reading| !reading.follow(frame));
        if let Some(reading) = reading {
            reading.show(frame);
        }
        // Nobody misses an empty highlight.
        let Some(gone) = gone.filter(Reading::selects) else {
            return count(&self.selection) != counted;
        };
        self.selection.lost = Some((None, gone.text()));
        true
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
        let reading = self.selection.reading.as_ref();
        let most = reading.map_or(0, |reading| reading.scrolls(&self.frame).min(MOST)) as i32;
        let mut pull = None;
        if beyond != 0 && most != 0 && !feed && self.panel.is_none() {
            // However much the pointer moves out there, the rows come at their own pace.
            if let Some((_, due)) = press.pull.filter(|(_, due)| self.ms < *due) {
                pull = Some((cell, due));
            } else {
                let (col, row) = press.cell;
                let by = beyond.clamp(-most, most) as i16;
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
            // The last row says how much that is.
            self.stale |= reading.reach(to);
            reading.show(&mut self.frame);
        }
    }

    /// Copying, and Esc on what is selected of a text to read, come before the keys of a page.
    /// While somebody dictates, Esc and Ctrl+C are about the voice.
    fn reading_key(&mut self, key: Key, ms: u64, arrived: u64) -> bool {
        let stays = key.code == Code::Copy;
        let copies = stays || key.code == Code::Char('c') && key.ctrl && !key.alt;
        let ours = copies || key == Key::plain(Code::Esc);
        // A key that was on its way when the highlight went is still about that. It must not clear
        // or close anything.
        let lost = self.selection.lost.take();
        let lost = lost.filter(|(since, _)| since.is_none_or(|ms| arrived < ms + LOST));
        if !ours || self.selection.reading.is_none() && lost.is_none() || self.speaks() {
            return false;
        }
        (self.ms, self.last_key) = (ms, arrived);
        self.selection.taken = None;
        let lost = lost.map(|(_, text)| text).filter(|text| !text.is_empty());
        if copies && let Some(text) = self.selection.read().or(lost) {
            self.selection.copies(cursor::Cut::quote(text));
        }
        if !stays {
            self.end_press();
        }
        self.keep_still();
        (self.touched, self.quitting, self.stale) = (true, false, true);
        true
    }

    fn reach(&mut self, cell: Cell) {
        let (ms, rows) = (self.ms, text_rows(&self.frame));
        self.stale |= self.with_field(|own, field| own.reach(cell, ms, &rows, field));
    }

    pub(super) fn pull(&mut self) {
        if let Some(cell) = self.selection.pulls(self.ms) {
            self.catch_up();
            self.keep_still();
            self.follow(cell);
        }
    }

    /// While somebody dictates, Esc and Ctrl+C are about the voice.
    pub(super) fn selection_key(&mut self, input: &Input) -> bool {
        let Input::Key(key) = input else {
            return false;
        };
        if self.speaks() || !self.field().is_some_and(|field| field.selected().is_some()) {
            return self.selection.key(*key, None);
        }
        let took = self.with_field(|own, field| own.key(*key, field));
        if took {
            self.still_until = self.ms + HOLD;
            (self.touched, self.quitting) = (true, false);
        }
        took
    }

    /// Somebody dictates, so the row below the text is about that.
    fn speaks(&self) -> bool {
        if self.replies.open() {
            return self.replies.voice.is_open();
        }
        matches!(self.focus, Which::Prompt | Which::Queue)
            && self.parts[self.focus as usize].is_busy()
    }

    /// Whether Esc is about what is selected, and not about the page.
    pub(super) fn esc_deselects(&mut self) -> bool {
        let marks = |field: &mut Field| field.selected().is_some();
        !self.speaks() && (self.selection.reads() || self.field().is_some_and(marks))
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
        self.selection.foot(field.as_deref())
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
        let Some(key) = self.selection.key_of(tap, arrived) else {
            return false;
        };
        // Whoever taps a word that went away meanwhile must not close anything with Esc.
        let ours = self.reading_key(key, self.ms, arrived) || self.selection_key(&Input::Key(key));
        if !ours && key.code != Code::Esc {
            if puts_back(&Input::Key(key)) {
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

    /// Gives every field what was cut. Outside of a field, Ctrl+Y and a paste go to the prompt,
    /// too.
    fn lend(&mut self) {
        let own = &self.selection;
        self.parts.iter_mut().for_each(|part| own.lend(&mut **part));
        if let Some(field) = self.replies.field() {
            field.lend(&own.cut, &own.clip);
        }
    }
}
