// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What each client records about the tokens a model used.
//!
//! A client writes the same answer more than once: on several lines, into the copy that a
//! subagent starts from, and into the file of another login. So an answer has an ID that stays
//! the same in all of these places, and whoever adds up counts each ID once.
//!
//! OpenCode isn't here. Vapor reads none of its files, so what it used is never known.

use crate::antigravity::parse_rfc3339_to_unix_secs;
use memchr::memmem::Finder;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::sync::OnceLock;
use vapor_core::recording::{Count, Entry, Included, Thread};
use vapor_proto::ProviderKind;

mod agents;
mod files;

pub use agents::Agent;
pub use files::{Helpers, Reader};

/// The tokens of one answer. None of them is in two of these.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// Kept for an hour instead of five minutes, which costs more.
    pub cache_write_hour: u64,
    pub output: u64,
}

impl Tokens {
    fn split(layout: Included, raw: [u64; 5]) -> Option<Self> {
        let [input, cache_read, cache_write, cache_write_hour, output] = layout.split(raw)?;
        Some(Self {
            input,
            cache_read,
            cache_write,
            cache_write_hour,
            output,
        })
    }
}

/// One answer of a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// The same wherever this answer stands.
    pub id: u64,
    /// When it came, in Unix seconds.
    pub at: u64,
    /// Empty when the client doesn't say.
    pub model: String,
    /// `None` when the client says that a model answered, but not how much it used.
    pub tokens: Option<Tokens>,
}

/// Who wrote a file, and what for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Writer {
    /// A conversation of Claude Code, or one of its subagents.
    Claude,
    /// The calls with which Claude Code shortens a conversation. They stand nowhere else.
    ClaudeCalls,
    Codex,
    Antigravity,
    Grok,
}

/// What a line needs to know of the lines before it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Memory {
    /// The calls that wait for their answer: the row that an answer names, and the model.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    calls: Vec<(u64, String)>,
    /// A running total of Codex says nothing new here. Either the record of an answer came
    /// before it, or this is a helper, which starts with its parent's total.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    says: bool,
    /// Codex answers in fast mode from here on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    fast: bool,
}

/// More calls than this never run at the same time. An older one was given up.
const CALLS: usize = 64;

/// How far a file was read. Kept beside the sums, so that a daemon that starts again goes on
/// from there.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    /// Everything before this byte was read.
    at: u64,
    /// Stands for the bytes before `at`. When it is another one, somebody wrote the file anew.
    mark: u64,
    #[serde(default)]
    memory: Memory,
    #[serde(default, skip_serializing_if = "agents::Tracker::empty")]
    agents: agents::Tracker,
}

/// A longer line holds a picture or a whole file, never what an answer used.
const LINE: u64 = 4 << 20;
/// How many bytes tell that the file is the one of the last look.
const MARK: u64 = 256;

impl Place {
    /// Reads the lines that came since the last time and stops after about `limit` bytes. Says
    /// what they tell, and whether more is left.
    ///
    /// A file that got shorter, or in which other bytes stand, is read from its beginning. So
    /// the same answers can come again.
    pub fn read(
        &mut self,
        file: &mut File,
        writer: Writer,
        own: &str,
        limit: u64,
    ) -> io::Result<(Vec<Answer>, bool)> {
        self.scan(file, writer, own, limit, true)
    }

    fn scan(
        &mut self,
        file: &mut File,
        writer: Writer,
        own: &str,
        limit: u64,
        track_agents: bool,
    ) -> io::Result<(Vec<Answer>, bool)> {
        let len = file.metadata()?.len();
        // Grok rewrites a complete JSON object. It can change at the same size,
        // so only the content identifies a reading. Turn ids survive a resume.
        if writer == Writer::Grok {
            if len > 8 << 20 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if limit == 0 {
                return Ok((Vec::new(), len != 0));
            }
            file.rewind()?;
            let mut bytes = Vec::new();
            file.take(len + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 != len {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let mark = short(&bytes);
            if (self.at, self.mark) == (len, mark) {
                return Ok((Vec::new(), false));
            }
            let answers = crate::grok::answers(&bytes, own)?;
            (self.at, self.mark) = (len, mark);
            return Ok((answers, false));
        }
        if self.before(file)? != self.mark {
            *self = Self::default();
        }
        // Older cursors passed the rollout header before they tracked agents.
        // Recover just the child's identity when new lines arrive. Leave the
        // answers, running totals, and position exactly where they were.
        if track_agents
            && writer == Writer::Codex
            && !self.agents.checked_header
            && self.at < len
            && limit > 0
        {
            if self.at != 0 {
                file.rewind()?;
                let line = files::first_line(file.by_ref().take(self.at))?;
                if line.ends_with(b"\n")
                    && let Ok(row) = serde_json::from_slice(&line)
                {
                    self.agents.codex_header(&row, own);
                }
            }
            self.agents.checked_header = true;
        }
        file.seek(SeekFrom::Start(self.at))?;
        let (from, mut answers, mut line) = (self.at, Vec::new(), Vec::new());
        let mut input = BufReader::with_capacity(1 << 16, file.by_ref().take(len - from));
        while self.at < len && self.at - from < limit {
            line.clear();
            let read = input.by_ref().take(LINE).read_until(b'\n', &mut line)? as u64;
            let whole = line.ends_with(b"\n");
            if !whole && read < LINE {
                // The client is still at this line. It comes again with its end.
                break;
            }
            self.at += read;
            // The end of a line that is too long isn't one, so nobody can read it.
            if whole {
                if track_agents {
                    self.agents.observe(writer, own, &line);
                }
                answers.extend(writer.read(&line, own, &mut self.memory));
            }
        }
        let more = self.at < len && self.at - from >= limit;
        self.mark = self.before(file)?;
        Ok((answers, more))
    }

    fn before(&self, file: &mut File) -> io::Result<u64> {
        let from = self.at.saturating_sub(MARK);
        file.seek(SeekFrom::Start(from))?;
        let mut bytes = Vec::new();
        file.take(self.at - from).read_to_end(&mut bytes)?;
        Ok(if bytes.is_empty() { 0 } else { short(&bytes) })
    }
}

impl Writer {
    pub const fn subscription(kind: ProviderKind) -> Self {
        match kind {
            ProviderKind::Claude => Self::Claude,
            ProviderKind::Codex => Self::Codex,
            ProviderKind::Antigravity => Self::Antigravity,
            ProviderKind::Grok => Self::Grok,
        }
    }

    /// The client, as the sums name it.
    pub const fn client(self) -> &'static str {
        match self {
            Self::Claude | Self::ClaudeCalls => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::Grok => "grok",
        }
    }

    /// The answers that a line tells of. `own` is the ID of the conversation in this file.
    pub fn read(self, line: &[u8], own: &str, memory: &mut Memory) -> Vec<Answer> {
        static CLAUDE: Words = Words::new(&["\"assistant\"", "compact_boundary"]);
        static AGY: Words = Words::new(&["_tokens\"", "PLANNER_RESPONSE"]);
        let text = || std::str::from_utf8(line).ok();
        let answers = match self {
            Self::Claude if CLAUDE.matches(line) => text().and_then(claude),
            Self::ClaudeCalls => text().and_then(|s| claude_call(s, memory)),
            Self::Codex if CODEX.matches(line) => text().and_then(|s| codex(s, own, memory)),
            Self::Antigravity if AGY.matches(line) => text()
                .and_then(|s| antigravity(s, own))
                .map(|answer| vec![answer]),
            _ => None,
        };
        answers.unwrap_or_default()
    }
}

/// [sessions.live] [usage.line] Most bytes are messages and tool output.
/// Prepare each search once and decode only lines that can affect a count.
struct Words {
    words: &'static [&'static str],
    searches: OnceLock<Vec<Finder<'static>>>,
}

impl Words {
    const fn new(words: &'static [&'static str]) -> Self {
        Self {
            words,
            searches: OnceLock::new(),
        }
    }

    fn matches(&self, line: &[u8]) -> bool {
        self.searches
            .get_or_init(|| self.words.iter().copied().map(Finder::new).collect())
            .iter()
            .any(|search| search.find(line).is_some())
    }
}

/// The lines of Codex that say something about what it used.
static CODEX: Words = Words::new(&[
    "token_usage_record",
    "last_token_usage",
    "session_meta",
    "thread_settings_applied",
]);

/// Eight bytes tell answers apart: among a million, two are the same once in 40 million times.
pub fn id(client: &str, name: &str) -> u64 {
    short(format!("{client}:{name}").as_bytes())
}

fn short(bytes: &[u8]) -> u64 {
    let hash = Sha256::digest(bytes);
    u64::from_be_bytes(hash[..8].try_into().unwrap_or_default())
}

/// What has another form than today is as good as absent, so the rest of its line still counts.
fn or_none<'de, D: Deserializer<'de>, T: DeserializeOwned>(from: D) -> Result<Option<T>, D::Error> {
    let value = serde_json::Value::deserialize(from)?;
    Ok(serde_json::from_value(value).ok())
}

#[derive(Deserialize)]
struct ClaudeRow<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: Cow<'a, str>,
    #[serde(borrow, default)]
    subtype: Cow<'a, str>,
    #[serde(borrow, default)]
    uuid: Cow<'a, str>,
    #[serde(borrow, default)]
    timestamp: Cow<'a, str>,
    #[serde(rename = "requestId", borrow)]
    request: Option<Cow<'a, str>>,
    #[serde(borrow)]
    message: Option<ClaudeMessage<'a>>,
}

#[derive(Deserialize)]
struct ClaudeMessage<'a> {
    #[serde(borrow, default)]
    id: Cow<'a, str>,
    #[serde(borrow, default)]
    model: Cow<'a, str>,
    #[serde(default, deserialize_with = "or_none")]
    usage: Option<ClaudeUsage>,
}

#[derive(Default, Deserialize)]
struct ClaudeUsage {
    input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_creation: Option<ClaudeWrites>,
    /// Every call of a model that the answer took.
    #[serde(default, deserialize_with = "or_none")]
    iterations: Option<Vec<ClaudeUsage>>,
    /// Who took such a call, when it isn't clear.
    #[serde(default, deserialize_with = "or_none")]
    model: Option<String>,
    #[serde(default, deserialize_with = "or_none")]
    speed: Option<String>,
}

#[derive(Deserialize)]
struct ClaudeWrites {
    ephemeral_1h_input_tokens: Option<u64>,
}

impl ClaudeUsage {
    fn tokens(self) -> Option<Tokens> {
        let written = self.cache_creation_input_tokens.unwrap_or(0);
        let hour = self
            .cache_creation
            .and_then(|w| w.ephemeral_1h_input_tokens)
            .unwrap_or(0);
        Tokens::split(
            Included::LongWritesInTotal,
            [
                self.input_tokens.unwrap_or(0),
                self.cache_read_input_tokens.unwrap_or(0),
                written,
                hour,
                self.output_tokens.unwrap_or(0),
            ],
        )
    }
}

/// A model never answers for nothing, so 0 says that the client doesn't know.
fn known(tokens: Tokens) -> Option<Tokens> {
    (tokens != Tokens::default()).then_some(tokens)
}

/// A fast answer costs more than its tokens say, and Trail only has the usual prices. So this
/// says that something is missing.
fn faster(client: &str, name: &str, at: u64, model: &str) -> Answer {
    Answer {
        id: id(client, &format!("{name}/fast")),
        at,
        model: model.into(),
        tokens: None,
    }
}

/// What each model used for one answer. Most answers take one call. The numbers beside the list
/// of calls leave out a model that declined before another one answered, one that gave advice,
/// and a call that shortened the conversation. Now and then all of them are 0.
fn claude_answers(name: &str, at: u64, model: &str, mut usage: ClaudeUsage) -> Vec<Answer> {
    let fast = usage.speed.as_deref() == Some("fast");
    let more = fast.then(|| faster("claude", name, at, model));
    let mut calls = usage.iterations.take().unwrap_or_default();
    if calls.is_empty() {
        calls.push(usage);
    }
    let mut sums = BTreeMap::<Option<String>, Tokens>::new();
    let mut missing = None;
    for mut call in calls {
        let other = call.model.take().filter(|its| its != model);
        let Some(its) = call.tokens() else {
            // Keep the priced calls even when one call has contradictory counts.
            missing = Some(Answer {
                id: id("claude", &format!("{name}/cache")),
                at,
                model: other.unwrap_or_else(|| model.into()),
                tokens: None,
            });
            continue;
        };
        let sum = sums.entry(other).or_default();
        *sum = Tokens {
            input: sum.input.saturating_add(its.input),
            cache_read: sum.cache_read.saturating_add(its.cache_read),
            cache_write: sum.cache_write.saturating_add(its.cache_write),
            cache_write_hour: sum.cache_write_hour.saturating_add(its.cache_write_hour),
            output: sum.output.saturating_add(its.output),
        };
    }
    let answer = |(other, tokens): (Option<String>, Tokens)| Answer {
        id: match &other {
            Some(other) => id("claude", &format!("{name}/{other}")),
            None => id("claude", name),
        },
        at,
        model: other.unwrap_or_else(|| model.into()),
        tokens: known(tokens),
    };
    sums.into_iter()
        .map(answer)
        .chain(missing)
        .chain(more)
        .collect()
}

fn claude(line: &str) -> Option<Vec<Answer>> {
    let row: ClaudeRow = serde_json::from_str(line).ok()?;
    let at = parse_rfc3339_to_unix_secs(&row.timestamp)?;
    if row.subtype == "compact_boundary" {
        // An older Claude Code doesn't write down the call that shortened the conversation.
        return Some(vec![Answer {
            id: id("claude", &row.uuid),
            at,
            model: String::new(),
            tokens: None,
        }]);
    }
    let message = row.message.filter(|_| row.kind == "assistant")?;
    // Claude Code writes its own errors as answers of this model. They used nothing.
    if message.model == "<synthetic>" {
        return None;
    }
    // The answers in `calls.jsonl.record` have no message ID, so the request's comes first.
    let name = row
        .request
        .filter(|id| !id.is_empty())
        .unwrap_or(message.id);
    let usage = message.usage.unwrap_or_default();
    (!name.is_empty()).then(|| claude_answers(&name, at, &message.model, usage))
}

#[derive(Deserialize)]
struct CallRow<'a> {
    #[serde(borrow, default)]
    uuid: Cow<'a, str>,
    #[serde(rename = "parentUuid", borrow)]
    parent: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    timestamp: Cow<'a, str>,
    #[serde(borrow)]
    attachment: Option<Call<'a>>,
}

#[derive(Deserialize)]
struct Call<'a> {
    #[serde(borrow)]
    sent: Option<Sent<'a>>,
    #[serde(borrow)]
    came: Option<Came<'a>>,
}

#[derive(Deserialize)]
struct Sent<'a> {
    #[serde(borrow, default)]
    model: Cow<'a, str>,
}

#[derive(Deserialize)]
struct Came<'a> {
    #[serde(rename = "requestId", borrow)]
    request: Option<Cow<'a, str>>,
    #[serde(default, deserialize_with = "or_none")]
    usage: Option<ClaudeUsage>,
    /// Which error came in place of an answer.
    status: Option<IgnoredAny>,
}

/// One row says which model was asked, the next what it was asked, and a later one what came.
/// Each names the row before it.
fn claude_call(line: &str, memory: &mut Memory) -> Option<Vec<Answer>> {
    let row: CallRow = serde_json::from_str(line).ok()?;
    let parent = row.parent.map(|parent| id("row", &parent));
    let asked = |memory: &Memory| {
        let call = memory.calls.iter().find(|(at, _)| Some(*at) == parent);
        call.map(|(_, model)| model.clone())
    };
    let call = row.attachment.unwrap_or(Call {
        sent: None,
        came: None,
    });
    let Some(came) = call.came else {
        let model = call
            .sent
            .map(|sent| sent.model.into())
            .or_else(|| asked(memory))?;
        memory.calls.push((id("row", &row.uuid), model));
        let old = memory.calls.len().saturating_sub(CALLS);
        memory.calls.drain(..old);
        return None;
    };
    // Without a request there was no answer, and an error costs nothing. A call that was
    // stopped may have cost something, also when its numbers never came.
    let request = came.request.filter(|_| came.status.is_none())?;
    let usage = came.usage.unwrap_or_default();
    let at = parse_rfc3339_to_unix_secs(&row.timestamp)?;
    let model = asked(memory).unwrap_or_default();
    Some(claude_answers(&request, at, &model, usage))
}

#[derive(Deserialize)]
struct CodexRow<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: Cow<'a, str>,
    #[serde(borrow, default)]
    timestamp: Cow<'a, str>,
    #[serde(borrow)]
    payload: Option<CodexPayload<'a>>,
}

#[derive(Deserialize)]
struct CodexPayload<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: Cow<'a, str>,
    parent_thread_id: Option<IgnoredAny>,
    #[serde(borrow, default)]
    thread_id: Cow<'a, str>,
    #[serde(borrow, default)]
    response_id: Cow<'a, str>,
    #[serde(borrow, default)]
    model: Cow<'a, str>,
    #[serde(default, deserialize_with = "or_none")]
    usage: Option<CodexUsage>,
    info: Option<CodexInfo>,
    #[serde(borrow)]
    thread_settings: Option<CodexSettings<'a>>,
}

#[derive(Deserialize)]
struct CodexSettings<'a> {
    #[serde(borrow)]
    service_tier: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct CodexInfo {
    last_token_usage: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct CodexUsage {
    /// With what came from the cache and what went into it.
    input_tokens: Option<u64>,
    cached_input_tokens: Option<u64>,
    cache_write_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

impl CodexUsage {
    fn tokens(self) -> Option<Tokens> {
        let all = self.input_tokens.unwrap_or(0);
        let read = self.cached_input_tokens.unwrap_or(0);
        let write = self.cache_write_input_tokens.unwrap_or(0);
        Tokens::split(
            Included::CacheInInput,
            [all, read, write, 0, self.output_tokens.unwrap_or(0)],
        )
    }
}

impl Memory {
    fn codex_entry(&mut self, entry: Entry) -> Count {
        let thread = Thread {
            individual: self.says,
            fast: self.fast,
        };
        let (next, count) = thread.observe(entry);
        self.says = next.individual;
        self.fast = next.fast;
        count
    }
}

/// Codex also writes running totals. They start with the parent's in a forked conversation and
/// leave out the calls that shorten one, so only the record of each answer counts.
fn codex(line: &str, own: &str, memory: &mut Memory) -> Option<Vec<Answer>> {
    let row: CodexRow = serde_json::from_str(line).ok()?;
    let payload = row.payload?;
    if row.kind == "session_meta" {
        memory.codex_entry(Entry::Metadata {
            fork: payload.parent_thread_id.is_some(),
        });
        return None;
    }
    if payload.kind == "thread_settings_applied" {
        let tier = payload.thread_settings.and_then(|its| its.service_tier);
        memory.codex_entry(Entry::Tier {
            own: payload.thread_id == own,
            fast: matches!(tier.as_deref(), Some("fast" | "priority")),
        });
        return None;
    }
    let at = parse_rfc3339_to_unix_secs(&row.timestamp)?;
    let entry = if row.kind == "token_usage_record" {
        Entry::Answer {
            own: payload.thread_id == own,
            named: !payload.response_id.is_empty(),
        }
    } else if payload.kind == "token_count" {
        Entry::Total {
            answered: payload
                .info
                .is_some_and(|info| info.last_token_usage.is_some()),
        }
    } else {
        return None;
    };
    match memory.codex_entry(entry) {
        Count::Ignore => None,
        Count::Gap => Some(vec![Answer {
            id: id("codex", own),
            at,
            model: String::new(),
            tokens: None,
        }]),
        Count::Answer => {
            let (name, model) = (payload.response_id, payload.model);
            let more = memory.fast.then(|| faster("codex", &name, at, &model));
            let answer = Answer {
                id: id("codex", &name),
                at,
                model: model.into(),
                tokens: payload.usage.and_then(CodexUsage::tokens).and_then(known),
            };
            Some([answer].into_iter().chain(more).collect())
        }
    }
}

#[derive(Deserialize)]
struct AntigravityRow<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: Cow<'a, str>,
    step_index: u64,
    #[serde(borrow, default)]
    created_at: Cow<'a, str>,
    #[serde(borrow)]
    model: Option<Cow<'a, str>>,
    /// Without what came from the cache.
    #[serde(default, deserialize_with = "or_none")]
    input_tokens: Option<u64>,
    #[serde(default, deserialize_with = "or_none")]
    cache_read_tokens: Option<u64>,
    #[serde(default, deserialize_with = "or_none")]
    output_tokens: Option<u64>,
}

fn antigravity(line: &str, own: &str) -> Option<Answer> {
    let row: AntigravityRow = serde_json::from_str(line).ok()?;
    let tokens = known(Tokens {
        input: row.input_tokens.unwrap_or(0),
        cache_read: row.cache_read_tokens.unwrap_or(0),
        output: row.output_tokens.unwrap_or(0),
        ..Tokens::default()
    });
    // Most other steps have no numbers because no model took part in them.
    if tokens.is_none() && row.kind != "PLANNER_RESPONSE" {
        return None;
    }
    Some(Answer {
        id: id("antigravity", &format!("{own}/{}", row.step_index)),
        at: parse_rfc3339_to_unix_secs(&row.created_at)?,
        model: row.model.unwrap_or_default().into(),
        tokens,
    })
}

/// What each model used in a run that keeps no conversation, from the frame that ends it.
/// `None` when the frame doesn't say.
pub fn of_run(
    client: ProviderKind,
    model: &str,
    frame: &serde_json::Value,
) -> Option<Vec<(String, Tokens)>> {
    let one = |tokens| Some(vec![(model.to_owned(), known(tokens)?)]);
    match client {
        ProviderKind::Claude => {
            let sum = ClaudeUsage::deserialize(&frame["usage"])
                .ok()
                .and_then(ClaudeUsage::tokens);
            let Some(models) = frame["modelUsage"].as_object().filter(|m| !m.is_empty()) else {
                return one(sum?);
            };
            // Only the sum tells how long the cache stays. If several models wrote
            // for different durations, assigning the expensive writes by name would
            // charge a different price when just the ordering changed.
            let mut left = sum.unwrap_or_default();
            let writes = models
                .values()
                .filter_map(|its| its["cacheCreationInputTokens"].as_u64())
                .filter(|n| *n != 0);
            let mixed = left.cache_write_hour > 0
                && writes.clone().count() > 1
                && writes.fold(0_u64, u64::saturating_add) != left.cache_write_hour;
            let invalid = sum.is_none() && !frame["usage"].is_null();
            let mut unpriced_writes = 0_u64;
            let each = models.iter().map(|(model, its)| {
                let count = |key: &str| its[key].as_u64().unwrap_or(0);
                let mut written = count("cacheCreationInputTokens");
                if invalid || mixed {
                    unpriced_writes = unpriced_writes.saturating_add(written);
                    written = 0;
                }
                let long = left.cache_write_hour.min(written);
                let tokens = Tokens {
                    input: count("inputTokens"),
                    cache_read: count("cacheReadInputTokens"),
                    cache_write: written - long,
                    cache_write_hour: long,
                    output: count("outputTokens"),
                };
                left.input = left.input.saturating_sub(tokens.input);
                left.cache_read = left.cache_read.saturating_sub(tokens.cache_read);
                left.cache_write = left.cache_write.saturating_sub(tokens.cache_write);
                left.cache_write_hour -= long;
                left.output = left.output.saturating_sub(tokens.output);
                (model.clone(), tokens)
            });
            let mut each: Vec<_> = each
                .filter(|(_, tokens)| known(*tokens).is_some())
                .collect();
            if each.is_empty() && unpriced_writes == 0 {
                // A result may name models but report only the total. Multiple
                // names leave the tokens countable without a price.
                let name = if models.len() == 1 {
                    models.keys().next()?.clone()
                } else {
                    String::new()
                };
                return Some(vec![(name, known(sum?)?)]);
            }
            // Per-model counts can include helper calls absent from the total.
            // Keep those, and count any unmatched part of the total without a price.
            left.cache_write = left
                .cache_write
                .max(unpriced_writes.saturating_sub(left.cache_write_hour));
            if known(left).is_some() || invalid || (sum.is_none() && each.len() < models.len()) {
                each.push((String::new(), left));
            }
            Some(each)
        }
        ProviderKind::Codex => {
            let usage = CodexUsage::deserialize(&frame["usage"]).ok()?;
            usage.input_tokens?;
            one(usage.tokens()?)
        }
        ProviderKind::Grok => {
            let usage = &frame["usage"];
            let input = usage["input_tokens"].as_u64()?;
            let output = usage["output_tokens"].as_u64()?;
            one(Tokens {
                input,
                output,
                ..Tokens::default()
            })
        }
        ProviderKind::Antigravity => {
            let usage = &frame["result"]["usage"];
            let count = |key: &str| usage[key].as_u64().unwrap_or(0);
            // Unlike its conversations, this counts the cached tokens as input too.
            let (all, read) = (usage["input_tokens"].as_u64()?, count("cache_read_tokens"));
            one(Tokens::split(
                Included::CacheInInput,
                [all, read, 0, 0, count("output_tokens")],
            )?)
        }
    }
}

#[cfg(test)]
#[path = "used_tests.rs"]
mod tests;
