// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [screen.select] Selecting, copying, and cutting in the text field with the cursor. It works
//! the same in every part, and a part only gives out its field in [`Part::field`].
//!
//! A press reaches the part as a whole click. When that puts the text cursor under the pointer,
//! the field holds the place, and a drag goes on from there.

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

#[derive(Debug, Default)]
pub(super) struct Selection {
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
    /// When the words about a selection were tapped last.
    tapped: Option<u64>,
}

/// The left button went down in a field.
#[derive(Debug, Clone, Copy)]
struct Press {
    at: u64,
    cell: (u16, u16),
    clicks: u8,
    down: bool,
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

    /// The button is down, or somebody has just copied or cut.
    pub(super) fn goes_on(&self) -> bool {
        self.taken.is_some() || self.press.is_some_and(|press| press.down)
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
            Input::Release { .. } => {
                if self.selection.press.is_some_and(|press| press.down) {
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
                        self.selection.taken = None;
                    }
                }
                let puts_back = match &input {
                    Input::Key(key) => key.ctrl && key.code == Code::Char('y'),
                    input => matches!(input, Input::Paste(_) | Input::PasteStopped(_)),
                };
                if puts_back {
                    self.lend();
                }
                let click = matches!(input, Input::Tap { .. });
                self.take(input, ms, arrived, more);
                if click {
                    self.stale |= self.field().is_some_and(|field| field.release(true));
                }
            }
        }
        if let Some((cut, clip)) = self.field().and_then(Field::take_cut) {
            if let Some(clip) = clip {
                self.selection.taken = Some((format!("Cut {}", amount(cut.text())), true));
                self.effects.push(Effect::Copy(clip.text().to_owned()));
                self.selection.clip = clip;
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
        self.still_until = ms + HOLD;
        (self.touched, self.quitting) = (true, false);
    }

    /// A press does at once what a click does there, because not every terminal says when the
    /// button goes up.
    fn press(&mut self, cell: (u16, u16), ms: u64, arrived: u64) {
        self.lift(false);
        self.selection.taken = None;
        let again = self.selection.press.take().filter(|last| {
            let near = last.cell.1 == cell.1 && last.cell.0.abs_diff(cell.0) <= 1;
            near && arrived < last.at + HOLD && self.paste_notice.is_none()
        });
        if let Some(last) = again {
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
            drags: false,
            moved: if self.selection.beside { 0 } else { moved },
            pull: None,
        });
    }

    fn drag(&mut self, cell: (u16, u16), ms: u64, arrived: u64) {
        let Some(press) = self.selection.press.as_mut().filter(|press| press.down) else {
            return;
        };
        let across = press.cell.0.abs_diff(cell.0);
        press.drags |=
            press.cell.1 != cell.1 || across > 1 || across == 1 && arrived >= press.at + SLIP;
        if press.drags {
            self.busy(ms, arrived);
            self.reach(cell);
        }
    }

    /// The button went up. When somebody `saw` that at the place of the press, it was a click,
    /// which opens a folded paste.
    fn lift(&mut self, saw: bool) {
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
    }

    /// Every row can stand elsewhere now, so nothing goes on from the last press.
    pub(super) fn end_press(&mut self) {
        self.lift(false);
        self.selection.press = None;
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
        if let Some((cell, due)) = self.selection.press.and_then(|press| press.pull)
            && self.ms >= due
        {
            self.catch_up();
            self.still_until = self.ms + HOLD;
            self.reach(cell);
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
            self.selection.taken = Some((format!("Copied {}", amount(cut.text())), false));
            self.effects.push(Effect::Copy(cut.text().to_owned()));
            (self.selection.clip, self.selection.cut) = (cut.clone(), cut);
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
        let elsewhere = self.help.is_some() || self.replies.open() || self.folded(self.focus);
        if elsewhere || self.speaks() {
            return None;
        }
        let field = self.parts[self.focus as usize].field()?;
        let says = Token::new(Tone::Text, self.selection.says(field)?);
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
            match self.selection.taken {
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
        if !self.selection_key(&Input::Key(key)) && key.code != Code::Esc {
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

    /// Gives every field what was cut. Outside of a field, Ctrl+Y and a paste go to the prompt,
    /// too.
    fn lend(&mut self) {
        let own = &mut self.selection;
        let (cut, clip) = (std::mem::take(&mut own.cut), std::mem::take(&mut own.clip));
        self.fields().for_each(|field| field.lend(&cut, &clip));
        (self.selection.cut, self.selection.clip) = (cut, clip);
    }
}
