// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One answer per setup prompt. A paste or interrupted key must never
//! supply a second answer or become a shortcut when the workspace returns.

use crate::host_tty::{self, RawModeGuard};
use std::io::{self, BufRead, Write};
use std::time::{Duration, Instant};
use vapor_os::terminal_input::RawInput;

const LIMIT: usize = 192; // Enough for a complete supported model ID.
// CR and LF may arrive in separate writes. Do not apply the first line
// while the rest of a multi-line answer is still arriving.
const INTERBYTE: Duration = Duration::from_millis(30);
const PASTE: &[u8] = b"[200~"; // The caller consumed Escape.
const END: &[u8] = b"\x1b[201~";

pub(super) fn ask(prompt: &str) -> Result<Option<String>, String> {
    terminal_answer(prompt).map_err(|error| error.to_string())
}

fn terminal_answer(prompt: &str) -> io::Result<Option<String>> {
    // Keep Ctrl-C inside this prompt. The output guard restores bracketed
    // paste mode on failure, including a terminating signal.
    let raw = RawModeGuard::enter()?;
    let tty = RawInput::prepare()?.ok_or(io::ErrorKind::Unsupported)?;
    let mut output = host_tty::output()?;
    output.write_all(b"\x1b[?2004h")?;
    output.flush()?;
    eprint!("{prompt} ");
    let answer = read_answer(io::stdin().lock(), io::stderr().lock(), Some(&tty));
    output.write_all(b"\x1b[?2004l")?;
    output.flush()?;
    drop(raw);
    eprintln!();
    answer
}

// RawInput makes an idle read return immediately. Empty both Rust's
// buffered stdin and the terminal queue before yielding either to another
// reader. Allow a split escape to arrive and bound an unfinished paste.
fn trailing(input: &mut impl BufRead, tty: Option<&RawInput>, escape: bool) -> io::Result<Vec<u8>> {
    let start = Instant::now();
    let stop = start + Duration::from_secs(1);
    let mut until = if escape {
        start + Duration::from_millis(120)
    } else {
        start + INTERBYTE
    };
    let mut bytes = Vec::new();
    while Instant::now() < stop {
        let queued = input.fill_buf()?;
        if queued.is_empty() {
            let (Some(tty), Some(wait)) = (tty, until.checked_duration_since(Instant::now()))
            else {
                break;
            };
            tty.wait(wait)?;
            continue;
        }
        let count = queued.len();
        // One extra byte distinguishes oversized input from a valid paste.
        let space = LIMIT + PASTE.len() + END.len() + 1 - bytes.len();
        bytes.extend_from_slice(&queued[..space.min(count)]);
        input.consume(count);
        until = if escape
            && (PASTE.starts_with(&bytes) || (bytes.starts_with(PASTE) && !bytes.ends_with(END)))
        {
            stop
        } else {
            stop.min(Instant::now() + INTERBYTE)
        };
    }
    Ok(bytes)
}

fn read_answer(
    mut input: impl BufRead,
    mut echo: impl Write,
    tty: Option<&RawInput>,
) -> io::Result<Option<String>> {
    echo.flush()?;
    let mut line = String::new();
    loop {
        let Some(&key) = input.fill_buf()?.first() else {
            let Some(tty) = tty else { return Ok(None) };
            tty.wait(Duration::from_secs(60))?;
            continue;
        };
        input.consume(1);
        match key {
            b'\r' | b'\n' => {
                let clean = trailing(&mut input, tty, false)?.is_empty();
                return Ok(clean.then(|| line.trim().to_owned()));
            }
            8 | 127 => {
                if line.pop().is_some() {
                    echo.write_all(b"\x08 \x08")?;
                }
            }
            byte @ b' '..=b'~' if line.len() < LIMIT => {
                line.push(char::from(byte));
                echo.write_all(&[byte])?;
            }
            _ => {
                let bytes = trailing(&mut input, tty, key == 27)?;
                // A complete single-line paste can populate the field.
                // Only a separate Enter can submit it.
                let Some(text) = bytes.strip_prefix(PASTE).and_then(|s| s.strip_suffix(END)) else {
                    return Ok(None);
                };
                if key != 27
                    || line.len() + text.len() > LIMIT
                    || !text.iter().all(|b| matches!(b, b' '..=b'~'))
                {
                    return Ok(None);
                }
                line.extend(text.iter().copied().map(char::from));
                echo.write_all(text)?;
            }
        }
        echo.flush()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_setup_never_accepts_a_partial_answer() {
        let read = |keys: &[u8]| read_answer(keys, io::sink(), None).unwrap();
        for keys in [
            b"\x1b".as_slice(),
            b"1\x03",
            b"5\x04",
            b"3",
            b"",
            b"5\x00\r",
            b"5\r\ny\r",
            b"\x1b[200~5\r\nq\r\x1b[201~",
            b"\x1b[200~8",
        ] {
            let mut source = keys;
            assert_eq!(read_answer(&mut source, io::sink(), None).unwrap(), None);
            assert!(source.is_empty());
        }
        assert_eq!(read(b"2\x7f8.51\x080\r").as_deref(), Some("8.50"));
        assert_eq!(read(b"\r").as_deref(), Some(""));
        assert_eq!(read(b"off\n").as_deref(), Some("off"));
        assert_eq!(read(b"q\r").as_deref(), Some("q"));
        assert_eq!(read(format!("5{}\r", " ".repeat(LIMIT)).as_bytes()), None);
    }
}
