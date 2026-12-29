// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [screen.select] Selecting, copying, and cutting in the text field with the cursor. It works
//! the same in every part, and a part only gives out its field in [`Part::field`].
//!
//! A press reaches the part as a whole click. When that puts the text cursor under the pointer,
//! the field holds the place, and a drag goes on from there.
//!
//! [`Selection`] has the rules for one field, wherever it stands. The question below a session has
//! the same ones, see [`crate::queue::below`]. This screen adds which part has the field, and what
//! waits while somebody works with the text.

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

type Cell = (u16, u16);

#[derive(Debug, Default)]
pub(crate) struct Selection {
    /// What any field cut or copied last. Ctrl+Y puts it into each of them.
    cut: cursor::Cut,
    /// What went to the clipboard last, for when it comes back as a paste.
    clip: cursor::Cut,
    press: Option<Press>,
    /// The press was on empty space, so the cursor stands at the end of the text instead of
    /// under the pointer.
    beside: bool,
    /// What the last copy or cut took, until the person goes on, and whether Ctrl+Y brings it back
    /// to where it was.
    taken: Option<(String, bool)>,
    /// What the terminal has to put on the clipboard now.
    copied: Option<String>,
    /// When the words about a selection were tapped last.
    tapped: Option<u64>,
}

/// The left button went down in a field.
#[derive(Debug, Clone, Copy)]
struct Press {
    at: u64,
    cell: Cell,
    clicks: u8,
    down: bool,
    /// The pointer went on, so this is not a click.
    drags: bool,
    /// How many rows further down the text stands since the part took the click, which can close
    /// a list. The pointer goes on from the letter that it was on.
    moved: i32,
    /// Where the pointer rests beyond the text, and when the next rows come.
    pull: Option<(Cell, u64)>,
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
    pub(super) fn wake_at(&self) -> Option<u64> {
        Some(self.press?.pull?.1)
    }

    fn is_down(&self) -> bool {
        self.press.is_some_and(|press| press.down)
    }

    /// The button is down, or somebody has just copied or cut.
    pub(super) fn goes_on(&self) -> bool {
        self.taken.is_some() || self.is_down()
    }

    /// What stands beside a field: how much of it is selected, or what was copied or cut.
    pub(super) fn says(&self, field: &Field) -> Option<String> {
        if let Some((words, _)) = &self.taken {
            return Some(words.clone());
        }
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
    pub(crate) fn taps_again(&mut self, arrived: u64) -> bool {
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

    /// Whether this press comes right after another one at the same place.
    pub(crate) fn presses_again(&self, cell: Cell, arrived: u64) -> bool {
        self.press.is_some_and(|last| {
            let near = last.cell.1 == cell.1 && last.cell.0.abs_diff(cell.0) <= 1;
            near && arrived < last.at + HOLD
        })
    }

    /// The second press at one place takes the word there, and the third one the line. False
    /// without a field that the first one held.
    pub(crate) fn grab(&mut self, arrived: u64, field: Option<&mut Field>) -> bool {
        let (Some(last), Some(field)) = (self.press, field) else {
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
            drags: false,
            ..last
        });
        true
    }

    /// The next press begins anew.
    pub(crate) fn begin(&mut self) {
        (self.press, self.beside) = (None, false);
    }

    /// A press has put the cursor into a field, and this is the frame since. A drag goes on from
    /// there.
    pub(crate) fn hold(&mut self, cell: Cell, arrived: u64, frame: &Frame) {
        let typed = frame.rows.iter().find(|row| row.cursor.is_some());
        let moved = typed.map_or(0, |typed| i32::from(typed.y) - i32::from(cell.1));
        self.press = Some(Press {
            at: arrived,
            cell,
            clicks: 1,
            down: true,
            drags: false,
            moved: if self.beside { 0 } else { moved },
            pull: None,
        });
    }

    /// The pointer is here with its button down. Says whether that is a drag. The pointer may
    /// slip a little during a click.
    pub(crate) fn drags(&mut self, cell: Cell, arrived: u64) -> bool {
        let Some(press) = self.press.as_mut().filter(|press| press.down) else {
            return false;
        };
        let across = press.cell.0.abs_diff(cell.0);
        press.drags |=
            press.cell.1 != cell.1 || across > 1 || across == 1 && arrived >= press.at + SLIP;
        press.drags
    }

    /// The button went up. When somebody `saw` that at the place of the press, it was a click,
    /// which opens a folded paste. Says whether it did.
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
    pub(crate) fn pulls(&self, ms: u64) -> Option<Cell> {
        let (cell, due) = self.press?.pull?;
        (ms >= due).then_some(cell)
    }

    /// Selects up to this cell. Beyond the rows in view, the next ones come. Says whether anything
    /// else is selected now.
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
        for _ in 0..times.min(MOST) {
            changed |= field.drag(to, col);
        }
        self.press = Some(Press {
            pull: (changed && !inside).then_some((cell, ms + PACE)),
            ..press
        });
        changed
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
            self.taken = Some((format!("Copied {}", amount(cut.text())), false));
            self.copied = Some(cut.text().to_owned());
            (self.clip, self.cut) = (cut.clone(), cut);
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

    /// The words about this field and their keys, while something is selected and right after it
    /// was copied or cut.
    pub(crate) fn foot(&self, field: &Field) -> Option<Foot> {
        let says = Token::new(Tone::Text, self.says(field)?);
        let (says, keys) = if let Some(text) = field.selected() {
            // Both stay where a finger is the only way to them. The names of their keys go
            // before the folder does.
            let keys = vec![
                Token::new(Tone::Dim, "Ctrl+C copy")
                    .or(20, "⌃C copy")
                    .or(55, "copy")
                    .tap(COPY),
                Token::new(Tone::Dim, "Ctrl+X cut")
                    .or(20, "⌃X cut")
                    .or(55, "cut")
                    .tap(CUT),
                Token::new(Tone::Dim, "Esc deselect").or(10, "").tap(DROP),
            ];
            (says.or(50, amount(text)), keys)
        } else {
            match self.taken {
                Some((_, true)) => {
                    let back = Token::new(Tone::Dim, "Ctrl+Y put back").or(20, "⌃Y put back");
                    (says, vec![back.tap(BACK)])
                }
                Some(_) => (says, Vec::new()),
                None => (says.or(20, "⌃A again: all").or(60, "").tap(ALL), Vec::new()),
            }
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
            Input::Release { .. } => {
                if self.selection.is_down() {
                    self.busy(ms, arrived);
                    self.lift(true);
                }
            }
            input => {
                match input {
                    // Without its button, the pointer only looks around. Nobody saw it go up.
                    Input::Point { .. } => self.lift(false),
                    Input::Focus(_)
                    | Input::Ink(_)
                    | Input::Paper(_)
                    | Input::NewColors
                    | Input::Pictures => {}
                    _ => {
                        self.end_press();
                        self.selection.moves_on();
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
            }
        }
        self.with_field(Selection::note_cut);
        self.effects
            .extend(self.selection.copied().map(Effect::Copy));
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
        self.still_until = ms + HOLD;
        (self.touched, self.quitting) = (true, false);
    }

    /// A press does at once what a click does there, because not every terminal says when the
    /// button goes up.
    fn press(&mut self, cell: Cell, ms: u64, arrived: u64) {
        self.lift(false);
        self.selection.moves_on();
        if self.paste_notice.is_none() && self.selection.presses_again(cell, arrived) {
            self.busy(ms, arrived);
            if self.with_field(|own, field| own.grab(arrived, field)) {
                self.stale = true;
                return;
            }
        }
        self.selection.begin();
        let (col, row) = cell;
        let tap = Input::Tap { col, row };
        self.take(tap, ms, arrived, &mut Vec::new().drain(..).peekable());
        if !self.field().is_some_and(|field| field.is_held()) {
            return;
        }
        self.catch_up();
        self.selection.hold(cell, arrived, &self.frame);
    }

    fn drag(&mut self, cell: Cell, ms: u64, arrived: u64) {
        if self.selection.drags(cell, arrived) {
            self.busy(ms, arrived);
            self.reach(cell);
        }
    }

    fn lift(&mut self, saw: bool) {
        self.stale |= self.with_field(|own, field| own.lift(saw, field));
    }

    pub(super) fn end_press(&mut self) {
        self.with_field(Selection::end);
    }

    fn reach(&mut self, cell: Cell) {
        let (ms, rows) = (self.ms, text_rows(&self.frame));
        self.stale |= self.with_field(|own, field| own.reach(cell, ms, &rows, field));
    }

    pub(super) fn pull(&mut self) {
        if let Some(cell) = self.selection.pulls(self.ms) {
            self.catch_up();
            self.still_until = self.ms + HOLD;
            self.reach(cell);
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

    /// The last row while something is selected, and right after it was copied or cut.
    pub(super) fn selection_foot(&mut self) -> Option<Foot> {
        let elsewhere = self.help.is_some() || self.replies.open() || self.folded(self.focus);
        if elsewhere || self.speaks() {
            return None;
        }
        let field = self.parts[self.focus as usize].field()?;
        self.selection.foot(field)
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
        if !self.selection_key(&Input::Key(key)) && key.code != Code::Esc {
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
