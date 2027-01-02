// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What a conversation did last, from the end of its client's own record.
//!
//! A record can be gigabytes. The first looks read its end, and each later one reads what is
//! new. The words stay in memory, so nothing here may put one into a log or an error.

mod antigravity;
mod claude;
mod codex;
mod doing;
pub mod replies;
mod tail;
mod tasks;
mod workflows;

use crate::claude_usage::strip_ansi;
use crate::manager_turn::transcript;
use crate::used::{Memory, Writer};
use doing::Calls;
pub use doing::{Doing, command};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use tail::{LINE, Tail, Take};
use tasks::Tasks;
use vapor_core::followup::{is_question_reply, is_vapor_automated_prompt};
use vapor_core::secrets::redact_secrets;
use vapor_os::private_file::open_regular;
use vapor_proto::home::{
    LineKind, Live, MOMENTS, Moment, MomentKind, MomentLine, RecentTurn, Secs,
};
use vapor_proto::{AccountRecord, ProviderKind};
use workflows::{Runs, Told};

/// The most characters of a text, and of a line that came back or changed.
const TEXT: usize = vapor_proto::home::Recent::PREVIEW;
const WIDTH: usize = 200;
/// An output keeps its last lines, and an edit its first ones.
const OUTPUT: usize = 12;
const CHANGED: usize = 24;
/// The most bytes of words that one conversation keeps.
const WORDS: usize = 48 << 10;
/// What says best what a tool was used for, among all that it was given.
const TELLING: &str = "subject summary description query pattern url title skill reason message \
                       Message path file_path Role prompt Prompt Action";

/// OpenCode stores messages in SQLite. The daemon supplies the selected
/// exchanges in transcript order. Apply the same limits and redaction as
/// for the file-backed clients, after joining each answer's text parts.
pub fn opencode(
    messages: impl Iterator<Item = (Secs, MomentKind, String)>,
    detail: bool,
) -> Vec<Moment> {
    let mut shelf = Shelf {
        reading: if detail {
            Reading::Detail
        } else {
            Reading::Preview
        },
        ..Shelf::default()
    };
    for (at, kind, text) in messages {
        shelf.now = at;
        shelf.words(kind, &text);
    }
    shelf.trim();
    shelf
        .entries
        .into_iter()
        .map(|mut entry| {
            hide_secrets(&mut entry.moment);
            entry.moment
        })
        .collect()
}

/// The record of one file-backed conversation.
pub struct Record {
    tail: Tail,
    take: Take,
    shelf: Shelf,
    rollouts: Option<SystemTime>,
    runs: Option<Runs>,
    antigravity: bool,
}

fn folder_changed(path: &Path) -> Option<SystemTime> {
    path.parent()?.metadata().ok()?.modified().ok()
}

impl Record {
    /// [sessions.open] Only the selected conversation keeps the full exchange.
    /// Set this before the first read.
    pub fn for_detail(mut self) -> Self {
        self.shelf.reading = Reading::Detail;
        self
    }

    /// [sessions.open] Read the full exchange with the client's block
    /// boundaries and whitespace rules for verifying a completion receipt.
    pub fn for_receipt(mut self) -> Self {
        self.shelf.reading = Reading::Receipt;
        self
    }

    /// Finds the conversation `id` that a login's client had in `cwd`.
    pub fn find(login: &AccountRecord, home: &Path, cwd: &str, id: &str) -> Option<Self> {
        let mut path = transcript(login, home, cwd, id)?;
        let (take, writer): (Take, Writer) = match login.provider {
            ProviderKind::Claude => (claude::take, Writer::Claude),
            ProviderKind::Codex => (codex::take, Writer::Codex),
            ProviderKind::Grok => (grok, Writer::Grok),
            ProviderKind::Antigravity => {
                // This one shortens long texts. The one beside it doesn't.
                path.set_file_name("transcript_full.jsonl");
                (antigravity::take, Writer::Antigravity)
            }
        };
        let shelf = Shelf {
            source: Some((writer, id.to_owned())),
            cwd: cwd.into(),
            home: home.into(),
            ..Shelf::default()
        };
        let rollouts = (login.provider == ProviderKind::Codex)
            .then(|| folder_changed(&path))
            .flatten();
        let runs = (login.provider == ProviderKind::Claude).then(|| Runs::new(&path));
        let tail = Tail::new(path);
        Some(Self {
            tail,
            take,
            shelf,
            rollouts,
            runs,
            antigravity: login.provider == ProviderKind::Antigravity,
        })
    }

    /// Codex can start another file for the same ID. Look up the newest rollout only
    /// when the directory changes, so an ordinary append needs no directory scan.
    pub fn follow_rollout(&mut self, find: impl FnOnce() -> Option<Self>) {
        if let Some(before) = self.rollouts
            && let Some(now) = folder_changed(&self.tail.path)
            && before != now
            && let Some(mut latest) = find()
        {
            if latest.tail.path != self.tail.path {
                latest.shelf.reading = self.shelf.reading;
                latest.shelf.changed = true;
                *self = latest;
            } else {
                self.rollouts = Some(now);
            }
        }
    }

    /// Reports a change to the visible moments or the last reply's status.
    /// A `deep` look also goes back to older moments.
    pub fn read(&mut self, deep: bool) -> io::Result<bool> {
        let turn = self.recent_turn();
        let read = self.tail.read(&mut self.shelf, self.take, deep);
        self.shelf.trim();
        // A task can finish before its launch row, or wake up again without
        // a new call. Only reconcile the bounded set that survived this read.
        for entry in &mut self.shelf.entries {
            if entry.moment.kind == MomentKind::Agent
                && let Some(open) = self.shelf.told.running(&entry.call)
                && entry.moment.open != open
            {
                entry.moment.open = open;
                self.shelf.changed = true;
            }
        }
        read.map(|()| std::mem::take(&mut self.shelf.changed) || turn != self.recent_turn())
    }

    /// What the person asked first. A copy begins with what they asked in another conversation,
    /// and they may have made Vapor forget that one.
    pub fn first_request(&self) -> Option<String> {
        self.first().ok().flatten().flatten()
    }

    /// Whether the person asked for anything here, or in the conversation that this one copies.
    /// A long record has something in it, and so may one that can't be read.
    pub fn is_used(&self) -> bool {
        let size = self.tail.path.metadata().map(|file| file.len());
        size.is_ok_and(|size| size > LINE) || !matches!(self.first(), Ok(None))
    }

    /// The first request, without its words when they come from another conversation.
    fn first(&self) -> io::Result<Option<Option<String>>> {
        let mut shelf = Shelf::default();
        if matches!(self.shelf.source, Some((Writer::Grok, _))) {
            return Ok(crate::grok::first_request(&self.tail.path)?.map(Some));
        }
        let start = open_regular(&self.tail.path)?.take(LINE);
        for line in BufReader::new(start).split(b'\n') {
            let Ok(row) = serde_json::from_slice::<Value>(&line?) else {
                continue;
            };
            if row["forkedFrom"].is_object() || row["payload"]["forked_from_id"].is_string() {
                return Ok(Some(None));
            }
            (self.take)(&mut shelf, &row);
            let mut said = shelf.entries.drain(..).map(|entry| entry.moment);
            if let Some(asked) = said.find(|moment| moment.kind == MomentKind::Asked) {
                return Ok(Some(Some(asked.text)));
            }
        }
        Ok(None)
    }

    /// What the client does, or what it did last.
    pub fn doing(&self) -> Option<Doing> {
        self.shelf.calls.doing()
    }

    /// Only reported output, never the size of a command, its input, or its
    /// result. An unchanged file also ages out of the window.
    pub fn last_output(&self, now: Secs) -> Option<Live> {
        let at = self
            .shelf
            .output
            .iter()
            .map(|(_, at, _)| *at)
            .filter(|at| *at <= now)
            .max()?;
        Some(Live::Output {
            at,
            count: self.output(now),
        })
    }

    fn output(&self, now: Secs) -> u64 {
        self.shelf
            .output
            .iter()
            .filter(|(_, at, _)| {
                now.checked_sub(*at)
                    .is_some_and(|age| age < vapor_proto::home::OUTPUT_WINDOW)
            })
            .fold(0u64, |total, (_, _, count)| total.saturating_add(*count))
    }

    /// How far the client's workflows are, the oldest first, or the agent in a list of its own.
    pub fn steps(&mut self, now: SystemTime) -> Vec<Live> {
        let told = &mut self.shelf.told;
        let runs = self.runs.as_mut();
        let mut steps = runs.map_or_else(Vec::new, |runs| runs.steps(&self.tail.path, told, now));
        steps.extend(self.shelf.list.clone());
        steps
    }

    /// How many commands run beside the turn, when the record says so. That is Antigravity's.
    pub fn beside(&mut self) -> u32 {
        if self.antigravity {
            self.shelf.tasks.count(&self.tail.path)
        } else {
            0
        }
    }

    /// Whether the next deep look goes further back. What it finds stands before these moments.
    pub fn more(&self) -> bool {
        self.tail.more()
    }

    /// [sessions.live] The boundary survives later calls and hidden prompts.
    pub fn recent_turn(&self) -> RecentTurn {
        let shelf = &self.shelf;
        RecentTurn {
            start: shelf.first,
            asked_at: shelf.asked_at,
            answered: shelf.answered
                && self.tail.complete()
                && shelf.entries.len() > shelf.first
                && shelf.entries.back().is_some_and(|entry| {
                    entry.moment.kind == MomentKind::Said && !entry.moment.open
                }),
        }
    }

    /// [sessions.live] The complete answer to the current request, if available.
    pub fn last_reply(&self) -> Option<Moment> {
        let entry = self.shelf.entries.back()?;
        if !self.recent_turn().answered {
            return None;
        }
        let mut reply = entry.moment.clone();
        if !entry.public {
            hide_secrets(&mut reply);
        }
        (!reply.text.trim().is_empty()).then_some(reply)
    }

    /// The newest moments, oldest first. Anybody can look over the person's shoulder, so their
    /// passwords and keys are replaced, once in each text.
    pub fn moments(&mut self) -> Vec<Moment> {
        let entries = self.shelf.entries.iter_mut().map(|entry| {
            let moment = &mut entry.moment;
            if !std::mem::replace(&mut entry.public, true) {
                hide_secrets(moment);
            }
            if !moment.open {
                return moment.clone();
            }
            // Antigravity records the proposed changes before it asks for permission.
            Moment {
                text: moment.text.clone(),
                lines: Vec::new(),
                added: None,
                removed: None,
                ..*moment
            }
        });
        entries.collect()
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Reading {
    #[default]
    Preview,
    Detail,
    Receipt,
}

fn grok(shelf: &mut Shelf, row: &Value) {
    let Some(text) = row["text"].as_str() else {
        return;
    };
    match row["role"].as_str() {
        Some("user") => shelf.words(MomentKind::Asked, text),
        Some("assistant") => {
            shelf.words(MomentKind::Said, text);
            shelf.answered &= row["complete"] == true;
            if let Some(count) = row["outputTokens"].as_u64().filter(|n| *n > 0) {
                // This snapshot has only one output count, for the latest request.
                shelf.output.push_back((0, shelf.now, count));
            }
        }
        _ => {}
    }
}

/// The moments of a conversation while its record is read.
#[derive(Default)]
struct Shelf {
    reading: Reading,
    source: Option<(Writer, String)>,
    /// The last answers by ID, time, and output. Keep no words for metering.
    output: VecDeque<(u64, Secs, u64)>,
    entries: VecDeque<Entry>,
    /// Count of retained entries before the current request.
    first: usize,
    asked_at: Option<Secs>,
    /// Whether the newest turn has an answer, including turns whose
    /// opening words stay out of the list.
    answered: bool,
    claude_reply: claude::Reply,
    calls: Calls,
    told: Told,
    /// The agent's own list of steps, and the commands that it left in the background.
    list: Option<Live>,
    tasks: Tasks,
    /// When the row was written that is being read.
    now: Secs,
    changed: bool,
    cwd: PathBuf,
    home: PathBuf,
}

struct Entry {
    /// The call behind the moment. Its result names the same one.
    call: String,
    moment: Moment,
    /// Whether a screen can have it as it is. A new or changed one can hold a secret.
    public: bool,
}

/// Keep the brief or task from a mission opening, before a long log can crowd it out.
/// An ordinary request can have the same headings, so check how Vapor addresses the agent.
pub fn mission_request(text: &str) -> Cow<'_, str> {
    const CHAT: &str = "You are the chat of a Vapor mission. The person talks to you here.";
    const RESTART: &str = "\n\nYou began this before, and Vapor can't bring that conversation \
                           back. This came after it:\n\n";
    let prompt = text.trim_start();
    if prompt.starts_with(CHAT) {
        let brief = prompt.split_once("\n\nThe brief:\n\n");
        return Cow::Borrowed(brief.map_or("", |(_, brief)| brief));
    }
    let first = prompt.lines().next().unwrap_or_default();
    if first.starts_with("You are ")
        && first.contains(", a worker of the Vapor mission \"")
        && first.contains("\". Do the work below and nothing else.")
    {
        let work = prompt.split_once("\n\nYour work:\n\n");
        let task = work.map_or("", |(_, task)| task);
        if let Some((task, next)) = task.split_once(RESTART) {
            return Cow::Owned(format!("{task}\n\n{next}"));
        }
        return Cow::Borrowed(task);
    }
    Cow::Borrowed(text)
}

// [sessions.chapters] A reader can follow the latest progress message
// through to its end, including while the agent is waiting on a tool.
fn read_in_full(kind: MomentKind) -> bool {
    matches!(
        kind,
        MomentKind::Asked | MomentKind::Said | MomentKind::Update
    )
}

impl Shelf {
    fn clear_reply(&mut self) {
        self.first = self.entries.len();
        self.asked_at = None;
        self.answered = false;
        self.claude_reply = claude::Reply::default();
    }

    fn add(&mut self, call: &str, kind: MomentKind, text: &str) -> &mut Entry {
        self.changed = true;
        let most = if self.reading != Reading::Preview && read_in_full(kind) {
            LINE as usize
        } else {
            TEXT
        };
        self.entries.push_back(Entry {
            call: call.to_owned(),
            moment: Moment {
                at: self.now,
                kind,
                open: matches!(kind, MomentKind::Ran | MomentKind::Edited) && !call.is_empty(),
                text: clean(text, most),
                lines: Vec::new(),
                added: None,
                removed: None,
            },
            public: false,
        });
        let last = self.entries.len() - 1;
        &mut self.entries[last]
    }

    /// The moment whose result came.
    fn result(&mut self, call: &str, finished: bool) -> Option<&mut Moment> {
        let its = |entry: &&mut Entry| !call.is_empty() && entry.call == call;
        let entry = self.entries.iter_mut().rev().find(its)?;
        if entry.moment.open && !finished {
            return None;
        }
        self.changed = true;
        (entry.moment.open, entry.public) = (false, false);
        Some(&mut entry.moment)
    }

    /// Use the same answer identities and counts as usage accounting. A
    /// conversation can repeat a response across several content blocks.
    fn measure(&mut self, line: &[u8], row: &Value) {
        let Some((writer, id)) = &self.source else {
            return;
        };
        let reports = match writer {
            Writer::Claude => {
                row["message"]["usage"].is_object() && crate::claude::main_record(row)
            }
            Writer::Codex => row["type"] == "token_usage_record",
            Writer::Antigravity => row["output_tokens"].is_number(),
            Writer::ClaudeCalls | Writer::Grok => false,
        };
        if !reports {
            return;
        }
        for answer in writer.read(line, id, &mut Memory::default()) {
            let Some(tokens) = answer.tokens.filter(|t| t.output > 0) else {
                continue;
            };
            if let Some((_, _, count)) =
                self.output.iter_mut().find(|(key, _, _)| *key == answer.id)
            {
                *count = (*count).max(tokens.output);
                continue;
            }
            if self.output.len() == 64 {
                self.output.pop_front();
            }
            self.output.push_back((answer.id, answer.at, tokens.output));
        }
    }

    /// What the person or the agent wrote. Vapor types into sessions, too, and that is neither.
    fn words(&mut self, kind: MomentKind, text: &str) {
        self.answered = kind == MomentKind::Said && !text.trim().is_empty();
        let text = if kind == MomentKind::Asked {
            self.first = self.entries.len();
            self.asked_at = (self.now != 0).then_some(self.now);
            self.output.clear();
            if is_vapor_automated_prompt(text) || is_question_reply(text) {
                return;
            }
            mission_request(text)
        } else {
            Cow::Borrowed(text)
        };
        if !text.trim().is_empty() {
            self.add("", kind, &text);
        }
    }

    /// A tool that has no kind of its own.
    fn used(&mut self, call: &str, name: &str, given: &Value) -> &mut Entry {
        let mut text = name.trim_start_matches("mcp__").replace("__", " ");
        let question = given["questions"][0]["question"].as_str();
        let telling = TELLING.split(' ').find_map(|key| given[key].as_str());
        if let Some(telling) = question.or(telling) {
            text = format!("{text} {telling}");
        }
        self.add(call, MomentKind::Used, &text)
    }

    fn agent(&mut self, id: &str, label: &str, open: bool) {
        // Several events describe the same child. Only its last state matters.
        if let Some(at) = self
            .entries
            .iter()
            .rposition(|entry| entry.moment.kind == MomentKind::Agent && entry.call == id)
        {
            self.entries.remove(at);
            if at < self.first {
                self.first -= 1;
            }
        }
        let name = clean(label, 96);
        let entry = self.add(id, MomentKind::Agent, &name);
        entry.moment.open = open;
    }

    /// A path as a person names it from the session's folder.
    fn file(&self, path: &str) -> String {
        let inside = |folder: &Path| {
            let rest = Path::new(path).strip_prefix(folder).ok()?.to_str()?;
            (!rest.is_empty()).then(|| rest.to_owned())
        };
        let own = inside(&self.cwd).or_else(|| Some(format!("~/{}", inside(&self.home)?)));
        own.unwrap_or_else(|| path.to_owned())
    }

    /// Keeps the newest moments that fit.
    fn trim(&mut self) {
        // [sessions.chapters] Preserve the latest reply, progress, and public
        // reasoning summary even when the rest of the turn is all tool calls.
        // Fill the remaining space from the end, then restore transcript order.
        if !self.changed {
            return;
        }
        let mut room = WORDS;
        let mut places = MOMENTS;
        let mut kept = vec![false; self.entries.len()];
        // The latest request, update, and answer are bounded by the transcript
        // line reader. Leave the regular preview budget for the other moments.
        let full = self.reading != Reading::Preview;
        let mut save = |(i, entry): (usize, &Entry), exchange: bool| {
            if kept[i] || places == 0 {
                return;
            }
            let lines = entry.moment.lines.iter().map(|line| line.text.len());
            let words = if full && exchange {
                0
            } else {
                entry.moment.text.len() + lines.sum::<usize>()
            };
            if words <= room {
                kept[i] = true;
                room -= words;
                places -= 1;
            }
        };
        let newest = || self.entries.iter().enumerate().rev();
        for kind in [
            MomentKind::Said,
            MomentKind::Update,
            MomentKind::ReasoningSummary,
            MomentKind::Asked,
        ] {
            if let Some(found) = newest().find(|(_, entry)| entry.moment.kind == kind) {
                save(found, read_in_full(kind));
            }
        }
        newest()
            .filter(|(_, entry)| entry.moment.kind == MomentKind::Agent)
            .take(8)
            .for_each(|entry| save(entry, false));
        newest().take(MOMENTS).for_each(|entry| save(entry, false));
        self.first = kept.iter().take(self.first).filter(|&&keep| keep).count();
        let mut kept = kept.into_iter();
        self.entries.retain(|_| kept.next().unwrap_or_default());
    }
}

/// Puts `[redacted]` in place of what looks like a secret. A private key takes several lines, so
/// all of them are looked at together.
fn hide_secrets(moment: &mut Moment) {
    moment.text = redact_secrets(&moment.text);
    let lines: Vec<_> = moment.lines.iter().map(|line| &line.text[..]).collect();
    let lines = redact_secrets(&lines.join("\n"));
    for (line, text) in moment.lines.iter_mut().zip(lines.split('\n')) {
        text.clone_into(&mut line.text);
    }
}

/// Puts the last lines of what came back under a moment.
fn came_back(moment: &mut Moment, text: &str, kind: LineKind) {
    let lines = text.rsplit('\n').map(|line| clean(line, WIDTH));
    let lines = lines.filter(|line| !line.is_empty()).take(OUTPUT);
    moment.lines = lines.map(|text| MomentLine { kind, text }).collect();
    moment.lines.reverse();
}

/// Puts what a command printed under a moment. Some fail without a word.
fn printed(moment: &mut Moment, text: &str, code: i64) {
    if code == 0 {
        return came_back(moment, text, LineKind::Plain);
    }
    came_back(moment, text, LineKind::Failed);
    if moment.lines.is_empty() {
        came_back(moment, &format!("Exit code {code}"), LineKind::Failed);
    }
}

/// The step started, but its proposed changes may have landed only in part.
fn stopped(moment: &mut Moment) {
    (moment.added, moment.removed) = (None, None);
    came_back(moment, "Stopped while it ran", LineKind::Plain);
}

/// Keep the proposal and its outcome. The client's instructions to the model
/// and the lines of a proposed edit don't belong in the preview.
fn unsuccessful(moment: &mut Moment, refused: bool) {
    failed_tool(moment, if refused { "refused" } else { "failed" });
}

fn failed_tool(moment: &mut Moment, reason: &str) {
    let tool = match moment.kind {
        MomentKind::Ran => "Command ",
        MomentKind::Edited => "Edit ",
        _ => "",
    };
    moment.kind = MomentKind::Used;
    moment.text.insert_str(0, tool);
    (moment.added, moment.removed) = (None, None);
    came_back(moment, reason, LineKind::Failed);
}

/// Counts the lines that an edit changed, and puts the first ones under a moment.
fn edited<'a>(moment: &mut Moment, lines: impl IntoIterator<Item = (LineKind, &'a str)>) {
    let (mut added, mut removed) = (0, 0);
    moment.lines.clear();
    for (kind, text) in lines {
        match kind {
            LineKind::Added => added += 1,
            _ => removed += 1,
        }
        if moment.lines.len() < CHANGED {
            let text = clean(text, WIDTH);
            moment.lines.push(MomentLine { kind, text });
        }
    }
    (moment.added, moment.removed) = (Some(added), Some(removed));
}

/// All lines of a text that came or went as a whole.
fn whole(kind: LineKind, text: &Value) -> impl Iterator<Item = (LineKind, &str)> {
    let lines = text.as_str().unwrap_or_default().lines();
    lines.map(move |line| (kind, line))
}

/// The changed lines of a patch. What stands before the first `@@` has the same signs.
fn unified(patch: &str) -> impl Iterator<Item = (LineKind, &str)> {
    let lines = patch.lines().skip_while(|line| !line.starts_with("@@"));
    lines.filter_map(signed)
}

fn signed(line: &str) -> Option<(LineKind, &str)> {
    let kind = match line.as_bytes().first()? {
        b'+' => LineKind::Added,
        b'-' => LineKind::Removed,
        _ => return None,
    };
    Some((kind, &line[1..]))
}

/// A text as it stands on a terminal, in at most `most` characters. Of everything that acts on
/// a terminal, only line breaks stay.
fn clean(text: &str, most: usize) -> String {
    let mut out = String::new();
    for line in text.split('\n').skip_while(|line| line.trim().is_empty()) {
        // No character takes more than four bytes, so this is enough.
        if out.len() > most * 4 {
            break;
        }
        // A progress bar writes over its own line, and only what it wrote last stays.
        let line = line.trim_end_matches('\r').rsplit('\r').next();
        let line = line.unwrap_or_default();
        // Nobody sees more of a line than this, and it can be megabytes.
        let near = line.char_indices().nth(most * 4);
        let near = strip_ansi(near.map_or(line, |(end, _)| &line[..end]));
        out.extend(near.replace('\t', "    ").chars().filter(|c| !acts(*c)));
        out.push('\n');
    }
    out.truncate(out.trim_end().len());
    if out.chars().nth(most).is_some() {
        // Half a key is harder to recognize than a whole one.
        out = redact_secrets(&out);
    }
    if let Some((end, _)) = out.char_indices().nth(most) {
        out.truncate(end);
        out.push('…');
    }
    // What was cut would stay in memory.
    out.shrink_to_fit();
    out
}

/// Whether a character does something to the ones around it, such as turning their order.
fn acts(c: char) -> bool {
    let turns = ['\u{61c}', '\u{200e}', '\u{200f}'].contains(&c);
    turns || c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{206f}')
}

#[cfg(test)]
mod tests;
