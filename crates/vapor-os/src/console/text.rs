// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::io::{self, Write};

/// A PTY read (and its following flush) can end inside one Unicode scalar.
/// Windows stdout accepts UTF-8 on a console. A redirected stream takes bytes.
pub struct TextOutput<W> {
    writer: W,
    console: bool,
    scalar: [u8; 4],
    pending: usize,
}

impl<W: Write> TextOutput<W> {
    pub fn new(writer: W, console: bool) -> Self {
        Self {
            writer,
            console,
            scalar: [0; 4],
            pending: 0,
        }
    }

    /// End the text stream before writing any terminal reset sequences.
    pub fn finish(&mut self) -> io::Result<()> {
        if self.pending != 0 {
            self.writer.write_all("�".as_bytes())?;
            self.pending = 0;
        }
        self.flush()
    }
}

impl<W: Write> Write for TextOutput<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if !self.console || bytes.is_empty() {
            return self.writer.write(bytes);
        }
        if self.pending != 0 {
            // Retain at most three bytes between calls, then try one more.
            self.scalar[self.pending] = bytes[0];
            let scalar = &self.scalar[..=self.pending];
            match std::str::from_utf8(scalar) {
                Ok(_) => {
                    self.writer.write_all(scalar)?;
                    self.pending = 0;
                    return Ok(1);
                }
                Err(e) if e.error_len().is_none() => {
                    self.pending += 1;
                    return Ok(1);
                }
                Err(_) => {
                    self.writer.write_all("�".as_bytes())?;
                    self.pending = 0;
                    // The new byte may start another scalar or an ANSI escape.
                }
            }
        }

        match std::str::from_utf8(bytes) {
            Ok(_) => self.writer.write(bytes),
            Err(e) if e.valid_up_to() != 0 => self.writer.write(&bytes[..e.valid_up_to()]),
            Err(e) => {
                if let Some(bad) = e.error_len() {
                    self.writer.write_all("�".as_bytes())?;
                    return Ok(bad);
                }
                self.scalar[..bytes.len()].copy_from_slice(bytes);
                self.pending = bytes.len();
                Ok(bytes.len())
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Console {
        text: String,
        flushes: usize,
    }

    impl Write for Console {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.text
                .push_str(std::str::from_utf8(bytes).map_err(io::Error::other)?);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            Ok(())
        }
    }

    #[test]
    fn every_split_survives_a_flush_and_the_incomplete_tail_finishes_once() {
        let line = "\x1b[32m回覆🛠🙂⟶é\x1b[0m\r\n";
        for split in 0..=line.len() {
            let (a, b) = line.as_bytes().split_at(split);
            let mut out = TextOutput::new(Console::default(), true);
            out.write_all(a).unwrap();
            out.flush().unwrap();
            assert_eq!(out.writer.flushes, 1);
            assert_eq!(out.writer.text, &line[..line.floor_char_boundary(split)]);
            for byte in b {
                out.write_all(&[*byte]).unwrap();
                out.flush().unwrap();
                assert!(out.pending <= 3);
            }
            out.write_all(&[0xf0]).unwrap();
            out.flush().unwrap();
            assert_eq!(out.writer.text, line);
            out.finish().unwrap();
            out.finish().unwrap();
            assert_eq!(out.writer.text, format!("{line}�"));
        }
    }

    #[test]
    fn damaged_text_retains_the_next_escape_and_bytes_survive_redirection() {
        let mut out = TextOutput::new(Console::default(), true);
        let mut pipe = TextOutput::new(Vec::new(), false);
        let chunks: [&[u8]; 4] = [b"\xe5", b"\x90", b"\x1b[0m\xf8done", b"\xf0\x9f"];
        for bytes in chunks {
            out.write_all(bytes).unwrap();
            pipe.write_all(bytes).unwrap();
            pipe.flush().unwrap();
            assert_eq!(pipe.pending, 0);
        }
        pipe.finish().unwrap();
        out.finish().unwrap();
        assert_eq!(out.writer.text, "�\x1b[0m�done�");
        assert_eq!(pipe.writer, chunks.concat());
    }
}
