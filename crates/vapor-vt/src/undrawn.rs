// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What a terminal has to get of a client's output while it doesn't show what the client draws.

/// Leaves out of a client's output everything that changes the screen. Titles, reports,
/// clipboard text, modes, and questions to the terminal stay, in their order.
#[derive(Debug, Default)]
pub struct Undrawn {
    at: At,
    /// A sequence that has begun, until its last byte tells what it does.
    begun: Vec<u8>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum At {
    #[default]
    Text,
    Escape,
    /// After `ESC (` and the like. One more byte names a character set.
    Charset,
    Csi,
    /// A string for the terminal. It ends with `ESC \`, and the first kind also with a bell.
    Passed,
    PassedEscape,
    /// A picture, or text that no terminal reads.
    Dropped,
    DroppedEscape,
    /// The client has left the screen that it drew on. What follows is for the terminal.
    Left,
}

/// No sequence of a client is this long.
const LONGEST: usize = 128;

impl Undrawn {
    /// The rest of `bytes`. A sequence can end in a later call.
    #[must_use]
    pub fn pass(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for &byte in bytes {
            self.next(byte, &mut out);
        }
        out
    }

    /// The beginning of a sequence that is still kept back. A terminal that gets everything
    /// from here on needs it first, or it shows the end of that sequence as text.
    #[must_use]
    pub fn begun(&self) -> Vec<u8> {
        match self.at {
            At::Text | At::Passed | At::Left => Vec::new(),
            At::Escape | At::PassedEscape => b"\x1b".to_vec(),
            At::Charset => b"\x1b(".to_vec(),
            At::Csi => [b"\x1b[", self.begun.as_slice()].concat(),
            // No terminal shows the rest of this one.
            At::Dropped => b"\x1b_".to_vec(),
            At::DroppedEscape => b"\x1b_\x1b".to_vec(),
        }
    }

    fn next(&mut self, byte: u8, out: &mut Vec<u8>) {
        use At::{Charset, Csi, Dropped, DroppedEscape, Escape, Left, Passed, PassedEscape, Text};
        // Whatever cuts a string short, its terminal must not wait for the rest.
        if matches!((self.at, byte), (PassedEscape, _) | (Passed, 0x18 | 0x1a)) {
            out.extend(b"\x1b\\");
        }
        self.at = match (self.at, byte) {
            (Left, _) => {
                out.push(byte);
                Left
            }
            // Both end any sequence before its time.
            (_, 0x18 | 0x1a) => {
                self.begun.clear();
                Text
            }
            (PassedEscape | DroppedEscape, b'\\') => Text,
            (Passed, 0x1b) => PassedEscape,
            (Dropped, 0x1b) => DroppedEscape,
            (Passed, _) => {
                out.push(byte);
                if byte == 7 { Text } else { Passed }
            }
            (Dropped, _) => Dropped,
            (_, 0x1b) => Escape,
            (Escape | PassedEscape | DroppedEscape, _) => match byte {
                b'[' => {
                    self.begun.clear();
                    Csi
                }
                b']' | b'P' => {
                    out.extend([0x1b, byte]);
                    Passed
                }
                b'_' | b'^' | b'X' => Dropped,
                0x20..=0x2f => Charset,
                // The keypad's mode.
                b'=' | b'>' => {
                    out.extend([0x1b, byte]);
                    Text
                }
                _ => Text,
            },
            (Charset, 0x20..=0x2f) => Charset,
            (Csi, 0x40..=0x7e) => {
                if passes(&self.begun, byte) {
                    out.extend(b"\x1b[");
                    out.extend(&self.begun);
                    out.push(byte);
                }
                if byte == b'l' && sets(&self.begun, SCREENS) {
                    Left
                } else {
                    Text
                }
            }
            (Csi, 0x20..=0x3f) => {
                if self.begun.len() < LONGEST {
                    self.begun.push(byte);
                }
                Csi
            }
            // A control in the middle of a sequence works by itself, and the sequence goes on.
            (Csi, _) => Csi,
            (_, 7) => {
                out.push(byte);
                Text
            }
            _ => Text,
        };
    }
}

/// Whether `CSI begun last` changes no cell and moves no cursor.
fn passes(begun: &[u8], last: u8) -> bool {
    // `CSI u` alone takes the cursor back, and `CSI > 1 u` sets how keys arrive.
    let marked = begun
        .iter()
        .any(|b| !matches!(b, b'0'..=b'9' | b':' | b';'));
    begun.len() < LONGEST
        && match last {
            // One mode only takes the cursor away and back.
            b'h' | b'l' => !sets(begun, &[1048]),
            b'n' | b'c' | b't' => true,
            b'u' | b'm' | b'p' | b'q' => marked,
            _ => false,
        }
}

/// The modes that switch between the two screens of a terminal.
const SCREENS: &[u16] = &[47, 1047, 1049];

/// Whether `CSI begun h` sets one of these private modes.
fn sets(begun: &[u8], modes: &[u16]) -> bool {
    let set = begun.strip_prefix(b"?").unwrap_or_default();
    set.split(|b| *b == b';').any(|mode| {
        let mode = std::str::from_utf8(mode).ok().and_then(|n| n.parse().ok());
        mode.is_some_and(|mode| modes.contains(&mode))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VtScreen;
    use proptest::prelude::*;

    #[test]
    fn only_what_does_not_draw_passes() {
        for (given, passed) in [
            ("text\r\n\t\x08", ""),
            (
                "\x1b[2J\x1b[H\x1b[3;4H\x1b[K\x1b[1;5r\x1b[2L\x1b[31m\x1b[u\x1b[s\x1b7\x1b8\x1bM\x1b(B\x1bc",
                "",
            ),
            ("a\x07b", "\x07"),
            (
                "\x1b]0;✳ Sort the menu\x07row",
                "\x1b]0;✳ Sort the menu\x07",
            ),
            (
                "\x1b]7501;state=blocked:kind=permission\x1b\\row",
                "\x1b]7501;state=blocked:kind=permission\x1b\\",
            ),
            ("\x1bP+q544e\x1b\\row", "\x1bP+q544e\x1b\\"),
            ("\x1b_Ga=T;AAAA\x1b\\row", ""),
            (
                "\x1b[?2026h\x1b[?25lrow\x1b[?2026l",
                "\x1b[?2026h\x1b[?25l\x1b[?2026l",
            ),
            (
                "\x1b[6n\x1b[>1u\x1b[<u\x1b[>4;1m\x1b[2 q\x1b[?2027$p",
                "\x1b[6n\x1b[>1u\x1b[<u\x1b[>4;1m\x1b[2 q\x1b[?2027$p",
            ),
            // What a client says as it leaves is for the person.
            (
                "row\x1b[?1049l\r\nResume: \x1b[1m17\x1b[0m\r\n",
                "\x1b[?1049l\r\nResume: \x1b[1m17\x1b[0m\r\n",
            ),
        ] {
            let passed = passed.as_bytes();
            assert_eq!(
                Undrawn::default().pass(given.as_bytes()),
                passed,
                "{given:?}"
            );
            let mut one = Undrawn::default();
            let split: Vec<u8> = given.bytes().flat_map(|b| one.pass(&[b])).collect();
            assert_eq!(split, passed, "{given:?} byte by byte");
        }
    }

    fn sequences() -> impl Strategy<Value = Vec<u8>> {
        let control = "\x1b\\[[?>]?[0-9;]{0,3}[ !$]?[@-~]".prop_map(String::into_bytes);
        let string = "\x1b[]P_X^][a-z0-9;]{0,6}\x1b\\\\".prop_map(String::into_bytes);
        let charset = "\x1b[()][0AB]".prop_map(String::into_bytes);
        proptest::collection::vec(prop_oneof![control, string, charset], 0..12)
            .prop_map(|parts| parts.concat())
    }

    fn output() -> impl Strategy<Value = Vec<u8>> {
        let control =
            "\x1b\\[[?>]?([0-9;]{0,3}|47|104[789])[ !$]?[@-~]".prop_map(String::into_bytes);
        let string = "\x1b[]P_X^][a-z0-9;]{0,6}(\x07|\x1b\\\\)?".prop_map(String::into_bytes);
        let text = "[a-z ─❯日\r\n\t\x07]{1,8}".prop_map(String::into_bytes);
        let escape = "\x1b[ -~]".prop_map(String::into_bytes);
        let any = proptest::collection::vec(any::<u8>(), 1..6);
        proptest::collection::vec(prop_oneof![control, string, text, escape, any], 0..24)
            .prop_map(|parts| parts.concat())
    }

    proptest! {
        /// The person's terminal keeps its picture and its cursor, whatever the client draws,
        /// and however its output is split.
        #[test]
        fn nothing_that_passes_changes_a_screen(output in output(), at in 0usize..200) {
            let mut screen = VtScreen::new(5, 12, 0);
            screen.feed("\x1b[?1049h❯ 1. Yes\r\n  2. No".as_bytes());
            let before = (screen.visible_lines(), screen.cursor());
            let (first, second) = output.split_at(at.min(output.len()));
            let mut one = Undrawn::default();
            let mut passed = one.pass(first);
            passed.extend(one.pass(second));
            prop_assert_eq!(&passed, &Undrawn::default().pass(&output));
            prop_assume!(one.at != At::Left);
            screen.feed(&passed);
            prop_assert_eq!((screen.visible_lines(), screen.cursor()), before);
        }

        /// The terminal gets everything again from any byte on, and shows no end of a sequence.
        #[test]
        fn no_sequence_that_was_cut_becomes_text(output in sequences(), at in 0usize..60) {
            let (first, second) = output.split_at(at.min(output.len()));
            let mut one = Undrawn::default();
            let mut passed = one.pass(first);
            passed.extend(one.begun());
            passed.extend(second);
            let mut screen = VtScreen::new(3, 80, 0);
            screen.feed(&passed);
            prop_assert_eq!(screen.visible_lines(), ["", "", ""], "{:?}", passed);
        }
    }
}
