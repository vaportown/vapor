// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] Read client records on demand. A turn can span many
//! tool calls, so the live tile's window of moments cannot identify a reply.

mod antigravity;
mod rollouts;
#[cfg(test)]
mod tests;
mod turns;

pub use rollouts::{Reader, reader};

use super::{clean, is_question_reply, is_vapor_automated_prompt, mission_request, redact_secrets};
use crate::completed_turn::FileStamp;
use crate::manager_turn::{find_transcript, own_folder};
use crate::questions::available;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use vapor_os::private_file::{file_identity, open_regular_below, owned_single_file};
use vapor_proto::{AccountRecord, ProviderKind};

/// A new look can return at most this many replies for one session.
pub const DEPTH: usize = 128;
/// Bound a single file read, even while the writer appends.
const WINDOW: u64 = 2 << 20;
const HEADER: u64 = 256 << 10;
const LINES: usize = 8192;
const EXCHANGE: usize = 256 << 10;

/// Omit Debug. Words belong only in the response to the person.
pub struct Reply {
    pub id: [u8; 32],
    pub at_ms: u64,
    pub position: u64,
    pub prompt: String,
    pub answer: String,
}

/// One conversation in transcript order, oldest first.
pub struct History {
    source: Sha256,
    pub rows: VecDeque<Reply>,
    pub partial: bool,
}

fn field(digest: &mut Sha256, bytes: &[u8]) {
    digest.update((bytes.len() as u64).to_le_bytes());
    digest.update(bytes);
}

/// Clients can mark either a message or one of its text parts as private.
pub fn public_message(row: &Value) -> bool {
    available(row) && public_parts(&row["content"])
}

fn public_parts(content: &Value) -> bool {
    content
        .as_array()
        .is_none_or(|parts| parts.iter().all(available))
}

/// As for live Home text, remove terminal control sequences before redacting
/// and redact before cutting a preview, which could otherwise show part of a key.
pub fn screen(text: &str, most: usize) -> String {
    redact_secrets(&clean(text, most))
}

impl History {
    pub fn new(provider: &str, path: &Path) -> Self {
        let mut source = Sha256::new();
        field(&mut source, b"vapor-reply-v1");
        field(&mut source, provider.as_bytes());
        field(&mut source, path.as_os_str().as_encoded_bytes());
        Self {
            source,
            rows: VecDeque::new(),
            partial: false,
        }
    }

    /// Position is absolute in the client record. Equal words written at
    /// the same time remain distinct even after the window moves forward.
    pub fn push(&mut self, position: u64, at_ms: u64, native: &str, prompt: &str, answer: &str) {
        let prompt = prompt.trim();
        if prompt.is_empty()
            || answer.trim().is_empty()
            || is_vapor_automated_prompt(prompt.strip_prefix("/btw ").unwrap_or(prompt))
            || is_question_reply(prompt)
            || mission_request(prompt) != prompt
            || [
                "<agent-message",
                "<teammate-message",
                "<cross-session-message",
                "<subagent_notification>",
                "<task-notification>",
                "Another Claude session",
            ]
            .iter()
            .any(|prefix| prompt.starts_with(prefix))
        {
            return;
        }
        if prompt.len().saturating_add(answer.len()) > EXCHANGE {
            self.partial = true;
            return;
        }
        let mut digest = self.source.clone();
        digest.update(position.to_le_bytes());
        digest.update(at_ms.to_le_bytes());
        for text in [native, prompt, answer] {
            field(&mut digest, text.as_bytes());
        }
        let prompt = screen(prompt, EXCHANGE);
        let answer = screen(answer, EXCHANGE);
        if prompt.is_empty() || answer.is_empty() {
            return;
        }
        if self.rows.len() == DEPTH {
            self.rows.pop_front();
            self.partial = true;
        }
        self.rows.push_back(Reply {
            id: digest.finalize().into(),
            at_ms,
            position,
            prompt,
            answer,
        });
    }
}

pub fn read(
    files: &mut Reader,
    login: &AccountRecord,
    home: &Path,
    cwd: &str,
    id: &str,
) -> Option<History> {
    let root = own_folder(login, home);
    if !root.is_absolute() {
        return None;
    }
    let kind = login.provider;
    let (mut path, branch) = if kind == ProviderKind::Codex {
        files.selected(&root, id)?
    } else {
        (
            find_transcript(login, home, cwd, id, true, |_, _| {})?,
            false,
        )
    };
    let compact = (kind == ProviderKind::Antigravity).then(|| path.clone());
    if compact.is_some() {
        path.set_file_name("transcript_full.jsonl");
    }
    let path = path.as_path();
    let (stamp, file) = open(&root, path)?;
    let history = History::new(kind.as_str(), &path.canonicalize().ok()?);
    let history = if kind == ProviderKind::Grok {
        let before = FileStamp::companion(kind, path);
        let mut history = history;
        crate::grok::replies(path, &mut history).ok()?;
        if FileStamp::companion(kind, path) != before {
            return None;
        }
        history
    } else if let Some(compact) = compact {
        let (before, short) = open(&root, &compact)?;
        let (short, _) = suffix(short, before, None)?;
        let (full, _) = suffix(file, stamp, None)?;
        let result = antigravity::read(history, &short, &full)?;
        if FileStamp::read(&compact).ok()? != before {
            return None;
        }
        result
    } else {
        let codex = (kind == ProviderKind::Codex).then_some((id, branch));
        let (bytes, omitted) = suffix(file, stamp, codex)?;
        let mut result = lines(history, kind, &bytes.data, bytes.start)?;
        result.partial |= omitted || branch;
        result
    };
    (FileStamp::read(path).ok()? == stamp).then_some(history)
}

fn open(root: &Path, path: &Path) -> Option<(FileStamp, File)> {
    let stamp = FileStamp::read(path).ok()?;
    let info = owned_single_file(path).ok()??;
    let file = open_regular_below(root, path.strip_prefix(root).ok()?).ok()?;
    (file_identity(&info) == stamp.id && file_identity(&file.metadata().ok()?) == stamp.id)
        .then_some((stamp, file))
}

struct Suffix {
    start: u64,
    data: Vec<u8>,
}

fn suffix(mut file: File, stamp: FileStamp, codex: Option<(&str, bool)>) -> Option<(Suffix, bool)> {
    let start = stamp.len.saturating_sub(WINDOW);
    let mut omitted = false;
    if start != 0 || codex.is_some() && stamp.len != 0 {
        // A fork can include somebody else's earlier or forgotten words.
        // Inspect the header even when it lies outside the requested suffix.
        let mut header = Vec::new();
        BufReader::new((&mut file).take(HEADER))
            .read_until(b'\n', &mut header)
            .ok()?;
        let row: Value = serde_json::from_slice(&header).ok()?;
        if !header.ends_with(b"\n") || copied(&row) {
            return None;
        }
        if let Some((id, branch)) = codex {
            omitted = rollouts::inherited(&row, id, branch)?;
        }
    }
    let size = stamp.len - start;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut data = Vec::with_capacity(size as usize);
    file.take(size).read_to_end(&mut data).ok()?;
    (data.len() as u64 == size).then_some((Suffix { start, data }, omitted))
}

fn copied(row: &Value) -> bool {
    row["forkedFrom"].is_object()
        || row["payload"]["forked_from_id"].is_string()
        || (row["type"] == "session_meta"
            && (row["payload"]["source"]["subagent"].is_object()
                || row["payload"]["source"] == "subagent"
                || row["payload"]["thread_source"] == "tui_side_chat"))
}

fn window(bytes: &[u8], start: u64) -> Option<(u64, impl Iterator<Item = &[u8]>)> {
    // Limit the newest lines, not the oldest ones inside the byte window.
    let cut = bytes
        .rsplitn(LINES + 2, |b| *b == b'\n')
        .nth(LINES + 1)
        .map_or(0, <[u8]>::len);
    if cut > 0 && start == 0 {
        let header = bytes.split(|b| *b == b'\n').next()?;
        if copied(&serde_json::from_slice(header).ok()?) {
            return None;
        }
    }
    let mut offset = start + cut as u64;
    let mut input = bytes[cut..].split_inclusive(|b| *b == b'\n');
    if offset != 0 {
        offset += input.next()?.len() as u64;
    }
    Some((offset, input))
}

fn lines(mut history: History, kind: ProviderKind, bytes: &[u8], start: u64) -> Option<History> {
    let (mut offset, input) = window(bytes, start)?;
    history.partial = offset != 0;
    let mut turn = if history.partial {
        turns::Turn::after_gap(kind)
    } else {
        turns::Turn::default()
    };
    let mut log = turns::Log::new(&mut history);
    for line in input {
        if !line.ends_with(b"\n") {
            log.history.partial = true;
            break;
        }
        let position = offset;
        offset += line.len() as u64;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(mut row) = serde_json::from_slice::<Value>(line) else {
            turn.discard(&mut log, kind);
            continue;
        };
        if copied(&row) {
            return None;
        }
        if kind == ProviderKind::Claude
            && row["type"] == "assistant"
            && row.get("message").is_none()
        {
            // The shared completion reader checks stop reasons and tool
            // calls inside message. Keep the envelope's flags and UUID.
            let fields = row.as_object_mut()?;
            let message = ["id", "role", "content", "model", "stop_reason"]
                .into_iter()
                .filter_map(|key| fields.remove(key).map(|v| (key.to_owned(), v)))
                .collect();
            fields.insert("message".into(), Value::Object(message));
        }
        turn.record(&mut log, kind, &row, position);
    }
    turn.end(&mut log);
    Some(history)
}
