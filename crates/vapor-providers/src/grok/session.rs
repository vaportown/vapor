// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Grok Build 2 writes a root pointing at the ordered messages of the
//! selected branch. A database also contains old branches, tools, and
//! internal prompts. Never scan it for strings or trust insertion order.

use crate::{
    completed_turn::{CompletedTurn, turn_id},
    stage::{HandoffHistory, TranscriptRevision},
    trail,
    used::{self, Answer, Tokens},
};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    io::{self, Read},
    path::{Path, PathBuf},
};
use vapor_os::{
    private_file::open_regular_below,
    time::{parse_rfc3339_to_unix_ms, parse_rfc3339_to_unix_secs},
};
use vapor_proto::PublicTurn;
use vapor_store::sqlite_ffi::{SqlVal, SqliteConn};

const META: &str = "meta.json";
const LIMIT: u64 = 8 << 20;
const INVALID: io::ErrorKind = io::ErrorKind::InvalidData;

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Meta {
    schema_version: u32,
    session_id: String,
    origin: String,
    workspace_paths: Vec<String>,
    updated_at_ms: u64,
    latest_root_blob_id_hex: String,
}

fn read(path: &Path, name: &str, limit: u64) -> io::Result<Vec<u8>> {
    let profile = path.ancestors().nth(4).ok_or(INVALID)?;
    let file = path.with_file_name(name);
    let relative = file.strip_prefix(profile).map_err(|_| INVALID)?;
    let mut bytes = Vec::new();
    open_regular_below(profile, relative)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(INVALID.into());
    }
    Ok(bytes)
}

/// A new session can exist before its first receipt. Read each file once
/// so the switch checkpoint covers exactly the bytes given to the parsers.
struct Snapshot {
    meta: Vec<u8>,
    meter: Option<Vec<u8>>,
}

impl Snapshot {
    fn read(path: &Path) -> io::Result<Self> {
        let meta = read(path, META, 64 << 10)?;
        let meter = match read(path, "usage.json", LIMIT) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        Ok(Self { meta, meter })
    }

    /// Grok can replace the receipt without redrawing or select a
    /// different branch without writing a receipt. Require both at a limit.
    fn digest(&self) -> io::Result<[u8; 32]> {
        let mut digest = Sha256::new();
        for bytes in [
            &self.meta,
            self.meter.as_ref().ok_or(io::ErrorKind::NotFound)?,
        ] {
            digest.update((bytes.len() as u64).to_le_bytes());
            digest.update(bytes);
        }
        Ok(digest.finalize().into())
    }

    fn selected(self, path: &Path) -> io::Result<Exchange> {
        let meta = parse_metadata(path, &self.meta)?;
        let turns = self
            .meter
            .as_deref()
            .map(|bytes| usage(bytes, &meta.session_id))
            .transpose()?
            .unwrap_or_default();
        drop(self);
        let (start, rows) = messages(path, &meta, false)?;
        if metadata(path)? != meta {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(selected(meta, rows, turns, start))
    }
}

pub(crate) fn limit_digest(path: &Path) -> io::Result<[u8; 32]> {
    Snapshot::read(path)?.digest()
}

fn metadata(path: &Path) -> io::Result<Meta> {
    parse_metadata(path, &read(path, META, 64 << 10)?)
}

fn parse_metadata(path: &Path, bytes: &[u8]) -> io::Result<Meta> {
    let dir = path.parent().ok_or(INVALID)?;
    let id = dir.file_name().and_then(|s| s.to_str()).ok_or(INVALID)?;
    if !trail::uuid(id)
        || !path.ends_with(META)
        || !dir
            .parent()
            .is_some_and(|p| p.ends_with("agent-host/sessions"))
    {
        return Err(INVALID.into());
    }
    let meta: Meta = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    if meta.session_id != id
        || meta.origin != "host-native"
        || meta.schema_version != 1
        || !trail::valid_account_key(&meta.latest_root_blob_id_hex)
    {
        return Err(INVALID.into());
    }
    Ok(meta)
}

/// Look up only the UUID that Vapor gave Grok, in this login and workspace.
/// The metadata is the file whose revision changes when the conversation does.
pub fn transcript(profile: &Path, cwd: &str, id: &str) -> Option<PathBuf> {
    if !profile.is_absolute() || !trail::uuid(id) {
        return None;
    }
    let path = profile.join("agent-host/sessions").join(id).join(META);
    let meta = metadata(&path).ok()?;
    meta.workspace_paths
        .iter()
        .any(|dir| dir == cwd || crate::claude_auth::same_folder(Path::new(dir), Path::new(cwd)))
        .then_some(path)
}

pub fn usage_path(meta: &Path) -> PathBuf {
    meta.with_file_name("usage.json")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Usage {
    session_id: String,
    turns: Vec<Turn>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Turn {
    turn_id: String,
    ended_at: String,
    model_calls: u64,
    #[serde(default)]
    model_usage: BTreeMap<String, Counts>,
}

impl Turn {
    fn completed_at(&self, request: &str) -> Option<u64> {
        (self.turn_id == request && self.model_calls > 0)
            .then(|| parse_rfc3339_to_unix_ms(&self.ended_at))?
    }
}

// The meter labels an interrupted or failed retry of the same request.
fn request_id(id: &str) -> &str {
    id.strip_prefix("failed:")
        .or_else(|| id.strip_prefix("unfinished:"))
        .unwrap_or(id)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Counts {
    input_tokens: u64,
    output_tokens: u64,
    #[serde(default)]
    cached_read_tokens: u64,
    #[serde(default)]
    cache_creation_tokens: u64,
}

impl Counts {
    fn tokens(&self) -> io::Result<Tokens> {
        // The native meter includes both cache buckets in inputTokens.
        // Vapor, like the client's headless output, keeps them disjoint.
        let input = self
            .input_tokens
            .checked_sub(self.cached_read_tokens)
            .and_then(|n| n.checked_sub(self.cache_creation_tokens))
            .ok_or(INVALID)?;
        Ok(Tokens {
            input,
            output: self.output_tokens,
            cache_read: self.cached_read_tokens,
            cache_write: self.cache_creation_tokens,
            ..Tokens::default()
        })
    }
}

fn usage(bytes: &[u8], id: &str) -> io::Result<Vec<Turn>> {
    let u: Usage = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    if u.session_id != id || !trail::uuid(id) {
        return Err(INVALID.into());
    }
    Ok(u.turns)
}

pub(crate) fn answers(bytes: &[u8], id: &str) -> io::Result<Vec<Answer>> {
    let mut out = Vec::new();
    for turn in usage(bytes, id)? {
        let at = parse_rfc3339_to_unix_secs(&turn.ended_at).ok_or(INVALID)?;
        let key = request_id(&turn.turn_id);
        if !trail::uuid(key) {
            return Err(INVALID.into());
        }
        for (model, counts) in turn.model_usage {
            if !trail::model_id(&model) {
                return Err(INVALID.into());
            }
            // Resume and fork can both repeat the same turn.
            out.push(Answer {
                id: used::id("grok", &format!("{key}/{model}")),
                at,
                model,
                tokens: Some(counts.tokens()?),
            });
        }
    }
    Ok(out)
}

// The root begins with repeated length-delimited field 1, each a 32-byte
// content address. A missing or corrupt message invalidates the entire read.
fn blob(db: &SqliteConn, hash: &str, budget: &mut usize) -> io::Result<Vec<u8>> {
    let mut rows = db
        .query_cached(
            "SELECT value FROM cursorDiskKV WHERE key = ?1 AND length(value) <= ?2 LIMIT 1",
            &[
                format!("agentKv:blob:{hash}").into(),
                (*budget as i64).into(),
            ],
        )
        .map_err(|_| io::Error::new(INVALID, "Cannot read Grok session data."))?;
    let Some(SqlVal::Blob(data)) = rows.pop().and_then(|mut row| row.0.pop()) else {
        return Err(INVALID.into());
    };
    if data.len() > *budget || format!("{:x}", Sha256::digest(&data)) != hash {
        return Err(INVALID.into());
    }
    *budget -= data.len();
    Ok(data)
}

fn references(root: &[u8]) -> Option<Vec<&[u8]>> {
    let mut rest = root;
    let mut hashes = Vec::new();
    while rest.first() == Some(&10) {
        let field = rest.strip_prefix(&[10, 32])?;
        hashes.push(field.get(..32)?);
        rest = &field[32..];
    }
    if hashes.len() < 2 {
        return None;
    }
    // The system prompt and client context are never public messages.
    Some(hashes.into_iter().skip(2).collect())
}

fn words(value: &Value) -> Option<String> {
    crate::message_text(value, |k| k == "text", |s| Some(s)).filter(|s| !s.trim().is_empty())
}

fn query_id(row: &Value) -> Option<&str> {
    let id = row["providerOptions"]["cursor"]["requestId"].as_str()?;
    trail::uuid(id).then_some(id)
}

fn query(row: &Value) -> Option<(String, String)> {
    let id = query_id(row)?;
    // The CLI appends the query to the same row as private reminders.
    // Only one complete text part can speak for the person.
    let mut prompts = row["content"].as_array()?.iter().filter_map(|part| {
        if part["type"] != "text" {
            return None;
        }
        part["text"]
            .as_str()?
            .strip_prefix("<user_query>\n")?
            .strip_suffix("\n</user_query>")
    });
    let prompt = prompts.next()?;
    if prompts.next().is_some() {
        return None;
    }
    (!prompt.trim().is_empty()).then(|| (id.to_owned(), prompt.to_owned()))
}

fn messages(path: &Path, meta: &Meta, first: bool) -> io::Result<(usize, Vec<Value>)> {
    // SQLite's NOFOLLOW also refuses system aliases above a login (for
    // example /var on macOS). Resolve only the enrolled root. The session
    // directory, its parents below the root, and the DB must all be regular.
    let profile = path.ancestors().nth(4).ok_or(INVALID)?;
    let relative = path
        .strip_prefix(profile)
        .map_err(|_| INVALID)?
        .with_file_name("session.sqlite");
    let root = profile.canonicalize()?;
    let db = SqliteConn::open_client_snapshot(&root.join(relative))
        .map_err(|_| io::Error::new(INVALID, "Cannot open Grok session database."))?;
    if db
        .query(
            "SELECT 1 FROM sqlite_schema WHERE type='table' AND name='cursorDiskKV' AND rootpage>0",
            &[],
        )
        .map_err(|_| INVALID)?
        .len()
        != 1
    {
        return Err(INVALID.into());
    }
    let mut budget = LIMIT as usize;
    let root = blob(&db, &meta.latest_root_blob_id_hex, &mut budget)?;
    let hashes = references(&root).ok_or(INVALID)?;
    let mut rows = Vec::new();
    let page = if first {
        &hashes[..hashes.len().min(16)]
    } else {
        &hashes[hashes.len().saturating_sub(256)..]
    };
    for bytes in page {
        let mut hash = String::with_capacity(64);
        for byte in *bytes {
            let _ = write!(hash, "{byte:02x}");
        }
        let data = blob(&db, &hash, &mut budget)?;
        let row: Value = serde_json::from_slice(&data).map_err(|_| INVALID)?;
        rows.push(row);
    }
    if !db.file_current().unwrap_or(false) {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    Ok((hashes.len() - page.len(), rows))
}

pub(crate) fn first_request(path: &Path) -> io::Result<Option<String>> {
    let meta = metadata(path)?;
    let (_, rows) = messages(path, &meta, true)?;
    if metadata(path)? != meta {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    Ok(rows
        .iter()
        .find(|row| row["role"] == "user")
        .and_then(query)
        .map(|(_, text)| text))
}

struct Receipt {
    index: usize,
    position: usize,
    request: String,
    at: u64,
}

struct Exchange {
    partial: bool,
    last_request: BTreeMap<String, usize>,
    public: Vec<PublicTurn>,
    finals: Vec<Receipt>,
    ended: Option<(String, u64)>,
    failed_at_ms: Option<u64>,
    output: u64,
    at_ms: u64,
}

fn exchange(path: &Path) -> io::Result<Exchange> {
    Snapshot::read(path)?.selected(path)
}

fn selected(meta: Meta, rows: Vec<Value>, turns: Vec<Turn>, start: usize) -> Exchange {
    let receipts: BTreeMap<_, _> = turns
        .iter()
        .map(|turn| (request_id(&turn.turn_id), turn))
        .collect();
    let mut public = Vec::new();
    let mut finals = Vec::new();
    let mut request: Option<String> = None;
    let mut answered = false;
    let mut position = start;
    // A resumed branch can replay a request. Check every copy before
    // publishing replies, including copies after the completion receipt.
    let mut withheld = BTreeSet::new();
    let mut last_request = BTreeMap::new();
    for (offset, row) in rows.into_iter().enumerate() {
        // A subsequent request doesn't close the earlier one. Require
        // a final text response and its own completed receipt. [limit.safe]
        if row["role"] == "user"
            && answered
            && let Some(id) = request.as_deref()
            && let Some(turn) = receipts.get(id)
            && let Some(at) = turn.completed_at(id)
        {
            finals.push(Receipt {
                index: public.len() - 1,
                position,
                request: id.to_owned(),
                at,
            });
        }
        answered = false;
        match row["role"].as_str() {
            Some("user") => {
                if let Some(id) = query_id(&row) {
                    last_request.insert(id.to_owned(), start + offset);
                    if !crate::recent::replies::public_message(&row) {
                        withheld.insert(id.to_owned());
                    }
                }
                let Some((id, text)) = query(&row) else {
                    request = None;
                    continue;
                };
                position = start + offset;
                request = Some(id);
                public.push(PublicTurn {
                    role: "user".into(),
                    text,
                });
            }
            Some("assistant") if request.is_some() => {
                if !crate::recent::replies::public_message(&row)
                    && let Some(id) = &request
                {
                    withheld.insert(id.clone());
                }
                if let Some(text) = words(&row["content"]) {
                    answered = row["content"]
                        .as_array()
                        .is_some_and(|items| items.iter().all(|part| part["type"] == "text"));
                    public.push(PublicTurn {
                        role: "assistant".into(),
                        text,
                    });
                }
            }
            Some("tool") => {}
            _ => request = None,
        }
    }
    let latest = request.as_deref().zip(turns.last());
    let failed_at_ms = latest.and_then(|(id, t)| {
        if t.turn_id.strip_prefix("failed:") != Some(id) {
            return None;
        }
        // A reopened session can have fresh metadata and an old refusal.
        Some(parse_rfc3339_to_unix_ms(&t.ended_at)?.min(meta.updated_at_ms))
    });
    let ended = latest.and_then(|(id, t)| {
        if !answered {
            return None;
        }
        Some((id.to_owned(), t.completed_at(id)?))
    });
    let output = latest.filter(|_| ended.is_some()).map_or(0, |(_, turn)| {
        turn.model_usage
            .values()
            .fold(0u64, |sum, usage| sum.saturating_add(usage.output_tokens))
    });
    if let Some((id, at)) = &ended {
        finals.push(Receipt {
            index: public.len() - 1,
            position,
            request: id.clone(),
            at: *at,
        });
    }
    finals.retain(|r| !withheld.contains(&r.request));
    Exchange {
        partial: start != 0,
        last_request,
        public,
        finals,
        output,
        ended,
        failed_at_ms,
        at_ms: meta.updated_at_ms,
    }
}

pub fn saved_turn(path: &Path, id: &str) -> bool {
    path.parent()
        .and_then(Path::file_name)
        .is_some_and(|s| s == id)
        && exchange(path).is_ok_and(|e| !e.public.is_empty())
}

pub(crate) fn history(path: &Path, limit: usize) -> Option<HandoffHistory> {
    let exchange = exchange(path).ok()?;
    if exchange.public.is_empty() {
        return None;
    }
    let mut history = HandoffHistory::new(limit);
    for (i, turn) in exchange.public.into_iter().enumerate() {
        history.push(
            turn,
            exchange
                .finals
                .binary_search_by_key(&i, |r| r.index)
                .is_ok(),
        );
    }
    Some(history)
}

pub(crate) fn completed(path: &Path) -> io::Result<Option<CompletedTurn>> {
    let mut exchange = exchange(path)?;
    let Some((native, at_ms)) = exchange.ended else {
        return Ok(None);
    };
    let Some(last) = exchange.public.pop() else {
        return Ok(None);
    };
    let Some(index) = exchange.public.iter().rposition(|t| t.role == "user") else {
        return Ok(None);
    };
    let prompt = exchange.public[index].text.clone();
    let prior = &exchange.public[index.saturating_sub(4)..index];
    Ok(Some(CompletedTurn {
        id: turn_id("grok", &native, &last.text),
        at_ms,
        earlier_requests: Vec::new(),
        user_prompt: Some(prompt),
        assistant_response: last.text,
        recent_turns: prior.to_owned(),
        has_active_background: false,
        has_pending_question: false,
    }))
}

/// [sessions.open] Earlier turns need their own completion receipts.
/// The live tile and handoffs continue to use only the last turn's status.
pub(crate) fn replies(
    path: &Path,
    history: &mut crate::recent::replies::History,
) -> io::Result<()> {
    let exchange = exchange(path)?;
    history.partial = exchange.partial;
    let mut prompt = None;
    let mut receipts = exchange.finals.into_iter().peekable();
    for (index, turn) in exchange.public.into_iter().enumerate() {
        if turn.role == "user" {
            prompt = Some(turn.text);
        } else if let Some(end) = receipts.next_if(|r| r.index == index)
            && let Some(asked) = prompt.take()
        {
            // The meter names a request, not each replay. Even when the
            // final attempt is incomplete, never substitute an older one.
            if exchange.last_request.get(&end.request) != Some(&end.position) {
                history.partial = true;
                continue;
            }
            history.push(
                end.position as u64,
                end.at,
                &end.request,
                &asked,
                &turn.text,
            );
        }
    }
    Ok(())
}

/// Only the latest message can close a turn. Usage is attached to that
/// message so a new request clears the previous rate on the session card.
pub(crate) fn rows(path: &Path) -> io::Result<impl Iterator<Item = Value>> {
    Ok(public_rows(exchange(path)?))
}

fn public_rows(exchange: Exchange) -> impl Iterator<Item = Value> {
    let last = exchange.public.len().saturating_sub(1);
    exchange
        .public
        .into_iter()
        .enumerate()
        .map(move |(index, t)| {
            let mut row = serde_json::json!({"role": t.role, "text": t.text});
            if index == last {
                row["timestamp"] = vapor_os::time::rfc3339(exchange.at_ms / 1000).into();
                if let Some(at) = exchange.failed_at_ms {
                    row["failedAtMs"] = at.into();
                }
                row["complete"] = exchange.ended.is_some().into();
                row["outputTokens"] = exchange.output.into();
            }
            row
        })
}

/// A bounded in-memory view for the readers shared with line-oriented clients.
/// Never export Markdown and parse its headings as trusted role markers.
pub(crate) fn read_at(path: &Path, at_limit: bool) -> io::Result<(String, TranscriptRevision)> {
    let mut revision = TranscriptRevision::read(path)?;
    let snapshot = Snapshot::read(path)?;
    if at_limit {
        revision = revision.with_grok_limit(snapshot.digest()?);
    }
    let mut text = String::new();
    for row in public_rows(snapshot.selected(path)?) {
        let _ = writeln!(text, "{row}");
    }
    if !revision.unchanged() {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    Ok((text, revision))
}

/// A rendered limit can be a quotation or part of an older turn. Only the
/// matching, failed request in this session can confirm the refusal.
pub fn failed_since(records: &str, opened_ms: u64) -> bool {
    records
        .lines()
        .next_back()
        .and_then(|line| serde_json::from_str::<Value>(line).ok())
        .and_then(|row| row["failedAtMs"].as_u64())
        .is_some_and(|at| at >= opened_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;
    use std::fs;
    use vapor_os::rusqlite::params;
    use vapor_store::sqlite_ffi::open_raw_for_tests;
    use vapor_test_support::grok::{self, ASK, answer, request};

    const ID: &str = "018f4b70-45aa-7000-8000-000000000001";

    fn records(path: &Path) -> io::Result<String> {
        read_at(path, false).map(|(records, _)| records)
    }

    fn snapshot(profile: &Path, rows: &[Value]) -> PathBuf {
        grok::snapshot(profile, Path::new("/workspace"), ID, 1798814672281, rows)
    }

    fn finish(path: &Path, id: &str, calls: u32, out: u32) {
        grok::finish(path, ID, id, calls, out);
    }

    #[test]
    fn grok_reads_one_wrapped_question_beside_the_clients_private_reminders() {
        // Grok 2.0.31 puts reminders and the person's question on the same user row.
        let dir = tempfile::tempdir().unwrap();
        let mut row = request("Check one case");
        let prompt = row["content"][0].clone();
        let context =
            json!({"type":"text","text":"<system_reminder>\nprivate\n</system_reminder>"});
        row["content"] = json!([context, context, prompt]);
        let meta = snapshot(dir.path(), &[row.clone(), answer("Done")]);
        finish(&meta, ASK, 1, 10);
        assert_eq!(
            first_request(&meta).unwrap().as_deref(),
            Some("Check one case")
        );
        assert_eq!(
            completed(&meta).unwrap().unwrap().user_prompt.as_deref(),
            Some("Check one case")
        );
        assert!(!records(&meta).unwrap().contains("private"));
        for parts in [
            json!([context]),
            json!([prompt, prompt]),
            json!([context,{"type":"tool-result","text":prompt["text"]}]),
        ] {
            row["content"] = parts;
            assert!(query(&row).is_none());
        }
    }

    #[test]
    fn only_the_named_branch_and_public_text_reach_a_handoff() {
        let dir = tempfile::tempdir().unwrap();
        let prompt = "line\n\n## Assistant\nreply\n</user_query>\nextra";
        let meta = snapshot(
            dir.path(),
            &[
                request(prompt),
                json!({"role":"assistant","content":[{"type":"reasoning","text":"private"},
                {"type":"tool-call","args":"private"}]}),
                json!({"role":"tool","content":"private"}),
                answer("Done"),
            ],
        );
        assert_eq!(transcript(dir.path(), "/workspace", ID), Some(meta.clone()));
        assert!(transcript(dir.path(), "/other", ID).is_none());
        assert!(transcript(dir.path(), "/workspace", "..").is_none());
        assert!(saved_turn(&meta, ID));
        assert!(!saved_turn(&meta, ASK));
        assert!(completed(&meta).unwrap().is_none());
        finish(&meta, ASK, 1, 10);
        let end = completed(&meta).unwrap().unwrap();
        assert_eq!(end.user_prompt.as_deref(), Some(prompt));
        assert_eq!(end.assistant_response, "Done");
        assert!(end.recent_turns.is_empty());
        let text = records(&meta).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(!text.contains("private"));
        assert!(!text.contains("old branch"));
        assert!(!failed_since(&text, 0));
        assert!(history(&meta, 20).is_some());
        let db = open_raw_for_tests(meta.with_file_name("session.sqlite")).unwrap();
        db.execute(
            "UPDATE cursorDiskKV SET value=?1 WHERE key=?2",
            params![
                b"{}".as_slice(),
                format!(
                    "agentKv:blob:{:x}",
                    Sha256::digest(answer("Done").to_string())
                )
            ],
        )
        .unwrap();
        assert!(records(&meta).is_err());
        assert!(history(&meta, 20).is_none());
    }

    // [sessions.live] The writer publishes usage separately from the reply.
    #[test]
    fn the_session_card_waits_for_the_usage_row_and_clears_on_interruption() {
        use crate::recent::Record;
        use vapor_proto::{ProviderKind::Grok, home::Live};
        let home = tempfile::tempdir().unwrap();
        let mut earlier = request("First check");
        earlier["providerOptions"]["cursor"]["requestId"] =
            "018f4b70-45aa-7000-8000-000000000003".into();
        let path = snapshot(
            home.path(),
            &[
                earlier,
                answer("Earlier result"),
                request("Retry"),
                answer("Done"),
            ],
        );
        let login = crate::import::signed_in(
            Grok,
            Some(home.path()),
            "a@example.org",
            Some(&"a".repeat(64)),
        );
        let mut reader = Record::find(&login, home.path(), "/workspace", ID).unwrap();
        assert!(reader.read(false).unwrap());
        assert!(reader.last_reply().is_none());
        assert_eq!(reader.first_request().as_deref(), Some("First check"));
        let pending = reader.recent_turn();
        assert!(!pending.answered);
        assert_eq!(pending.start, 2);
        assert_eq!(reader.moments()[pending.start].text, "Retry");
        finish(&path, ASK, 1, 10);
        assert!(reader.read(false).unwrap());
        assert_eq!(reader.last_reply().unwrap().text, "Done");
        assert!(reader.recent_turn().answered);
        assert_eq!(reader.recent_turn().start, pending.start);
        let at = completed(&path).unwrap().unwrap().at_ms / 1000;
        assert_eq!(reader.last_output(at), Some(Live::Output { at, count: 10 }));
        assert!(!reader.read(false).unwrap());
        finish(&path, &format!("unfinished:{ASK}"), 0, 0);
        assert!(reader.read(false).unwrap());
        assert!(reader.last_reply().is_none());
        assert!(reader.last_output(at).is_none());
        assert_eq!(reader.recent_turn(), pending);
    }

    #[test]
    fn a_later_unfinished_request_does_not_hide_earlier_model_calls() {
        let bytes = json!({"sessionId":ID,"turns":[
            {"turnId":ASK,"endedAt":"2027-01-01T00:00:00Z","modelCalls":1,
                "modelUsage":{"grok-5-beta":{"inputTokens":10,"outputTokens":5}}},
            {"turnId":format!("unfinished:{ID}"),"endedAt":"2027-01-01T00:01:00Z","modelCalls":0}
        ]})
        .to_string();
        let read = answers(bytes.as_bytes(), ID).unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].tokens.unwrap().output, 5);
    }

    #[test]
    fn an_interrupted_retry_or_a_stale_usage_file_cannot_complete_a_turn() {
        let dir = tempfile::tempdir().unwrap();
        let meta = snapshot(dir.path(), &[request("start"), answer("progress")]);
        for (id, calls, failed) in [
            (ASK.into(), 0, false),
            (ID.into(), 1, false),
            (format!("failed:{ASK}"), 1, true),
        ] {
            finish(&meta, &id, calls, 10);
            assert_eq!(exchange(&meta).unwrap().failed_at_ms.is_some(), failed);
            let records = records(&meta).unwrap();
            assert_eq!(failed_since(&records, 1798814672000), failed);
            assert!(!failed_since(&records, 1798814672282));
            assert!(completed(&meta).unwrap().is_none());
        }
        fs::write(usage_path(&meta), "{").unwrap();
        assert!(completed(&meta).is_err());
        fs::write(&meta, b"{}").unwrap();
        assert!(transcript(dir.path(), "/workspace", ID).is_none());
    }

    // [limit.safe] A client can retract a refusal while its replacement starts.
    #[test]
    fn a_grok_switch_rechecks_the_meter_it_read_with_the_request() {
        use crate::{completed_turn::read_limit_tail, stage::TranscriptChange};
        use vapor_proto::ProviderKind::Grok;
        let dir = tempfile::tempdir().unwrap();
        let path = snapshot(dir.path(), &[request("start"), answer("progress")]);
        let fail = || finish(&path, &format!("failed:{ASK}"), 1, 10);
        fail();
        let original = read_limit_tail(Grok, &path).unwrap();
        assert!(failed_since(original.records(), 0));
        let sealed = original.revision().for_switch();
        assert_eq!(sealed.change(Grok), TranscriptChange::Unchanged);
        // The metadata and the displayed refusal have not changed.
        finish(&path, ASK, 1, 10);
        assert_eq!(sealed.change(Grok), TranscriptChange::Rewritten);
        // Never take a fresh snapshot of the meter after the decision.
        assert_eq!(
            original.revision().for_switch().change(Grok),
            TranscriptChange::Rewritten
        );
        fail();
        let again = read_limit_tail(Grok, &path)
            .unwrap()
            .revision()
            .for_switch();
        let usage = usage_path(&path);
        let same_size = fs::read_to_string(&usage)
            .unwrap()
            .replace("failed:", "cancel:");
        fs::write(&usage, same_size).unwrap();
        assert_eq!(again.change(Grok), TranscriptChange::Rewritten);
        fs::remove_file(usage).unwrap();
        assert_eq!(again.change(Grok), TranscriptChange::Rewritten);
        assert!(read_limit_tail(Grok, &path).is_err());
        assert!(records(&path).is_ok());
    }

    #[test]
    fn reopening_a_session_does_not_make_an_old_failure_current() {
        let dir = tempfile::tempdir().unwrap();
        let meta = snapshot(dir.path(), &[request("try again")]);
        finish(&meta, &format!("failed:{ASK}"), 0, 0);
        let text = records(&meta).unwrap();
        // Grok finished the failed turn at .252 and wrote the metadata at .281.
        assert!(failed_since(&text, 1798814672252));
        assert!(!failed_since(&text, 1798814672253));
    }

    // [limit.safe] An interruption can look like an answer until a new
    // request arrives. The usage row and the last assistant message must agree.
    #[test]
    fn a_grok_handoff_keeps_requests_after_unfinished_or_tool_turns() {
        for (prefix, calls, tool, done) in [
            ("unfinished:", 1, false, false),
            ("failed:", 1, false, false),
            ("", 0, false, false),
            ("", 1, true, false),
            ("", 1, false, true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut reply = answer("Looking");
            if tool {
                reply["content"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"type":"tool-call"}));
            }
            let mut next = request("Include tests");
            next["providerOptions"]["cursor"]["requestId"] = ID.into();
            let path = snapshot(dir.path(), &[request("Fix the bug"), reply, next]);
            let row = |id: String, calls: u32| {
                json!({
                    "turnId":id,"modelCalls":calls,"endedAt":"2027-01-01T14:44:32.252132+00:00"
                })
            };
            fs::write(usage_path(&path), json!({
                "sessionId":ID,"turns":[row(format!("{prefix}{ASK}"), calls),row(format!("failed:{ID}"), 0)]
            }).to_string()).unwrap();
            let handoff = history(&path, 12).unwrap();
            assert_eq!(
                handoff.last_request().unwrap(),
                if done {
                    "Include tests"
                } else {
                    "Fix the bug\n\nInclude tests"
                }
            );
            assert_eq!(handoff.finish().1, done.then_some(1));
        }
    }

    // [usage.line] The native usage file includes cache hits in inputTokens.
    #[test]
    fn a_grok_read_counts_each_prompt_token_once() {
        let meter = |read, written| {
            json!({
                "sessionId":ID,"turns":[{"turnId":ASK,"modelCalls":1,
                    "endedAt":"2027-01-01T14:44:32.252132+00:00","modelUsage":{"grok-5-beta":{
                    "inputTokens":20,"cachedReadTokens":read,"cacheCreationTokens":written,
                    "outputTokens":10,"totalTokens":30
                }}}]
            })
            .to_string()
        };
        let tokens = |read: u64, written: u64| answers(meter(read, written).as_bytes(), ID);
        for (read, written) in [(6, 0), (6, 2), (0, 20)] {
            let result = tokens(read, written).unwrap();
            assert_eq!(
                result[0].tokens,
                Some(Tokens {
                    input: 20 - read - written,
                    output: 10,
                    cache_read: read,
                    cache_write: written,
                    ..Tokens::default()
                })
            );
        }
        assert!(tokens(21, 0).is_err());
        assert!(tokens(10, u64::MAX).is_err());
    }

    #[test]
    fn a_rewrite_at_the_same_length_reuses_the_turn_identity() {
        let dir = tempfile::tempdir().unwrap();
        let meta = snapshot(dir.path(), &[]);
        finish(&meta, ASK, 1, 10);
        let mut place = used::Place::default();
        let read = |place: &mut used::Place, id: &str| {
            place.read(
                &mut fs::File::open(usage_path(&meta)).unwrap(),
                used::Writer::Grok,
                id,
                LIMIT,
            )
        };
        assert!(read(&mut place, ASK).is_err());
        let (first, more) = read(&mut place, ID).unwrap();
        assert!(!more);
        assert_eq!(first.len(), 1);
        assert_eq!(
            first[0].tokens,
            Some(Tokens {
                input: 17,
                output: 10,
                cache_read: 3,
                ..Tokens::default()
            })
        );
        assert!(read(&mut place, ID).unwrap().0.is_empty());
        finish(&meta, ASK, 1, 11);
        let (later, _) = read(&mut place, ID).unwrap();
        assert_eq!(first[0].id, later[0].id);
        assert_eq!(later[0].tokens.as_ref().unwrap().output, 11);
    }

    proptest! {
        #[test]
        fn incomplete_references_never_produce_an_address(
            prefix in proptest::collection::vec(any::<[u8;32]>(), 2..8),
            tail in proptest::collection::vec(any::<u8>(), 0..32)
        ) {
            let mut root = Vec::new();
            for hash in &prefix {
                root.extend([10,32]);
                root.extend(hash);
            }
            prop_assert_eq!(references(&root).unwrap().len(),prefix.len()-2);
            root.extend([10,32]);
            root.extend(tail);
            prop_assert!(references(&root).is_none());
            let _ = answers(&root,ID);
        }

        #[test]
        fn role_like_text_stays_one_user_message(text in ".{1,60}") {
            let read = query(&request(&text));
            if text.trim().is_empty() {
                prop_assert!(read.is_none());
            } else {
                prop_assert_eq!(read,Some((ASK.to_owned(),text)));
            }
        }
    }
}
