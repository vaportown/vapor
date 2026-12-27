// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Tells what a person typed from what their terminal sent by itself.
//!
//! A client asks the terminal to report the mouse and the window's focus, and asks it
//! questions. All of that arrives between the person's keys. A look at the pane must never
//! count as typing, and a key must never pass for a report.

#![allow(unexpected_cfgs)] // Kani sets cfg(kani) for the proof below.

/// What arrived, from the least to the most that the person did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TerminalInput {
    /// The window's focus, or an answer to a question of the client.
    Report,
    /// The mouse moved, or its button or wheel was used. That can change the choice in a
    /// menu, but never a draft.
    Pointer,
    /// A key, or pasted text.
    Keys,
}

/// Longer than any answer of a terminal. What goes on for longer isn't worth waiting for.
const LONGEST: usize = 4096;

/// The first part of `bytes` and its length. `None` while the rest of it is missing.
fn first(bytes: &[u8]) -> Option<(TerminalInput, usize)> {
    use TerminalInput::{Keys, Pointer, Report};
    match bytes {
        [] | [0x1b] | [0x1b, b'[' | b'O' | b'P' | b']' | b'_'] => None,
        [0x1b, b'[', body @ ..] => {
            let fields = body
                .iter()
                .take_while(|byte| (0x20..=0x3f).contains(*byte))
                .count();
            let len = fields + 3;
            let kind = match (&body[..fields], *body[fields..].first()?) {
                // This byte can't end a sequence, so it begins the next part.
                (_, 0x00..=0x3f | 0x7f..) => return Some((Keys, len - 1)),
                ([b'<', ..], b'M' | b'm') | ([b'0'..=b'9', ..], b'M') => Pointer,
                // The oldest form has the button and the place in three bytes after it.
                ([], b'M') => {
                    let place = &body[1..body.len().min(4)];
                    if place.iter().any(|byte| *byte < 0x20) {
                        Keys
                    } else if place.len() < 3 {
                        return None;
                    } else {
                        return Some((Pointer, len + 3));
                    }
                }
                ([], b'I' | b'O')
                | ([b'?' | b'>' | b'=', ..], _)
                | ([_, ..], b'R' | b'n' | b't' | b'y') => Report,
                _ => Keys,
            };
            Some((kind, len))
        }
        [0x1b, b'O', 0x20..=0x7e, ..] => Some((Keys, 3)),
        [0x1b, b']', b'0'..=b'9', ..]
        | [0x1b, b'P', b'>' | b'!' | b'0'..=b'9', ..]
        | [0x1b, b'_', b'G', ..] => {
            let end = bytes[2..].iter().position(u8::is_ascii_control)? + 2;
            match &bytes[end..] {
                [0x07, ..] => Some((Report, end + 1)),
                [0x1b, b'\\', ..] => Some((Report, end + 2)),
                [0x1b] => None,
                _ => Some((Keys, end)),
            }
        }
        // Escape, and then the start of something else.
        [0x1b, 0x1b, ..] => Some((Keys, 1)),
        [0x1b, _, ..] => Some((Keys, 2)),
        text => {
            let end = text.iter().position(|byte| *byte == 0x1b);
            Some((Keys, end.unwrap_or(text.len())))
        }
    }
}

/// Splits what arrived into its parts, each with its kind. An unfinished part comes last
/// and counts as a key: every sequence begins like the Escape key.
pub fn terminal_inputs(bytes: &[u8]) -> impl Iterator<Item = (TerminalInput, &[u8])> {
    let mut rest = bytes;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let (kind, len) = first(rest).unwrap_or((TerminalInput::Keys, rest.len()));
        let (part, next) = rest.split_at(len);
        rest = next;
        Some((kind, part))
    })
}

/// Joins a part that arrived in two reads, so that half a report doesn't pass for a key.
#[derive(Debug, Default)]
pub struct InputJoiner {
    unfinished: Vec<u8>,
}

impl InputJoiner {
    /// Takes the next read and returns all parts that are whole with it.
    pub fn push(&mut self, read: &[u8]) -> Vec<u8> {
        let mut bytes = std::mem::take(&mut self.unfinished);
        bytes.extend_from_slice(read);
        let mut end = 0;
        while let Some((_, len)) = first(&bytes[end..]) {
            end += len;
        }
        if bytes.len() - end <= LONGEST {
            self.unfinished = bytes.split_off(end);
        }
        bytes
    }

    /// Whether a part still waits for its rest.
    #[must_use]
    pub fn waits(&self) -> bool {
        !self.unfinished.is_empty()
    }

    /// Whether `read` can be the rest of what waits. A letter in the same read as Escape is
    /// one key with Alt. In a read of its own it is the next key.
    #[must_use]
    pub fn goes_on(&self, read: &[u8]) -> bool {
        self.unfinished != [0x1b] || matches!(read, [b'[' | b'O' | b'P' | b']' | b'_', ..])
    }

    /// The rest never came. What there is was a key, such as Escape.
    pub fn give_up(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.unfinished)
    }
}

#[cfg(test)]
mod tests {
    use super::TerminalInput::{Keys, Pointer, Report};
    use super::*;
    use proptest::prelude::*;

    const SAMPLES: &[(TerminalInput, &[u8])] = &[
        (Keys, b"a"),
        (Keys, b"/new\r"),
        (Keys, "é".as_bytes()),
        (Keys, b"\x03"),
        (Keys, b"\x1b"),
        (Keys, b"\x1bb"),
        (Keys, b"\x1b\r"),
        (Keys, b"\x1b[A"),
        (Keys, b"\x1b[1;5C"),
        (Keys, b"\x1b[3~"),
        (Keys, b"\x1b[c"),
        (Keys, b"\x1b[R"),
        (Keys, b"\x1b[97;5u"),
        (Keys, b"\x1b[200~two\nlines\x1b[201~"),
        (Keys, b"\x1bOP"),
        (Pointer, b"\x1b[<35;10;5M"),
        (Pointer, b"\x1b[<0;9;8M"),
        (Pointer, b"\x1b[<0;9;8m"),
        (Pointer, b"\x1b[<64;10;5M"),
        (Pointer, b"\x1b[32;10;5M"),
        (Pointer, b"\x1b[M !\xf0"),
        (Report, b"\x1b[I"),
        (Report, b"\x1b[O"),
        (Report, b"\x1b[24;1R"),
        (Report, b"\x1b[0n"),
        (Report, b"\x1b[?997;1n"),
        (Report, b"\x1b[8;24;80t"),
        (Report, b"\x1b[?62;4;6;22c"),
        (Report, b"\x1b[>0;276;0c"),
        (Report, b"\x1b[?2026;2$y"),
        (Report, b"\x1b[?3u"),
        (Report, b"\x1bP>|XTerm(379)\x1b\\"),
        (Report, b"\x1bP1+r524742=38\x1b\\"),
        (Report, b"\x1b]11;rgb:ffff/ffff/ffff\x07"),
        (Report, b"\x1b]10;rgb:FF/0b/12\x1b\\"),
        (Report, b"\x1b_Gi=31;OK\x1b\\"),
        (Report, crate::CAPABILITY_REPLY.as_bytes()),
    ];

    /// The kind of every byte.
    fn kinds(bytes: &[u8]) -> Vec<TerminalInput> {
        terminal_inputs(bytes)
            .flat_map(|(kind, part)| std::iter::repeat_n(kind, part.len()))
            .collect()
    }

    /// The same for a stream that arrives in reads of these lengths, over and over.
    fn kinds_in_reads(mut stream: &[u8], reads: &[usize]) -> Vec<TerminalInput> {
        let mut joiner = InputJoiner::default();
        let mut seen = Vec::new();
        for &len in reads.iter().cycle() {
            if stream.is_empty() {
                break;
            }
            let (read, rest) = stream.split_at(len.min(stream.len()));
            stream = rest;
            seen.extend(kinds(&joiner.push(read)));
        }
        seen.extend(kinds(&joiner.give_up()));
        assert!(!joiner.waits());
        seen
    }

    #[test]
    fn a_control_byte_ends_a_sequence_and_stays_a_key() {
        for (bytes, parts) in [
            (&b"\x1b[1\r"[..], &[&b"\x1b[1"[..], b"\r"][..]),
            (b"\x1b[M \r", &[b"\x1b[M", b" \r"]),
            (b"\x1b]11;rgb\r", &[b"\x1b]11;rgb", b"\r"]),
            (b"\x1b]11;\x7f\x07", &[b"\x1b]11;", b"\x7f\x07"]),
            (b"\x1bP>|x\x1b[I", &[b"\x1bP>|x", b"\x1b[I"]),
            (b"\x1bO\r", &[b"\x1bO", b"\r"]),
            (b"\x1b\x1b[A", &[b"\x1b", b"\x1b[A"]),
        ] {
            let found: Vec<_> = terminal_inputs(bytes).map(|(_, part)| part).collect();
            assert_eq!(found, parts, "{bytes:?}");
        }
    }

    #[test]
    fn an_answer_without_an_end_is_not_kept_forever() {
        let mut joiner = InputJoiner::default();
        assert_eq!(joiner.push(b"\x1b]52;c;"), b"");
        let more = joiner.push(&[b'A'; LONGEST]);
        assert_eq!(more.len(), LONGEST + 7);
        assert!(!joiner.waits());
        assert!(kinds(&more).iter().all(|kind| *kind == Keys));
    }

    proptest! {
        #[test]
        fn a_look_at_the_pane_is_never_typing_and_a_key_always_is(
            picks in prop::collection::vec(prop::sample::select(SAMPLES), 0..12),
            reads in prop::collection::vec(1..9usize, 1..6),
        ) {
            let stream: Vec<u8> = picks.iter().flat_map(|(_, part)| *part).copied().collect();
            let expected: Vec<_> = picks
                .iter()
                .flat_map(|(kind, part)| std::iter::repeat_n(*kind, part.len()))
                .collect();
            prop_assert_eq!(kinds(&stream), &expected[..]);
            prop_assert_eq!(kinds_in_reads(&stream, &reads), expected);
        }

        #[test]
        fn the_reads_never_change_what_arrived(
            stream in any_stream(),
            reads in prop::collection::vec(1..9usize, 1..6),
        ) {
            prop_assert_eq!(kinds_in_reads(&stream, &reads), kinds(&stream));
        }

        #[test]
        fn submit_and_cancel_are_always_keys(
            mut stream in any_stream(),
            key in prop::sample::select(vec![b'\r', b'\n', b'\t', 0x03]),
            at in any::<prop::sample::Index>(),
        ) {
            let at = at.index(stream.len() + 1);
            stream.insert(at, key);
            prop_assert_eq!(kinds(&stream)[at], Keys);
        }
    }

    /// Any bytes, with many that begin, carry on, or end a sequence.
    fn any_stream() -> impl Strategy<Value = Vec<u8>> {
        let byte = prop_oneof![
            any::<u8>(),
            prop::sample::select(&b"\x1b\x1b\x1b[[]OPM_G<?>;019IRcu~\\\x07"[..]),
        ];
        prop::collection::vec(byte, 0..96)
    }
}

// Six input bytes leave at most four bytes to scan after the CSI prefix.
// Kani also checks that each loop finishes within the unwind bound.
#[cfg(kani)]
#[kani::proof]
#[kani::unwind(8)]
fn short_reports_cannot_hide_submit_or_cancel() {
    let input: [u8; 6] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= input.len());
    let read = &input[..len];
    if let Some((TerminalInput::Report | TerminalInput::Pointer, end)) = first(read) {
        let rest = &read[end..];
        kani::cover!(
            len == input.len() && rest.is_empty(),
            "complete six-byte terminal report"
        );
        // Match once. Separate slice patterns inside cover! produced
        // duplicate, unreachable goals for Return and line feed.
        let trailing = match rest {
            [key] => *key,
            _ => 0,
        };
        kani::cover!(trailing == b'\r', "return after a report");
        kani::cover!(trailing == b'\n', "line feed after a report");
        kani::cover!(trailing == 3, "cancel after a report");
        assert!(rest.len() < len);
        let read = &read[..end];
        assert_eq!(read[0], 0x1b);
        // An arbitrary index covers every consumed byte without another loop.
        let index: usize = kani::any();
        assert!(index >= read.len() || !matches!(read[index], b'\r' | b'\n' | 3));
    }
}

// Prefix stability of `first`: once `first` commits to a leading token on any
// prefix of up to six bytes, appending further bytes never changes an escape
// sequence's boundary or kind, and never reclassifies plain keys as a report
// or pointer. By induction over chunks, `InputJoiner` produces identical bytes
// and classifications across arbitrary read boundaries.
#[cfg(kani)]
#[kani::proof]
#[kani::unwind(8)]
fn prefix_stability_across_chunk_boundaries() {
    let input: [u8; 6] = kani::any();
    let len: usize = kani::any();
    let split: usize = kani::any();
    kani::assume(len <= input.len());
    kani::assume(split <= len);
    let prefix = &input[..split];
    let full = &input[..len];

    let prefix_first = first(prefix);
    let full_first = first(full);
    let has_tail = split < len;

    match prefix_first {
        Some((kind, consumed)) => {
            assert!(consumed > 0 && consumed <= split);
            assert!(full_first.is_some());
            let (full_kind, full_consumed) = full_first.unwrap();
            let kind_tag = kind as u8;
            if prefix[0] == 0x1b {
                assert!(full_kind == kind);
                assert!(full_consumed == consumed);
                let report_stable = has_tail && kind_tag == TerminalInput::Report as u8;
                let pointer_stable = has_tail && kind_tag == TerminalInput::Pointer as u8;
                let escape_key_stable = has_tail && kind_tag == TerminalInput::Keys as u8;
                kani::cover!(report_stable, "report boundary stable under trailing bytes");
                kani::cover!(
                    pointer_stable,
                    "pointer boundary stable under trailing bytes"
                );
                kani::cover!(
                    escape_key_stable,
                    "escape key boundary stable under trailing bytes"
                );
            } else {
                assert!(kind == TerminalInput::Keys);
                assert!(full_kind == TerminalInput::Keys);
                assert!(full_consumed >= consumed);
                let plain_extends = has_tail && full_consumed > consumed;
                kani::cover!(plain_extends, "plain key run extends across chunk boundary");
            }
        }
        None => {
            // Only an empty slice or an incomplete escape sequence is buffered
            // by `InputJoiner::push` until the next read arrives.
            assert!(split == 0 || prefix[0] == 0x1b);
            let completed: u8 = match full_first {
                Some((TerminalInput::Report, _)) => 1,
                Some((TerminalInput::Pointer, 6)) => 2,
                None => 3,
                _ => 0,
            };
            let split_mid = split > 0 && has_tail;
            let completes_report = split_mid && completed == 1;
            let completes_pointer = split_mid && completed == 2;
            let stays_incomplete = split_mid && completed == 3;
            kani::cover!(
                completes_report,
                "buffered prefix completes as terminal report"
            );
            kani::cover!(
                completes_pointer,
                "buffered prefix completes as six-byte pointer"
            );
            kani::cover!(
                stays_incomplete,
                "buffered prefix stays incomplete after second chunk"
            );
        }
    }
}
