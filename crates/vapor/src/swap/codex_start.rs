// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Recognize one failure before Codex takes the assignment. A diagnostic in
//! the middle of a conversation must never cause a prompt to be sent twice.

const WARNING: &[u8] = b"Warning: -c/--config is deprecated for model_reasoning_effort. Save defaults in config.toml.\r\n";
const TIMEOUT: &[u8] = b"Error: account/read failed: account/read failed: workspace routing discovery timed out (code -32603)\r\n";

/// Only the suffixes that can still match, starting at the first byte on the PTY.
#[derive(Default)]
pub(super) struct Startup {
    warning: Option<&'static [u8]>,
    error: Option<&'static [u8]>,
}

impl Startup {
    pub(super) fn watch() -> Self {
        Self {
            warning: Some(WARNING),
            error: Some(TIMEOUT),
        }
    }

    pub(super) fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if self.warning.is_none() && self.error.is_none() {
                break;
            }
            let advance = |line: &'static [u8]| {
                let line = if byte == b'\n' {
                    line.strip_prefix(b"\r").unwrap_or(line)
                } else {
                    line
                };
                line.strip_prefix(&[byte])
            };
            self.warning = self.warning.and_then(advance);
            self.error = self.error.and_then(advance);
            if self.warning == Some(b"") {
                self.warning = None;
                self.error = Some(TIMEOUT);
            }
        }
    }

    pub(super) fn timed_out(&self) -> bool {
        self.error == Some(b"")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_complete_startup_output_counts_at_every_split() {
        for line in [TIMEOUT.to_vec(), [WARNING, TIMEOUT].concat()] {
            for bytes in [
                &line,
                &line.iter().copied().filter(|&b| b != b'\r').collect(),
            ] {
                for cut in 0..=bytes.len() {
                    let mut start = Startup::watch();
                    start.feed(&bytes[..cut]);
                    assert_eq!(start.timed_out(), cut == bytes.len());
                    start.feed(&bytes[cut..]);
                    assert!(start.timed_out());
                    start.feed(b"x");
                    assert!(!start.timed_out());
                }
            }
        }
    }

    #[test]
    fn ignore_later_diagnostics_and_other_errors() {
        for before in [b"working\n".as_slice(), b"\x1b[2J", WARNING, b"\xff"] {
            let mut start = Startup::watch();
            start.feed(before);
            start.feed(WARNING);
            start.feed(TIMEOUT);
            assert!(!start.timed_out());
        }
        let mut start = Startup::default();
        start.feed(TIMEOUT);
        assert!(!start.timed_out());
    }
}
