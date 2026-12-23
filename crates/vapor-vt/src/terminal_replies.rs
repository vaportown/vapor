// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Complete terminal replies that cannot change the handoff editor.

#![allow(unexpected_cfgs)] // Kani sets cfg(kani) for the proof below.

use crate::CAPABILITY_REPLY;

fn decimal(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || bytes.len() > 6 {
        return None;
    }
    // At most six decimal digits fit in u32.
    let mut value = 0;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value * 10 + u32::from(byte - b'0');
    }
    Some(value)
}

/// Complete replies to device attributes, cursor position, private mode,
/// or keyboard flag queries. CSI 1 ; modifier R can also be a modified F3.
fn csi_reply(body: &[u8]) -> bool {
    match body {
        [b'I' | b'O'] => true,
        [b'?' | b'>', fields @ .., b'c'] => {
            let mut count = 1;
            let mut digits = 0;
            for byte in fields {
                match byte {
                    b'0'..=b'9' if digits < 6 => digits += 1,
                    b';' if digits > 0 => {
                        digits = 0;
                        count += 1;
                    }
                    _ => return false,
                }
            }
            digits != 0
                && if body[0] == b'>' {
                    count == 3
                } else {
                    count <= 32
                }
        }
        // Window position, pixel size, cell size and rows/columns.
        [b'3' | b'4' | b'6' | b'8' | b'9', b';', coords @ .., b't'] => {
            let mut fields = coords.split(|byte| *byte == b';');
            fields.next().and_then(decimal).is_some()
                && fields.next().and_then(decimal).is_some()
                && fields.next().is_none()
        }
        [coords @ .., b'R'] => {
            let mut fields = coords.split(|byte| *byte == b';');
            matches!(fields.next().and_then(decimal), Some(2..=65535))
                && matches!(fields.next().and_then(decimal), Some(1..=65535))
                && fields.next().is_none()
        }
        [b'?', mode @ .., b';', b'0'..=b'4', b'$', b'y'] => {
            matches!(decimal(mode), Some(1..=65535))
        }
        [b'?', flags @ .., b'u'] => matches!(decimal(flags), Some(0..=31)),
        _ => false,
    }
}

/// A product and a numeric version, e.g. XTerm(379) or terminal 1.2.3.
/// Reject embedded control bytes, free-form DCS data and partial strings.
fn version_reply(data: &[u8]) -> bool {
    let Some(split) = data.iter().position(|b| *b == b' ' || *b == b'(') else {
        return false;
    };
    let (name, rest) = data.split_at(split);
    let version = match rest {
        [b'(', inner @ .., b')'] | [b' ', inner @ ..] => inner,
        _ => return false,
    };
    !name.is_empty()
        && name
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && version
            .split(|b| *b == b'.')
            .all(|part| decimal(part).is_some())
}

/// A narrow subset of terminal reports cannot edit a prompt. Never
/// discount a split report, a mouse event, an arbitrary OSC string,
/// or even one extra byte in a read containing a valid reply.
#[must_use]
pub fn handoff_replies_only(mut bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    while !bytes.is_empty() {
        let Some(next) = after_reply(bytes) else {
            return false;
        };
        bytes = next;
    }
    true
}

/// Return the unconsumed suffix only after a whole reply.
fn after_reply(bytes: &[u8]) -> Option<&[u8]> {
    match bytes {
        [0x1b, b'[', body @ ..] => {
            let end = body
                .iter()
                .take(128)
                .position(|b| (0x40..=0x7e).contains(b))?;
            csi_reply(&body[..=end]).then_some(&body[end + 1..])
        }
        [0x1b, b'P', b'>', b'|', body @ ..] => {
            let end = body.iter().take(96).position(|b| *b == 0x1b)?;
            let rest = body[end..].strip_prefix(b"\x1b\\")?;
            version_reply(&body[..end]).then_some(rest)
        }
        [0x1b, b'_', b'G', b'i', b'=', body @ ..] => {
            let len = body
                .iter()
                .take(7)
                .take_while(|b| b.is_ascii_digit())
                .count();
            let rest = body[len..].strip_prefix(b";OK\x1b\\")?;
            (decimal(&body[..len])? != 0).then_some(rest)
        }
        [0x1b, b']', b'7', ..] => bytes.strip_prefix(CAPABILITY_REPLY.as_bytes()),
        [
            0x1b,
            b']',
            b'1',
            b'0'..=b'2',
            b';',
            b'r',
            b'g',
            b'b',
            b':',
            rgb @ ..,
        ] => {
            let mut rest = rgb;
            for component in 0..3 {
                if component != 0 {
                    rest = rest.strip_prefix(b"/")?;
                }
                let digits = rest
                    .iter()
                    .take(5)
                    .take_while(|b| b.is_ascii_hexdigit())
                    .count();
                if !(1..=4).contains(&digits) {
                    return None;
                }
                rest = &rest[digits..];
            }
            match rest {
                [7, next @ ..] | [0x1b, b'\\', next @ ..] => Some(next),
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn a_keystroke_inside_or_next_to_reports_always_interrupts(
            row in 2..=65535u16, column in 1..=65535u16, mode in 0..=31u8,
            key in prop::sample::select(vec![b'\r', b'\n', b'\t', 0x03, 0x7f]),
            offset in any::<usize>(),
        ) {
            let mut packet = format!("\x1b[I\x1b[{row};{column}R\x1b[?{mode}u\x1b[O").into_bytes();
            prop_assert!(handoff_replies_only(&packet));
            packet.insert(offset % (packet.len() + 1), key);
            prop_assert!(!handoff_replies_only(&packet));
        }

        #[test]
        fn arbitrary_reads_with_enter_are_never_just_replies(mut bytes in prop::collection::vec(any::<u8>(), 0..192)) {
            let _ = handoff_replies_only(&bytes);
            bytes.push(b'\r');
            prop_assert!(!handoff_replies_only(&bytes));
        }
    }
}

// Six input bytes leave at most four bytes to scan after the CSI prefix.
// Kani also checks that each loop finishes within the unwind bound.
#[cfg(kani)]
#[kani::proof]
#[kani::unwind(5)]
fn short_replies_cannot_hide_submit_or_cancel() {
    let input: [u8; 6] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= input.len());
    let read = &input[..len];
    if let Some(rest) = after_reply(read) {
        kani::cover!(
            len == input.len() && rest.is_empty(),
            "complete six-byte terminal reply"
        );
        // Match once. Separate slice patterns inside cover! produced
        // duplicate, unreachable goals for Return and line feed.
        let trailing = match rest {
            [key] => *key,
            _ => 0,
        };
        kani::cover!(trailing == b'\r', "return after a reply");
        kani::cover!(trailing == b'\n', "line feed after a reply");
        kani::cover!(trailing == 3, "cancel after a reply");
        assert!(rest.len() < len);
        let read = &read[..len - rest.len()];
        assert_eq!(read[0], 0x1b);
        // An arbitrary index covers every consumed byte without another loop.
        let index: usize = kani::any();
        assert!(index >= read.len() || !matches!(read[index], b'\r' | b'\n' | 3));
    }
}
