// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Follows a file that its writer only adds lines to.

use super::{Calls, Shelf};
use crate::antigravity::parse_rfc3339_to_unix_secs;
use crate::completed_turn::FileStamp;
use serde_json::Value;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::slice::Iter;
use vapor_os::private_file::open_regular;

/// How far back the first looks go. One is enough when it finds as many moments as [`ENOUGH`].
/// The first is short, so that each of many sessions soon has its last words on the screen.
const BACK: [u64; 3] = [128 << 10, 1 << 20, 8 << 20];
/// Even a growing file gets at most the deepest look and its boundary byte, plus two marks.
pub(super) const LIMIT: u64 = BACK[BACK.len() - 1] + 1;
pub(super) const ENOUGH: usize = 20;
/// A longer line holds a picture or a whole file. Nobody reads that in a tile.
pub(super) const LINE: u64 = 4 << 20;
/// How many bytes tell that the file is the one of the last look.
const MARK: u64 = 256;
/// Rows with what a client sent to its model and got back are most of a record. Others say what
/// happened, so these are passed over by their first bytes, before the parsing that takes long.
const HEAVY: [&str; 2] = [r#""type":"api-request"#, r#""type":"compacted""#];

/// Puts what a row says on the shelf.
pub(super) type Take = fn(&mut Shelf, &Value);

#[derive(Default)]
pub(super) struct Tail {
    pub(super) path: PathBuf,
    seen: Option<FileStamp>,
    usage: Option<FileStamp>,
    pending: bool,
    /// How far back the next looks go.
    steps: Iter<'static, u64>,
    /// Everything before this byte was read.
    at: u64,
    /// The bytes before `at`. Where others stand, somebody wrote the file anew.
    mark: Vec<u8>,
    /// Whether `at` is inside a line that is passed over.
    inside: bool,
}

impl Tail {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            path,
            steps: BACK.iter(),
            ..Self::default()
        }
    }

    /// Whether the next deep look goes further back.
    pub(super) fn more(&self) -> bool {
        !self.steps.as_slice().is_empty()
    }

    /// A partially written line can be the next request.
    pub(super) fn complete(&self) -> bool {
        !self.inside && self.seen.is_some_and(|stamp| self.at == stamp.len)
    }

    /// Reads the lines that came since the last time, or goes further back in a `deep` look. The
    /// first look takes one step back, and a file that isn't the same any more starts over.
    pub(super) fn read(&mut self, shelf: &mut Shelf, take: Take, deep: bool) -> io::Result<()> {
        let seen = FileStamp::read(&self.path)?;
        if matches!(shelf.source, Some((crate::used::Writer::Grok, _))) {
            let usage = FileStamp::companion(vapor_proto::ProviderKind::Grok, &self.path);
            if self.seen == Some(seen) && self.usage == usage {
                return Ok(());
            }
            // Grok replaces both files. A failed refresh cannot leave
            // the previous reply marked complete. [sessions.live]
            shelf.clear_reply();
            let rows = crate::grok::rows(&self.path)?;
            shelf.entries.clear();
            shelf.output.clear();
            shelf.changed = true;
            shelf.now = 0;
            for row in rows {
                if let Some(time) = row["timestamp"]
                    .as_str()
                    .and_then(parse_rfc3339_to_unix_secs)
                {
                    shelf.now = time;
                }
                take(shelf, &row);
            }
            self.at = seen.len;
            self.steps = Iter::default();
            self.seen = Some(seen);
            self.usage = usage;
            return Ok(());
        }
        let deep = deep && self.more();
        if self.seen == Some(seen) && !self.pending && !deep {
            return Ok(());
        }
        let mut file = open_regular(&self.path)?;
        let len = file.metadata()?.len();
        let mut anew = self.seen.is_none_or(|old| old.id != seen.id);
        if anew || self.at > len || self.before(&mut file)? != self.mark {
            anew = true;
            self.steps = BACK.iter();
        }
        if (deep || anew)
            && let Some(back) = self.steps.next()
        {
            // The screen has to hear of a look that finds nothing older, too.
            shelf.changed |= !shelf.entries.is_empty();
            shelf.entries.clear();
            shelf.clear_reply();
            shelf.calls = Calls::default();
            shelf.output.clear();
            (shelf.list, shelf.tasks) = Default::default();
            // One byte more shows whether a line begins there.
            self.at = len.saturating_sub(back + 1);
            self.inside = self.at > 0;
        }
        let whole = self.at == 0;
        let remaining = len - self.at;
        file.seek(SeekFrom::Start(self.at))?;
        let input = (&mut file).take(remaining.min(LIMIT));
        self.lines(input, |line| row(line, shelf, take))?;
        // A long series of commands can fill the first look without finding
        // the main agent's last reply. Keep the same bounded lookback.
        let enough = || {
            use super::MomentKind::{Asked, Said};
            let mut requests = 0;
            let mut answered = false;
            shelf.entries.iter().rev().any(|entry| {
                requests += usize::from(entry.moment.kind == Asked);
                if shelf.reading != super::Reading::Preview {
                    // A tool-heavy exchange can push its question out of the first window.
                    if entry.moment.kind == Said {
                        answered = true;
                    }
                    (answered && requests > 0) || requests >= ENOUGH
                } else {
                    entry.moment.kind == Said || requests >= ENOUGH
                }
            })
        };
        if whole || (shelf.entries.len() >= ENOUGH && enough()) {
            self.steps = Iter::default();
        }
        self.mark = self.before(&mut file)?;
        // A partial last row starts again at its first byte. If we hit the limit, the
        // rest can already be on disk, so the next look must run even with the same stamp.
        self.pending = remaining > LIMIT;
        self.seen = Some(seen);
        Ok(())
    }

    fn before(&self, file: &mut File) -> io::Result<Vec<u8>> {
        let from = self.at.saturating_sub(MARK);
        file.seek(SeekFrom::Start(from))?;
        let mut mark = Vec::new();
        file.take(self.at - from).read_to_end(&mut mark)?;
        Ok(mark)
    }

    fn lines(&mut self, input: impl Read, mut each: impl FnMut(&[u8])) -> io::Result<()> {
        let mut input = BufReader::with_capacity(1 << 16, input);
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = input.by_ref().take(LINE).read_until(b'\n', &mut line)? as u64;
            let whole = line.ends_with(b"\n");
            // The writer is still at this line. It comes again with its end.
            if !whole && read < LINE {
                return Ok(());
            }
            self.at += read;
            if whole {
                // A line too long to parse could still start a new turn.
                each(if self.inside { &[] } else { &line });
            }
            self.inside = !whole;
        }
    }
}

/// Goes through the last part of a file, once, for the rows that have one of these words.
pub(super) fn rows_with(
    path: &Path,
    words: &[&str],
    mut each: impl FnMut(&Value),
) -> io::Result<()> {
    let mut file = open_regular(path)?;
    let from = file.metadata()?.len().saturating_sub(LIMIT);
    file.seek(SeekFrom::Start(from))?;
    let mut input = BufReader::with_capacity(1 << 16, file.take(LIMIT));
    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line)? > 0 {
        let text = String::from_utf8_lossy(&line);
        if words.iter().any(|word| text.contains(word))
            && !heavy(&line, false)
            && let Ok(row) = serde_json::from_slice(&line)
        {
            each(&row);
        }
        line.clear();
    }
    Ok(())
}

fn heavy(line: &[u8], after_answer: bool) -> bool {
    let head = String::from_utf8_lossy(&line[..line.len().min(100)]);
    if !after_answer && head.contains(r#""type":"response_item""#) {
        return true;
    }
    HEAVY.iter().any(|kind| head.contains(kind))
}

fn row(line: &[u8], shelf: &mut Shelf, take: Take) {
    if heavy(line, shelf.answered) {
        return;
    }
    let Ok(row) = serde_json::from_slice::<Value>(line) else {
        shelf.clear_reply();
        return;
    };
    // A newer Codex request may have only a response item. It can end
    // the preview of the last answer without contributing any words.
    if row["type"] == "response_item" {
        if shelf.answered {
            take(shelf, &row);
        }
        return;
    }
    let time = row["timestamp"].as_str().or(row["created_at"].as_str());
    if let Some(time) = time.and_then(parse_rfc3339_to_unix_secs) {
        shelf.now = time;
    }
    shelf.measure(line, &row);
    take(shelf, &row);
}
