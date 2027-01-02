// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What a terminal sends: keys, pasted text, taps, the wheel, and its own colors.
//!
//! Bytes may arrive in any pieces. The parser never fails: what it doesn't know, it drops,
//! so a reply from the terminal never ends up in the prompt.

use crate::theme::Rgb;
use crate::view::{Code, Key};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Key(Key),
    /// Pasted text, with `\n` between its lines and no other control characters but tabs.
    Paste(String),
    /// Show what arrived during the paste and keep taking text until it ends.
    PasteStopped(String),
    /// The closing marker arrived after a pause.
    PasteEnd,
    /// A whole click or tap, in cells from the top left corner.
    Tap {
        col: u16,
        row: u16,
    },
    /// The left button went down here.
    Press {
        col: u16,
        row: u16,
    },
    /// The pointer came to this cell with the left button down.
    Drag {
        col: u16,
        row: u16,
    },
    /// The left button went up here.
    Release {
        col: u16,
        row: u16,
    },
    /// The pointer came to this cell. No button is down.
    Point {
        col: u16,
        row: u16,
    },
    /// The wheel or a finger moved the rows under this cell by one. Down is positive.
    Wheel {
        by: i16,
        col: u16,
        row: u16,
    },
    /// The person works in this terminal, or somewhere else.
    Focus(bool),
    /// The terminal's own color for text.
    Ink(Rgb),
    /// The terminal's own background.
    Paper(Rgb),
    /// The terminal changed between light and dark. Its colors have to be asked for again.
    NewColors,
    /// The terminal shows pictures.
    Pictures,
}

/// Longer than any prompt that the daemon takes.
const LONGEST_PASTE: usize = 8 * 1024 * 1024;
/// Longer than any sequence a terminal sends. Beyond this, the end was lost.
const LONGEST_SEQUENCE: usize = 64 * 1024;
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";
const KITTY_ESC: &[u8] = b"\x1b[27u";

#[derive(Debug, Default)]
pub struct Parser {
    /// The start of a sequence that hasn't ended.
    part: Vec<u8>,
    began: Option<u64>,
    paste: Option<Vec<u8>>,
    late: Option<Late>,
}

/// A marker may still finish after a timeout. Both start with Esc [ 2 0.
#[derive(Debug)]
struct Late {
    seen: Vec<u8>,
    /// The marker began during a paste, even if Esc has since ended it.
    in_paste: bool,
}

/// What the start of the bytes turned out to be.
enum Step {
    /// The sequence goes on in bytes that haven't arrived.
    More,
    /// This many bytes, and what they mean, if anything.
    Took(usize, Option<Input>),
    /// Pasted text begins after this many bytes.
    Paste(usize),
}

impl Parser {
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<Input>) {
        self.feed_at(bytes, out, 0);
    }

    /// Only the first input can have begun in an earlier read. Return its arrival time.
    pub(crate) fn feed_at(&mut self, bytes: &[u8], out: &mut Vec<Input>, arrived: u64) -> u64 {
        let mut first = arrived;
        let mut began = self.began.take();
        self.part.extend_from_slice(bytes);
        if let Some(late) = self.late.take() {
            for marker in [PASTE_START, PASTE_END] {
                let Some(rest) = marker.strip_prefix(late.seen.as_slice()) else {
                    continue;
                };
                if self.part.len() < rest.len() && rest.starts_with(&self.part) {
                    self.late = Some(late);
                    return first;
                }
                if self.part.starts_with(rest) {
                    self.part.drain(..rest.len());
                    if marker == PASTE_START {
                        self.paste = Some(Vec::new());
                    } else {
                        out.push(Input::PasteEnd);
                    }
                    break;
                }
            }
        }
        let mut bytes = std::mem::take(&mut self.part);
        loop {
            if let Some(paste) = &mut self.paste {
                // Keep a possible marker apart from the text. Even when the buffer is full,
                // we must read through the end before a carriage return can mean Enter.
                let end = find(&bytes, PASTE_END);
                let at = end.unwrap_or_else(|| {
                    let tail = bytes.len().saturating_sub(PASTE_END.len() - 1);
                    (tail..bytes.len())
                        .find(|&i| {
                            PASTE_END.starts_with(&bytes[i..]) || KITTY_ESC.starts_with(&bytes[i..])
                        })
                        .unwrap_or(bytes.len())
                });
                paste.extend_from_slice(&bytes[..at.min(LONGEST_PASTE - paste.len())]);
                if end.is_none() {
                    self.part = bytes.split_off(at);
                    return first;
                }
                bytes = bytes.split_off(at + PASTE_END.len());
                self.end_paste(out);
            }
            let mut at = 0;
            loop {
                if at == bytes.len() {
                    return first;
                }
                match step(&bytes[at..]) {
                    Step::More => {
                        if bytes.len() - at <= LONGEST_SEQUENCE {
                            self.part = bytes.split_off(at);
                            self.began = began.or(Some(arrived));
                        }
                        return first;
                    }
                    Step::Took(n, input) => {
                        if let Some(start) = began.take()
                            && input.is_some()
                        {
                            first = start;
                        }
                        at += n;
                        out.extend(input);
                    }
                    Step::Paste(n) => {
                        began = None;
                        bytes.drain(..at + n);
                        self.paste = Some(Vec::new());
                        break;
                    }
                }
            }
        }
    }

    /// Something began that hasn't ended. Call [`Parser::settle`] when nothing follows.
    pub fn waiting(&self) -> bool {
        !self.part.is_empty() || self.pasting()
    }

    /// Pasted text is still arriving, which may take longer than one key.
    pub fn pasting(&self) -> bool {
        self.paste.is_some()
    }

    /// [screen.letters] A partial opening marker can span both sides of a
    /// timeout. Keep its destination only while the next bytes fit the marker.
    pub(crate) fn continues_paste(&self, next: &[u8]) -> bool {
        if self.pasting() {
            return true;
        }
        let seen = self
            .late
            .as_ref()
            .map_or(&[][..], |late| late.seen.as_slice());
        if seen.is_empty() && self.part.is_empty() {
            return false;
        }
        PASTE_START
            .strip_prefix(seen)
            .and_then(|rest| rest.strip_prefix(self.part.as_slice()))
            .is_some_and(|rest| rest.starts_with(next) || next.starts_with(rest))
    }

    /// Escape in a block of pasted text belongs to the text. Only a separate key can
    /// interrupt it. A partial marker gets the same time as the paste itself.
    pub(crate) fn wait_for_paste(&self, last: &[u8]) -> bool {
        if let Some(late) = &self.late {
            return late.in_paste;
        }
        (self.pasting() && last != b"\x1b" && last != KITTY_ESC)
            || (self.part.len() > 1 && self.marker().is_some())
    }

    fn marker(&self) -> Option<&'static [u8]> {
        [PASTE_START, PASTE_END]
            .into_iter()
            .find(|m| m.starts_with(&self.part))
    }

    /// The input ended. A lone Esc was the Esc key, but a cut marker isn't Alt+[.
    pub fn settle(&mut self, out: &mut Vec<Input>) {
        self.settle_after_pause(out, false);
    }

    pub(crate) fn settle_after_pause(&mut self, out: &mut Vec<Input>, stopped: bool) {
        self.began = None;
        if let Some(mut late) = self.late.take() {
            if late.in_paste {
                // Only the next byte can tell a closing marker from text after Esc.
                // Keep the possible suffix intact so a mismatch types it all.
                self.late = Some(late);
                return;
            }
            // Show what was typed, but still recognize a marker if it finishes later.
            late.seen.extend_from_slice(&self.part);
            self.feed(&[], out);
            self.late = Some(late);
            return;
        }
        if !self.part.is_empty() && self.marker().is_some() {
            self.late = Some(Late {
                seen: self.part.clone(),
                in_paste: self.pasting() || stopped,
            });
        }
        if self.pasting() {
            self.part.clear();
            self.end_paste(out);
            return;
        }
        match std::mem::take(&mut self.part).as_slice() {
            [0x1b] => out.push(Input::Key(Key::plain(Code::Esc))),
            [0x1b, c @ 0x20..=0x7e] if *c != b'[' => out.push(Input::Key(Key {
                alt: true,
                ..Key::plain(Code::Char(char::from(*c)))
            })),
            _ => {}
        }
    }

    fn end_paste(&mut self, out: &mut Vec<Input>) {
        if let Some(bytes) = self.paste.take() {
            out.push(Input::Paste(clean(&String::from_utf8_lossy(&bytes))));
        }
    }
}

/// Terminals send a pasted line end as a carriage return, and a paste may hold anything.
fn clean(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

fn find(bytes: &[u8], what: &[u8]) -> Option<usize> {
    bytes.windows(what.len()).position(|w| w == what)
}

fn step(bytes: &[u8]) -> Step {
    match bytes {
        [0x1b] => Step::More,
        [0x1b, b'[', rest @ ..] => csi(rest),
        [0x1b, b'O', rest @ ..] => match rest.first() {
            None => Step::More,
            Some(b'M') => Step::Took(3, key(Code::Enter, 0)),
            Some(c) => Step::Took(3, arrow(*c, 0)),
        },
        [0x1b, b']' | b'_' | b'P' | b'^' | b'X', rest @ ..] => string(bytes[1], rest),
        // Esc twice is two presses of Esc, or Esc and then a sequence.
        [0x1b, 0x1b, ..] => Step::Took(1, key(Code::Esc, 0)),
        [0x1b, rest @ ..] => match plain(rest) {
            Step::Took(n, Some(Input::Key(k))) => {
                Step::Took(n + 1, Some(Input::Key(Key { alt: true, ..k })))
            }
            Step::Took(n, input) => Step::Took(n + 1, input),
            other => other,
        },
        _ => plain(bytes),
    }
}

const SHIFT: u16 = 1;
const ALT: u16 = 2;
const CTRL: u16 = 4;
const COMMAND: u16 = 8;
/// Command, hyper, and meta.
const OTHERS: u16 = COMMAND | 16 | 32;

fn key(code: Code, mods: u16) -> Option<Input> {
    let (code, mods) = match (code, mods) {
        // Many terminals copy and cut with these, because Ctrl+C has another meaning.
        (Code::Char('c'), m) if m == CTRL | SHIFT => (Code::Copy, 0),
        (Code::Char('x'), m) if m == CTRL | SHIFT => (Code::Cut, 0),
        _ if mods & !SHIFT == COMMAND => edits(code, mods & SHIFT)?,
        _ if mods & OTHERS != 0 => return None,
        _ => (code, mods),
    };
    Some(Input::Key(Key {
        code,
        ctrl: mods & CTRL != 0,
        alt: mods & ALT != 0,
        shift: mods & SHIFT != 0,
    }))
}

/// What Command does with a key while a person edits text on a Mac, if the terminal passes it on.
/// Everything else that Command does belongs to the terminal.
fn edits(code: Code, shift: u16) -> Option<(Code, u16)> {
    Some(match code {
        Code::Char('a') if shift == 0 => (Code::All, 0),
        Code::Char('c') if shift == 0 => (Code::Copy, 0),
        Code::Char('x') if shift == 0 => (Code::Cut, 0),
        Code::Char('z') => (Code::Undo, shift),
        Code::Left => (Code::Home, shift),
        Code::Right => (Code::End, shift),
        Code::Up => (Code::Home, CTRL | shift),
        Code::Down => (Code::End, CTRL | shift),
        Code::Backspace => (Code::Erase, 0),
        _ => return None,
    })
}

/// One letter or control byte.
fn plain(bytes: &[u8]) -> Step {
    let first = bytes[0];
    let code = match first {
        b'\r' => key(Code::Enter, 0),
        b'\t' => key(Code::Tab, 0),
        0x08 | 0x7f => key(Code::Backspace, 0),
        1..=26 => key(Code::Char(char::from(first - 1 + b'a')), CTRL),
        0..=0x1f => None,
        0x20..=0x7e => key(Code::Char(char::from(first)), 0),
        0x80.. => {
            let length = match first {
                0xc2..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf4 => 4,
                _ => return Step::Took(1, None),
            };
            let letter = &bytes[..length.min(bytes.len())];
            return match std::str::from_utf8(letter) {
                Ok(text) => {
                    let letter = text.chars().next().filter(|c| !c.is_control());
                    Step::Took(length, letter.and_then(|c| key(Code::Char(c), 0)))
                }
                // `error_len` is absent when the letter could still be completed.
                Err(e) if e.error_len().is_none() && bytes.len() < length => Step::More,
                Err(e) => Step::Took(e.error_len().unwrap_or(1).max(1), None),
            };
        }
    };
    Step::Took(1, code)
}

fn arrow(last: u8, mods: u16) -> Option<Input> {
    let code = match last {
        b'A' => Code::Up,
        b'B' => Code::Down,
        b'C' => Code::Right,
        b'D' => Code::Left,
        b'H' => Code::Home,
        b'F' => Code::End,
        b'Q' => Code::F2,
        b'S' => Code::F4,
        _ => return None,
    };
    key(code, mods)
}

/// `Esc [`, numbers, and a last letter.
fn csi(rest: &[u8]) -> Step {
    let Some(end) = rest.iter().position(|b| !(0x20..=0x3f).contains(b)) else {
        return Step::More;
    };
    let (numbers, last) = (&rest[..end], rest[end]);
    let took = end + 3;
    if !(0x40..=0x7e).contains(&last) {
        // A new sequence or a control byte came before this one ended.
        return Step::Took(took - 1, None);
    }
    if last == b'M' && numbers.is_empty() {
        // The old form of a click has three more bytes, and nobody asked for it.
        return if rest.len() < end + 4 {
            Step::More
        } else {
            Step::Took(took + 3, None)
        };
    }
    let text = std::str::from_utf8(numbers).unwrap_or_default();
    // Each field may hold more numbers after a colon.
    let field = |i: usize, sub: usize| -> Option<u32> {
        text.trim_start_matches(['<', '?', '>', '='])
            .split(';')
            .nth(i)?
            .split(':')
            .nth(sub)?
            .parse()
            .ok()
    };
    // One more than the bits, or absent. Caps Lock and Num Lock are the two highest.
    let mods = u16::try_from(field(1, 0).unwrap_or(1).saturating_sub(1)).unwrap_or(OTHERS);
    let released = field(1, 1) == Some(3);
    let input = match last {
        b'M' | b'm' if text.starts_with('<') => {
            pointer(field(0, 0), field(1, 0), field(2, 0), last == b'm')
        }
        b'n' if text == "?997;1" || text == "?997;2" => Some(Input::NewColors),
        b'I' | b'O' if text.is_empty() => Some(Input::Focus(last == b'I')),
        _ if released || text.starts_with(['<', '?', '>', '=']) => None,
        b'Z' => key(Code::Tab, SHIFT),
        b'u' => named(
            field(0, 0).unwrap_or(0),
            field(0, 1),
            field(0, 2),
            mods & 0x3f,
        ),
        b'~' => match field(0, 0) {
            Some(200) => return Step::Paste(took),
            Some(201) if text == "201" => Some(Input::PasteEnd),
            Some(1 | 7) => key(Code::Home, mods & 0x3f),
            Some(4 | 8) => key(Code::End, mods & 0x3f),
            Some(3) => key(Code::Delete, mods & 0x3f),
            Some(5) => key(Code::PageUp, mods & 0x3f),
            Some(6) => key(Code::PageDown, mods & 0x3f),
            Some(12) => key(Code::F2, mods & 0x3f),
            Some(14) => key(Code::F4, mods & 0x3f),
            Some(17) => key(Code::F6, mods & 0x3f),
            Some(24) => key(Code::F12, mods & 0x3f),
            // Another way to send a key with its modifiers.
            Some(27) => named(field(2, 0).unwrap_or(0), None, None, mods & 0x3f),
            _ => None,
        },
        _ => arrow(last, mods & 0x3f),
    };
    Step::Took(took, input)
}

/// A key by its number, as the Kitty keyboard protocol sends it. `base` is the key at the
/// same place on a Latin keyboard, so Ctrl+C works on a Cyrillic one.
fn named(code: u32, shifted: Option<u32>, base: Option<u32>, mods: u16) -> Option<Input> {
    let code = match code {
        27 => Code::Esc,
        57367 => Code::F4,
        57369 => Code::F6,
        57375 => Code::F12,
        13 | 57414 => Code::Enter,
        9 => Code::Tab,
        8 | 127 => Code::Backspace,
        // The number pad.
        57399..=57408 => Code::Char(char::from_digit(code - 57399, 10)?),
        57409 => Code::Char('.'),
        57410 => Code::Char('/'),
        57411 => Code::Char('*'),
        57412 => Code::Char('-'),
        57413 => Code::Char('+'),
        57415 => Code::Char('='),
        57416 => Code::Char(','),
        57417 => Code::Left,
        57418 => Code::Right,
        57419 => Code::Up,
        57420 => Code::Down,
        57421 => Code::PageUp,
        57422 => Code::PageDown,
        57423 => Code::Home,
        57424 => Code::End,
        57426 => Code::Delete,
        // Keys that only change other keys, and keys for sound and light.
        57344..=63743 => return None,
        _ => {
            let command = mods & (CTRL | ALT | COMMAND) != 0;
            let letter = if command && code > 0x7f {
                base.unwrap_or(code)
            } else if !command && mods & SHIFT != 0 {
                shifted.unwrap_or(code)
            } else {
                code
            };
            let letter = char::from_u32(letter).filter(|c| !c.is_control())?;
            // Shift is already in the letter that it makes.
            let mods = if command { mods } else { mods & !SHIFT };
            return key(Code::Char(letter), mods);
        }
    };
    key(code, mods)
}

fn pointer(button: Option<u32>, col: Option<u32>, row: Option<u32>, up: bool) -> Option<Input> {
    let cell = |n: Option<u32>| u16::try_from(n?.checked_sub(1)?).ok();
    let (button, col, row) = (button?, cell(col)?, cell(row)?);
    // Without the bits for Shift, Alt, and Ctrl. Clicks with those belong to the terminal, but
    // such a key may come and go during a drag.
    match (button, button & !0b1_1100) {
        (_, 0) if up => Some(Input::Release { col, row }),
        _ if up => None,
        (0, _) => Some(Input::Press { col, row }),
        (_, 32) => Some(Input::Drag { col, row }),
        (_, 35) => Some(Input::Point { col, row }),
        (_, 64) => Some(Input::Wheel { by: -1, col, row }),
        (_, 65) => Some(Input::Wheel { by: 1, col, row }),
        _ => None,
    }
}

/// A reply that ends with a bell or with `Esc \`.
fn string(kind: u8, rest: &[u8]) -> Step {
    for (i, &b) in rest.iter().enumerate() {
        let took = match (b, rest.get(i + 1)) {
            (0x07, _) if kind == b']' => i + 3,
            (0x1b, Some(b'\\')) => i + 4,
            (0x1b, None) => return Step::More,
            // The end was lost, and something new began.
            (0x1b, Some(_)) => return Step::Took(i + 2, None),
            _ => continue,
        };
        let text = std::str::from_utf8(&rest[..i]).unwrap_or_default();
        let color = |at: &str| text.strip_prefix(at).and_then(Rgb::parse);
        let input = match kind {
            b']' => color("10;")
                .map(Input::Ink)
                .or_else(|| color("11;").map(Input::Paper)),
            // The answer to a question about pictures: `Gi=1;OK`.
            b'_' if text.starts_with('G') && text.ends_with(";OK") => Some(Input::Pictures),
            _ => None,
        };
        return Step::Took(took, input);
    }
    Step::More
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn read(bytes: &[u8]) -> Vec<Input> {
        let (mut parser, mut out) = (Parser::default(), Vec::new());
        parser.feed(bytes, &mut out);
        parser.settle(&mut out);
        out
    }

    fn one(bytes: &[u8]) -> Input {
        let mut all = read(bytes);
        assert_eq!(
            all.len(),
            1,
            "{:?}: {all:?}",
            String::from_utf8_lossy(bytes)
        );
        all.remove(0)
    }

    fn pressed(code: Code, mods: u16) -> Input {
        key(code, mods).unwrap()
    }

    #[test]
    fn keys_mean_the_same_in_the_old_and_the_new_form() {
        use Code::*;
        for (old, new, code, mods) in [
            (&b"\x1b"[..], &b"\x1b[27u"[..], Esc, 0),
            (b"\r", b"\x1b[13u", Enter, 0),
            (b"\x1b\r", b"\x1b[13;3u", Enter, ALT),
            (b"\t", b"\x1b[57346;1u\t", Tab, 0),
            (b"\x1b[Z", b"\x1b[9;2u", Tab, SHIFT),
            (b"\x7f", b"\x1b[127u", Backspace, 0),
            (b"\x1b\x7f", b"\x1b[127;3u", Backspace, ALT),
            (b"\x06", b"\x1b[102;5u", Char('f'), CTRL),
            (b"\x1bb", b"\x1b[98;3u", Char('b'), ALT),
            (b"\x1b[A", b"\x1bOA", Up, 0),
            (b"\x1b[1;5D", b"\x1b[57417;5u", Left, CTRL),
            (b"\x1b[H", b"\x1b[7~", Home, 0),
            (b"\x1b[5~", b"\x1b[57421u", PageUp, 0),
            (b"\x1bOQ", b"\x1b[12~", F2, 0),
            (b"\x1b[Q", b"\x1b[1;1:1Q", F2, 0),
            (b"\x1bOS", b"\x1b[14~", F4, 0),
            (b"\x1b[17~", b"\x1b[57369u", F6, 0),
            (b"\x1b[S", b"\x1b[57367u", F4, 0),
            (b"\x1b[24~", b"\x1b[57375u", F12, 0),
            (b"\x1b[24;2~", b"\x1b[57375;2u", F12, SHIFT),
            (b"@", b"\x1b[50:64;2u", Char('@'), 0),
            // Num Lock and Caps Lock are not part of a key.
            (b"\x1b[B", b"\x1b[1;193B", Down, 0),
        ] {
            assert_eq!(one(old), pressed(code, mods), "{old:?}");
            assert_eq!(one(new), pressed(code, mods), "{new:?}");
        }
        assert_eq!(one(b"\x1b[13;2u"), pressed(Enter, SHIFT));
        assert_eq!(one("é".as_bytes()), pressed(Char('é'), 0));
        // The key that types с on a Cyrillic keyboard is C on a Latin one.
        assert_eq!(one(b"\x1b[1089::99;5u"), pressed(Char('c'), CTRL));
    }

    // [screen.select]
    #[test]
    fn command_edits_text_as_in_a_mac_app_and_does_nothing_else() {
        use Code::*;
        for (bytes, code, mods) in [
            ("[97;9u", All, 0),
            ("[99;9u", Copy, 0),
            ("[120;9u", Cut, 0),
            ("[99;6u", Copy, 0),
            ("[120;6u", Cut, 0),
            ("[27;6;99~", Copy, 0),
            // The keys that type ф and с on a Cyrillic keyboard.
            ("[1092::97;9u", All, 0),
            ("[1089::99;9u", Copy, 0),
            ("[122;9u", Undo, 0),
            ("[122:90;10u", Undo, SHIFT),
            ("[1;9D", Home, 0),
            ("[1;10D", Home, SHIFT),
            ("[1;9C", End, 0),
            ("[1;9A", Home, CTRL),
            ("[1;10B", End, CTRL | SHIFT),
            ("[127;9u", Erase, 0),
            // Caps Lock changes nothing.
            ("[97;73u", All, 0),
        ] {
            let input = one(format!("\x1b{bytes}").as_bytes());
            assert_eq!(input, pressed(code, mods), "{bytes}");
        }
        // Another key of the terminal, one with Ctrl or Option too, and a key that was let go.
        for bytes in [
            "[115;9u",
            "[118;9u",
            "[99;10u",
            "[97;13u",
            "[97;11u",
            "[13;9u",
            "[97;17u",
            "[97;1:3u",
            "[97;9:3u",
            "[57441;2u",
        ] {
            assert_eq!(read(format!("\x1b{bytes}").as_bytes()), [], "{bytes}");
        }
    }

    // [screen.guard]
    #[test]
    fn a_split_tap_or_enter_arrived_with_its_first_byte() {
        for bytes in [&b"\x1b[<0;12;3M"[..], b"\x1b[13u", b"\x1bOM"] {
            for cut in 1..bytes.len() {
                let mut parser = Parser::default();
                let mut inputs = Vec::new();
                parser.feed_at(&bytes[..cut], &mut inputs, 399);
                assert!(inputs.is_empty());
                assert_eq!(parser.feed_at(&bytes[cut..], &mut inputs, 401), 399);
                assert_eq!(inputs, [one(bytes)]);
            }
        }
        // A broken sequence doesn't move the next key back in time.
        let mut parser = Parser::default();
        let mut inputs = Vec::new();
        parser.feed_at(b"\x1b[<0;", &mut inputs, 399);
        assert_eq!(parser.feed_at(b"\r", &mut inputs, 401), 401);
        assert_eq!(inputs, [pressed(Code::Enter, 0)]);
    }

    #[test]
    fn the_left_button_presses_drags_and_lets_go() {
        let (col, row) = (11, 2);
        assert_eq!(one(b"\x1b[<0;12;3M"), Input::Press { col, row });
        // A key like Shift may go down during a drag.
        for bytes in [b"\x1b[<32;12;3M", b"\x1b[<36;12;3M"] {
            assert_eq!(one(bytes), Input::Drag { col, row });
        }
        for bytes in [&b"\x1b[<0;12;3m"[..], b"\x1b[<16;12;3m"] {
            assert_eq!(one(bytes), Input::Release { col, row });
        }
        let wheel = |by, col, row| Input::Wheel { by, col, row };
        assert_eq!(one(b"\x1b[<64;1;1M"), wheel(-1, 0, 0));
        assert_eq!(one(b"\x1b[<65;9;14M"), wheel(1, 8, 13));
        // The pointer moved, also with Shift held.
        for bytes in [b"\x1b[<35;12;3M", b"\x1b[<39;12;3M"] {
            assert_eq!(one(bytes), Input::Point { col: 11, row: 2 });
        }
        // The right button and the middle one, a click with Shift, and outside the pane.
        for bytes in [
            "<2;1;1M",
            "<2;1;1m",
            "<34;1;1M",
            "<33;1;1M",
            "<4;1;1M",
            "<0;0;0M",
            "<0;1;0m",
            "<65;1;0M",
            "<65;1;999999M",
        ] {
            assert_eq!(read(format!("\x1b[{bytes}").as_bytes()), [], "{bytes}");
        }
        assert_eq!(read(b"\x1b[M !!x"), [pressed(Code::Char('x'), 0)]);
        assert_eq!(one(b"\x1b[I"), Input::Focus(true));
        assert_eq!(one(b"\x1b[O"), Input::Focus(false));
    }

    #[test]
    fn a_paste_is_text_whatever_it_holds() {
        let paste = b"\x1b[200~one\r\ntwo\rthree\x1b[31m\x07\tfour\x1b[201~x";
        assert_eq!(
            read(paste),
            [
                Input::Paste("one\ntwo\nthree[31m\tfour".into()),
                pressed(Code::Char('x'), 0)
            ]
        );
        // The end never came.
        assert_eq!(one(b"\x1b[200~lost"), Input::Paste("lost".into()));
    }

    #[test]
    fn a_split_closing_marker_can_follow_a_separate_escape() {
        let (mut parser, mut out) = (Parser::default(), Vec::new());
        parser.feed(b"\x1b[200~one\r\ntwo", &mut out);
        for &byte in PASTE_END {
            parser.feed(&[byte], &mut out);
            if parser.waiting() && !parser.wait_for_paste(&[byte]) {
                parser.settle(&mut out);
            }
        }
        parser.feed(b"z", &mut out);
        assert_eq!(
            out,
            [
                Input::Paste("one\ntwo".into()),
                Input::PasteEnd,
                pressed(Code::Char('z'), 0)
            ]
        );
    }

    #[test]
    fn a_late_closing_marker_can_itself_time_out_in_pieces() {
        for cut in 2..PASTE_END.len() {
            let (mut parser, mut out) = (Parser::default(), Vec::new());
            parser.feed(b"\x1b[200~one", &mut out);
            parser.settle(&mut out);
            parser.feed(&PASTE_END[..cut], &mut out);
            parser.settle(&mut out);
            parser.feed(&PASTE_END[cut..], &mut out);
            assert_eq!(
                out,
                [Input::Paste("one".into()), Input::PasteEnd],
                "cut {cut}"
            );
        }
    }

    #[test]
    fn a_cut_marker_never_waits_forever_for_the_terminal() {
        let (mut parser, mut out) = (Parser::default(), Vec::new());
        parser.feed(b"\x1b[", &mut out);
        assert!(parser.wait_for_paste(b"\x1b["));
        parser.settle(&mut out);
        assert!(!parser.waiting());
        assert!(out.is_empty());
        parser.feed(b"2", &mut out);
        parser.settle(&mut out);
        assert_eq!(out, [pressed(Code::Char('2'), 0)]);
        assert!(!parser.waiting());
    }

    #[test]
    fn a_full_paste_buffer_still_consumes_newlines_and_a_split_end() {
        let (mut parser, mut out) = (Parser::default(), Vec::new());
        parser.feed(b"\x1b[200~", &mut out);
        let block = vec![b'x'; 64 * 1024];
        for _ in 0..=LONGEST_PASTE / block.len() {
            parser.feed(&block, &mut out);
        }
        assert!(parser.paste.as_ref().unwrap().len() <= LONGEST_PASTE);
        parser.feed(b"\rmore\r\x1b[20", &mut out);
        assert!(out.is_empty());
        parser.feed(b"1~z", &mut out);
        assert!(matches!(
            out.as_slice(),
            [Input::Paste(text), last] if text.len() == LONGEST_PASTE && *last == pressed(Code::Char('z'), 0)
        ));
    }

    #[test]
    fn replies_from_the_terminal_never_become_letters() {
        assert_eq!(
            read(b"\x1b]11;rgb:1414/1414/1414\x1b\\\x1b]10;rgb:ff/80/00\x07"),
            [
                Input::Paper(Rgb([0x14, 0x14, 0x14])),
                Input::Ink(Rgb([0xff, 0x80, 0]))
            ]
        );
        assert_eq!(read(b"\x1b[?997;2n"), [Input::NewColors]);
        assert_eq!(read(b"\x1b_Gi=1;OK\x1b\\"), [Input::Pictures]);
        for reply in [
            &b"\x1b_Gi=1;ENOTSUPPORTED:no\x1b\\"[..],
            b"\x1b[?62;22c",
            b"\x1bP1$r0m\x1b\\",
            b"\x1b]52;c;aGk=\x07",
            b"\x1b[6;20;10t",
        ] {
            assert_eq!(read(reply), [], "{reply:?}");
        }
    }

    /// Pieces that a terminal or a hostile program could send.
    fn bytes() -> impl Strategy<Value = Vec<u8>> {
        let piece = prop_oneof![
            proptest::collection::vec(any::<u8>(), 0..6),
            r"[ -~é鍵👩]{0,6}".prop_map(String::into_bytes),
            r"\x1b\[[0-9;:<?]{0,8}[A-Za-z~]".prop_map(String::into_bytes),
            r"\x1b[\]_PO][ -~]{0,8}".prop_map(String::into_bytes),
            Just(b"\x1b\\".to_vec()),
            Just(b"\x1b[200~".to_vec()),
            Just(b"\x1b[201~".to_vec()),
        ];
        proptest::collection::vec(piece, 0..12).prop_map(|p| p.concat())
    }

    proptest! {
        #[test]
        fn it_reads_the_same_whatever_the_pieces(
            bytes in bytes(),
            cuts in proptest::collection::vec(0usize..80, 0..6),
        ) {
            let (mut parser, mut out) = (Parser::default(), Vec::new());
            let mut cuts: Vec<_> = cuts.into_iter().map(|c| c.min(bytes.len())).collect();
            cuts.extend([0, bytes.len()]);
            cuts.sort_unstable();
            for pair in cuts.windows(2) {
                parser.feed(&bytes[pair[0]..pair[1]], &mut out);
            }
            parser.settle(&mut out);
            prop_assert_eq!(&out, &read(&bytes));
            for input in out {
                match input {
                    Input::Key(Key { code: Code::Char(c), .. }) => prop_assert!(!c.is_control()),
                    Input::Paste(text) => prop_assert!(
                        text.chars().all(|c| !c.is_control() || matches!(c, '\n' | '\t'))
                    ),
                    _ => {}
                }
            }
        }
    }
}
