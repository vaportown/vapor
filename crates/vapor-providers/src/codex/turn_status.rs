// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Acknowledging a request for input only opens the form. Match every
//! answer to its own call and item before allowing automatic follow-up.
//! Keep the result local. This never selects or sends an answer.

use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use vapor_proto::PublicTurn;

const ASK: &str = "request_user_input_async";

struct AsyncForm {
    questions: Vec<Question>,
}

struct Question {
    title: String,
    answer: Option<String>,
    open_at_completion: bool,
}

impl Question {
    fn matches_reply(&self, title: &str) -> bool {
        // Codex 0.180, context-fragments/src/answered_question.rs.
        // The reply quotes at most 512 original bytes and folds each
        // line break to a space. The call and item IDs must already match.
        self.title == title
            || self.title[..self.title.floor_char_boundary(512)].replace(['\r', '\n'], " ") == title
    }
}

impl AsyncForm {
    fn read(args: &Value) -> Option<Self> {
        let questions = args["questions"].as_array()?;
        if questions.is_empty() {
            return None;
        }
        let questions = questions
            .iter()
            .map(|item| {
                let title = item["title"].as_str()?;
                (!title.trim().is_empty() && crate::questions::available(item)).then(|| Question {
                    title: title.to_owned(),
                    answer: None,
                    open_at_completion: false,
                })
            })
            .collect::<Option<_>>()?;
        Some(Self { questions })
    }
    fn same_questions(&self, other: &Self) -> bool {
        self.questions
            .iter()
            .map(|q| &q.title)
            .eq(other.questions.iter().map(|q| &q.title))
    }
}

#[derive(Deserialize)]
struct Reply {
    #[serde(rename = "questionItemId")]
    id: String,
    question: String,
    answer: String,
    #[serde(flatten)]
    metadata: Value,
}

fn decoded(data: &Value) -> Option<std::borrow::Cow<'_, Value>> {
    match data.as_str() {
        Some(raw) => serde_json::from_str(raw).ok().map(std::borrow::Cow::Owned),
        None => Some(std::borrow::Cow::Borrowed(data)),
    }
}

fn successful_record(row: &Value) -> bool {
    crate::questions::successful(row) && crate::questions::successful(&row["payload"])
}

enum Call {
    Async(AsyncForm),
    Native(crate::questions::Form),
    Invalid,
}

impl Call {
    fn parse(row: &Value, data: &Value, asynchronous: bool) -> Self {
        let Some(args) = decoded(data).filter(|v| {
            [row, &row["payload"], v.as_ref()]
                .into_iter()
                .all(crate::questions::available)
        }) else {
            return Self::Invalid;
        };
        if asynchronous {
            AsyncForm::read(&args).map(Self::Async)
        } else {
            crate::questions::Form::read(&args["questions"], "id").map(Self::Native)
        }
        .unwrap_or(Self::Invalid)
    }

    fn same_questions(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Async(a), Self::Async(b)) => a.same_questions(b),
            (Self::Native(a), Self::Native(b)) => a.same_questions(b),
            _ => false,
        }
    }

    fn pending(&self) -> bool {
        match self {
            Self::Invalid => true,
            Self::Native(form) => form.pending(),
            Self::Async(form) => form
                .questions
                .iter()
                .any(|q| q.answer.as_ref().is_none_or(|a| a.trim().is_empty())),
        }
    }
}

#[derive(Default)]
pub(super) struct Forms {
    calls: HashMap<String, Call>,
    replies: crate::questions::Replies<String>,
    unknown: bool,
    ambiguous: bool,
    request: Option<String>,
    // Count the original records, including both representations of an
    // input, without retaining the text of a whole streaming conversation.
    request_records: usize,
    pub(super) resumed_request: Option<String>,
    completed: bool,
    carry: bool,
}

// Both log representations use a user message for an answer. Retain
// just matching replies and coalesce duplicates from the two streams.
impl Forms {
    fn apply_reply(&mut self, row: &Value, text: &str) {
        if !successful_record(row) {
            self.ambiguous = true;
            return;
        }
        let replies = vapor_core::followup::question_reply_start(text)
            .and_then(|s| s.strip_suffix("</send_user_message_question_reply>"))
            .and_then(|s| {
                if s.trim_start().starts_with('{') {
                    serde_json::from_str::<Reply>(s).ok().map(|one| vec![one])
                } else {
                    serde_json::from_str::<Vec<Reply>>(s)
                        .ok()
                        .filter(|items| !items.is_empty())
                }
            });
        let Some(replies) = replies else {
            self.ambiguous = true;
            return;
        };
        let mut matched = false;
        let mut answered_previous = false;
        for reply in replies {
            let Ok((name, id, index)) = serde_json::from_str::<(String, String, usize)>(&reply.id)
            else {
                continue;
            };
            let Some(Call::Async(form)) = self.calls.get_mut(&id) else {
                continue;
            };
            let Some(item) = form.questions.get_mut(index) else {
                continue;
            };
            if name != ASK || !item.matches_reply(&reply.question) {
                continue;
            }
            matched = true;
            if !crate::questions::successful(&reply.metadata) {
                self.replies.withhold(id);
                continue;
            }
            // A blank submission belongs in the history, but leaves the
            // question open. A later nonempty answer can still resolve it.
            if let Some(prior) = &item.answer {
                if prior == &reply.answer {
                    continue;
                }
                if !prior.trim().is_empty() {
                    self.unknown = true;
                    continue;
                }
            }
            answered_previous |= item.open_at_completion && !reply.answer.trim().is_empty();
            let public = serde_json::json!({"questionItemId":reply.id,"question":item.title,"answer":reply.answer});
            if let Some(turn) = crate::questions::public_reply(vec![public]) {
                self.replies.push(id, turn);
            }
            item.answer = Some(reply.answer);
        }
        self.unknown |= !matched;
        if self.completed || self.carry {
            // An echo may arrive immediately before the real answer.
            // Wait for a new choice for an item open at the boundary.
            // A new form on this turn cannot restore the old request.
            self.completed = false;
            self.carry = !answered_previous;
            if answered_previous {
                self.resumed_request.clone_from(&self.request);
                self.unknown |= self.request.is_none();
            }
        }
    }

    pub(super) fn take_replies(&mut self) -> Vec<PublicTurn> {
        if self.ambiguous {
            Vec::new()
        } else {
            self.replies.take()
        }
    }

    fn reset(&mut self) -> Vec<PublicTurn> {
        std::mem::take(self).take_replies()
    }

    pub(super) fn carrying_question(&self) -> bool {
        self.carry
    }

    pub(super) fn expects_output(&self, item: &Value) -> bool {
        item["call_id"]
            .as_str()
            .is_some_and(|id| self.calls.contains_key(id))
    }

    pub(super) fn pending(&self) -> bool {
        self.carry
            || self.unknown
            || self.ambiguous
            || self.replies.blocked()
            || self.calls.values().any(Call::pending)
    }

    /// Replayed starts must preserve partial answers. A conflicting
    /// declaration makes this ID unusable for the rest of the turn.
    fn start(&mut self, id: &Value, call: Call) {
        let Some(id) = id.as_str().filter(|s| !s.trim().is_empty()) else {
            self.unknown = true;
            return;
        };
        let call = self
            .calls
            .entry(id.to_owned())
            .and_modify(|old| {
                if !old.same_questions(&call) {
                    *old = Call::Invalid;
                }
            })
            .or_insert(call);
        if matches!(call, Call::Invalid) {
            self.replies.withhold(id.to_owned());
        }
    }

    fn answer(&mut self, row: &Value, id: &Value, data: &Value) {
        let Some(id) = id.as_str() else {
            return;
        };
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        if !successful_record(row) {
            self.replies.withhold(id.to_owned());
            return;
        }
        let Some(data) = decoded(data) else {
            return;
        };
        match call {
            Call::Native(form) => {
                self.replies
                    .answer(id.to_owned(), form, &data, crate::questions::Format::Codex)
            }
            // An acknowledgement can veto delivery, but can never
            // supply an answer or undo an earlier refusal.
            Call::Async(_) if !crate::questions::available(&data) || data["accepted"] == false => {
                self.replies.withhold(id.to_owned());
            }
            _ => {}
        }
    }

    /// A completed turn can still receive an asynchronous answer. Carry
    /// the declaration to the next turn only until we see its first input.
    /// An ordinary request ends the exchange, even on older clients that
    /// do not write a start marker.
    pub(super) fn observe(&mut self, row: &Value, open: Option<&str>) -> Vec<PublicTurn> {
        let item = &row["payload"];
        if super::withheld_input(row) {
            self.ambiguous = true;
            return Vec::new();
        }
        if let Some(text) = user_message(row) {
            if vapor_core::followup::is_question_reply(&text) {
                self.apply_reply(row, &text);
            } else if !text.trim().is_empty() {
                let previous = if self.carry || self.completed {
                    self.reset()
                } else {
                    Vec::new()
                };
                self.request_records += 1;
                self.request = Some(text.into_owned());
                return previous;
            }
            return Vec::new();
        }
        match (row["type"].as_str(), item["type"].as_str()) {
            (Some("event_msg"), Some("turn_started" | "task_started")) => {
                if self.completed
                    && !self.carry
                    && self.calls.values().any(|c| matches!(c, Call::Async(_)))
                {
                    self.carry = true;
                    self.resumed_request = None;
                    self.completed = false;
                } else {
                    return self.reset();
                }
            }
            (Some("event_msg"), Some("turn_complete" | "task_complete")) => {
                // A later, unrelated completion can have neither a start
                // marker nor user input. Its answer owns no prior form.
                let previous = if self.completed && !super::same_turn(open, item) {
                    self.reset()
                } else {
                    Vec::new()
                };
                if !self.completed && !self.carry {
                    for call in self.calls.values_mut() {
                        if let Call::Async(form) = call {
                            for item in &mut form.questions {
                                item.open_at_completion =
                                    item.answer.as_ref().is_none_or(|a| a.trim().is_empty());
                            }
                        }
                    }
                }
                self.completed = true;
                return previous;
            }
            (Some("response_item"), Some("function_call"))
                if matches!(item["name"].as_str(), Some(ASK | "request_user_input")) =>
            {
                self.start(
                    &item["call_id"],
                    Call::parse(row, &item["arguments"], item["name"] == ASK),
                );
            }
            (Some("event_msg"), Some("request_user_input")) => {
                self.start(&item["call_id"], Call::parse(row, item, false));
            }
            (Some("event_msg"), Some("item_started" | "item_completed"))
                if item["item"]["type"] == "RequestUserInput" =>
            {
                let record = &item["item"];
                let id = &record["id"];
                if item["type"] == "item_started" {
                    self.start(id, Call::parse(row, record, false));
                } else if !id
                    .as_str()
                    .is_some_and(|id| matches!(self.calls.get(id), Some(Call::Native(_))))
                {
                    self.unknown = true;
                } else {
                    self.answer(row, id, record);
                }
            }
            (Some("response_item"), Some("function_call_output")) if !self.calls.is_empty() => {
                self.answer(row, &item["call_id"], &item["output"]);
            }
            _ => {}
        }
        Vec::new()
    }
}

/// A stale completion can arrive after an unrelated turn has finished.
/// Keep enough IDs for every completion in a 2 MiB read. Bound both the
/// number and size of keys when streaming a much larger session history.
type Fingerprint = [u8; 32];

fn fingerprint(text: &str) -> Fingerprint {
    use sha2::{Digest, Sha256};
    Sha256::digest(text).into()
}

#[derive(Clone, Copy, Default)]
struct ClosedTurn {
    request: Option<Fingerprint>,
}

/// Once an ID leaves the exact window, keep a bounded Bloom filter
/// of older IDs. A positive hit can withhold a review. A negative hit
/// must never make a replay eligible again. Allocate only on eviction.
#[derive(Default)]
struct OlderIds(Vec<u64>);

impl OlderIds {
    const WORDS: usize = 1 << 17;

    fn bits(key: &Fingerprint) -> impl Iterator<Item = (usize, u64)> {
        key.as_chunks::<4>().0.iter().map(|b| {
            let i = u32::from_le_bytes(*b) as usize;
            (i / 64 % Self::WORDS, 1u64 << (i % 64))
        })
    }

    fn contains(&self, key: &Fingerprint) -> bool {
        !self.0.is_empty() && Self::bits(key).all(|(word, bit)| self.0[word] & bit != 0)
    }

    fn remember(&mut self, key: &Fingerprint) {
        if self.0.is_empty() {
            self.0.resize(Self::WORDS, 0);
        }
        for (word, bit) in Self::bits(key) {
            self.0[word] |= bit;
        }
    }
}

#[derive(Clone, Copy)]
enum Replay {
    Recent(ClosedTurn),
    Older(Fingerprint),
}

// A repeated request belongs to that particular turn. A different
// instruction during a replay must remain visible in the recap.
fn request_key(id: Fingerprint, request: Fingerprint) -> Fingerprint {
    use sha2::{Digest, Sha256};
    Sha256::new()
        .chain_update(id)
        .chain_update(request)
        .finalize()
        .into()
}

#[derive(Default)]
struct ClosedTurns {
    by_id: HashMap<Fingerprint, ClosedTurn>,
    order: std::collections::VecDeque<Fingerprint>,
    older: OlderIds,
    older_requests: OlderIds,
}

impl ClosedTurns {
    fn get(&self, id: &str) -> Option<Replay> {
        let key = fingerprint(id);
        self.by_id
            .get(&key)
            .copied()
            .map(Replay::Recent)
            .or_else(|| self.older.contains(&key).then_some(Replay::Older(key)))
    }

    fn repeats(&self, old: Replay, request: Fingerprint) -> bool {
        match old {
            Replay::Recent(turn) => turn.request == Some(request),
            Replay::Older(id) => self.older_requests.contains(&request_key(id, request)),
        }
    }

    fn insert(&mut self, id: &str, turn: ClosedTurn) -> bool {
        const WINDOW: usize = 32_768;
        let key = fingerprint(id);
        if self.older.contains(&key) {
            return false;
        }
        let std::collections::hash_map::Entry::Vacant(entry) = self.by_id.entry(key) else {
            return false;
        };
        entry.insert(turn);
        self.order.push_back(key);
        if self.order.len() > WINDOW
            && let Some(oldest) = self.order.pop_front()
        {
            self.older.remember(&oldest);
            if let Some(request) = self.by_id.remove(&oldest).and_then(|turn| turn.request) {
                self.older_requests.remember(&request_key(oldest, request));
            }
        }
        true
    }
}

/// An older client can split an error and its end into separate records.
#[derive(Default)]
enum ErrorOwner {
    #[default]
    Unknown,
    Conflict,
    Known(Fingerprint),
}

/// A completion can be replayed under a later timestamp. A new request
/// or any work between copies invalidates the replay, even in older logs
/// without a start marker. Keep the same rule for history and automation.
#[derive(Default)]
pub(super) struct Completions {
    closed: ClosedTurns,
    current: ClosedTurn,
    expected: Option<Fingerprint>,
    pub(super) aborted: bool,
    bare_error: ErrorOwner,
    replay: Option<Replay>,
    id: Option<String>,
    answer: Option<String>,
    pending_answer: Option<String>,
    failed: bool,
    intervening: bool,
    pub(super) disputed: bool,
}

/// Both the public history and the follow-up reader must apply the
/// same boundaries, including on short transcripts read in one pass.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Disposition {
    Keep,
    Ignore,
    NewRequestAfterAbort,
}

impl Completions {
    pub(super) fn observe(&mut self, row: &Value, open: Option<&str>) -> Disposition {
        let aborted = self.aborted;
        if !self.accepts_record(row, open) {
            Disposition::Ignore
        } else if aborted && !self.aborted && new_request(row) {
            Disposition::NewRequestAfterAbort
        } else {
            Disposition::Keep
        }
    }

    /// Skip an old turn from its first replayed marker. Waiting for its
    /// end would already put an obsolete final in the public handoff.
    /// A different request inside the replay still belongs to the person.
    fn accepts_record(&mut self, row: &Value, open: Option<&str>) -> bool {
        let item = &row["payload"];
        let kind = item["type"].as_str();
        let event = row["type"] == "event_msg";
        let id = item["turn_id"].as_str().filter(|id| !id.trim().is_empty());
        // Older rollouts can have a context without a start. It cannot
        // relabel a turn that already has a known owner.
        if row["type"] == "turn_context" {
            self.expected = self.expected.or_else(|| id.map(fingerprint));
            return true;
        }
        if (event && matches!(kind, Some("task_aborted" | "turn_aborted")))
            || Self::abort_message(row)
        {
            // A delayed cancellation of a closed turn cannot cancel the
            // known new one. Without both IDs keep the conservative hold.
            if id.is_some_and(|id| self.earlier_turn(id)) {
                return false;
            }
            if let Some(closed) = id.or(open) {
                self.closed.insert(closed, self.current);
            }
            self.aborted = true;
            self.disputed = true;
            self.pending_answer = None;
            return true;
        }
        // A delayed refusal can be the last, freshest record in the log.
        // It cannot complete a different request or undo a cancellation.
        if event
            && matches!(kind, Some("error" | "task_complete" | "turn_complete"))
            && !self.accepts_result(item, id)
        {
            self.disputed = true;
            self.pending_answer = None;
            if !item["error"].is_null() {
                self.bare_error = ErrorOwner::Conflict;
            }
            return false;
        }
        if event && matches!(kind, Some("task_complete" | "turn_complete")) {
            self.replay = None;
            let accepted = self.complete(item);
            if accepted {
                self.expected = None;
            } else {
                if !item["error"].is_null() {
                    self.bare_error = ErrorOwner::Conflict;
                }
                self.pending_answer = None;
            }
            return accepted;
        }
        let start = event && matches!(kind, Some("task_started" | "turn_started"));
        if start {
            self.replay = item["turn_id"].as_str().and_then(|id| self.closed.get(id));
            if self.replay.is_some() {
                // An immediate end-start-end with no other activity is
                // harmless. A return to an older turn is not.
                self.disputed |= !super::same_turn(self.id.as_deref(), item);
                self.intervening |= self.disputed;
                return false;
            }
            if super::repeated_start(open, item) {
                return false;
            }
            self.expected = id.map(fingerprint);
            self.bare_error = ErrorOwner::Unknown;
            self.aborted = false;
            self.disputed = false;
            self.current = ClosedTurn::default();
        }
        let request = request_text(row).map(|text| fingerprint(&text));
        if request.is_some() {
            // An echo can arrive without its original start marker. Never
            // attach another turn's explicit user record to this request.
            // Ignore a known closed turn entirely. A matching bare
            // refusal for the active turn may have no later completion.
            if id.is_some_and(|id| self.earlier_turn(id)) {
                return false;
            }
            let owner = id.map(fingerprint);
            let different_turn = self.expected.zip(owner).is_some_and(|(a, b)| a != b);
            if id.is_some_and(|id| self.closed.get(id).is_some())
                || (!self.aborted && different_turn)
                || (self.aborted && owner.is_some() && owner == self.expected)
            {
                self.disputed = true;
                return false;
            }
            // The event and response representations of one submission
            // can straddle the abort. Neither is permission to replay it.
            // A distinct, explicit turn ID proves a new submission even
            // when the person repeats the cancelled request verbatim.
            if self.aborted && self.current.request == request && !different_turn {
                return false;
            }
            self.bare_error = ErrorOwner::Unknown;
        }
        let activity =
            crate::interrupted::codex_turn_activity(row) || (event && kind == Some("error"));
        if (self.id.is_some() || self.replay.is_some()) && activity {
            self.intervening = true;
            if let Some(old) = self.replay {
                self.disputed = true;
                if (event && kind == Some("agent_message"))
                    || (row["type"] == "response_item" && item["role"] == "assistant")
                    || request.is_some_and(|key| self.closed.repeats(old, key))
                {
                    return false;
                }
            } else if start || request.is_some() {
                self.disputed = false;
            }
        }
        if request.is_some() {
            if self.aborted && self.replay.is_none() {
                // A legacy client can start the next request without a marker.
                self.aborted = false;
                self.disputed = false;
                self.expected = None;
            }
            self.expected = self.expected.or_else(|| id.map(fingerprint));
            self.current.request = request;
        }
        if start || request.is_some() || (event && kind == Some("error")) {
            self.pending_answer = None;
        } else if let Some(answer) = super::final_message(row) {
            self.pending_answer = Some(answer);
        }
        true
    }

    fn earlier_turn(&self, id: &str) -> bool {
        // After a terminal error there may be no open turn. Until
        // activity resumes the last completion still names the owner.
        let different = match self.expected {
            Some(owner) => owner != fingerprint(id),
            None => !self.intervening && self.id.as_deref().is_some_and(|last| last != id),
        };
        different && self.closed.get(id).is_some()
    }

    pub(super) fn rejects_refusal(&self) -> bool {
        self.aborted || matches!(self.bare_error, ErrorOwner::Conflict)
    }

    fn accepts_result(&mut self, item: &Value, id: Option<&str>) -> bool {
        if self.aborted {
            return false;
        }
        let error = &item["error"];
        let nested = error["turn_id"].as_str().filter(|id| !id.trim().is_empty());
        let owner = id.or(nested);
        let mismatch = id.zip(nested).is_some_and(|(outer, inner)| outer != inner)
            || self
                .expected
                .zip(owner)
                .is_some_and(|(want, got)| want != fingerprint(got));
        if item["type"] == "error" {
            if mismatch || owner.is_some_and(|id| self.closed.get(id).is_some()) {
                self.bare_error = ErrorOwner::Conflict;
                return false;
            }
            self.bare_error =
                owner.map_or(ErrorOwner::Unknown, |id| ErrorOwner::Known(fingerprint(id)));
            return true;
        }
        // An empty completion cannot adopt a different turn's error,
        // even if one of the two rows has no turn ID.
        let empty = error.is_null()
            && item["last_agent_message"]
                .as_str()
                .is_none_or(str::is_empty);
        if mismatch
            || (empty
                && match self.bare_error {
                    ErrorOwner::Conflict => true,
                    ErrorOwner::Known(expected) => {
                        owner.is_some_and(|id| fingerprint(id) != expected)
                    }
                    ErrorOwner::Unknown => false,
                })
        {
            return false;
        }
        self.bare_error = ErrorOwner::Unknown;
        true
    }

    /// The client also writes an interruption as a synthetic user message.
    /// Match only the whole envelope in the native record, never a quotation.
    fn abort_message(row: &Value) -> bool {
        let item = &row["payload"];
        if row["type"] != "response_item" || item["type"] != "message" || item["role"] != "user" {
            return false;
        }
        let content = &item["content"];
        let text = content.as_str().or_else(|| {
            let [part] = content.as_array()?.as_slice() else {
                return None;
            };
            if !matches!(part["type"].as_str(), Some("input_text" | "text")) {
                return None;
            }
            part["text"].as_str()
        });
        text.is_some_and(|s| {
            let s = s.trim();
            s.starts_with("<turn_aborted>") && s.ends_with("</turn_aborted>")
        })
    }

    fn complete(&mut self, item: &Value) -> bool {
        let failed = !item["error"].is_null();
        let text = item["last_agent_message"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if super::same_turn(self.id.as_deref(), item) {
            self.disputed |= self.intervening
                || failed != self.failed
                || self
                    .answer
                    .as_deref()
                    .zip(text)
                    .is_some_and(|(old, new)| old != new);
            if self.answer.is_none() && !self.disputed {
                self.answer = text.map(str::to_owned);
            }
        } else {
            let id = item["turn_id"].as_str().filter(|s| !s.trim().is_empty());
            if id.is_some_and(|id| !self.closed.insert(id, self.current)) {
                self.disputed = true;
                self.intervening = true;
                return false;
            }
            self.current = ClosedTurn::default();
            self.id = id.map(str::to_owned);
            self.answer = text.map(str::to_owned).or(self.pending_answer.take());
            self.failed = failed;
            self.intervening = false;
            self.disputed = false;
        }
        !self.disputed
    }
}

/// Only client records can show a question or background task in progress.
#[derive(Default)]
pub struct TurnStatus {
    pub has_pending_question: bool,
    pub has_active_background: bool,
    pub disputed_completion: bool,
    pub aborted: bool,
}

impl TurnStatus {
    /// Only the person can say how it goes on: a question is open, or two answers to the same
    /// request contradict each other. Agents that still run don't keep their parent waiting.
    #[must_use]
    pub fn waiting(&self) -> bool {
        self.has_pending_question || self.disputed_completion
    }
}

/// Only a top-level user reply resolves an asynchronous form. A synchronous
/// tool has to return the corresponding answers, not just an acknowledgement.
#[must_use]
pub fn turn_status(tail: &str) -> TurnStatus {
    turn_context(tail).0
}

fn user_message(row: &Value) -> Option<std::borrow::Cow<'_, str>> {
    let item = &row["payload"];
    if row["type"] == "event_msg" && item["type"] == "user_message" {
        super::event_request(item).map(std::borrow::Cow::Borrowed)
    } else {
        super::response_request(row).map(std::borrow::Cow::Owned)
    }
}

fn request_text(row: &Value) -> Option<std::borrow::Cow<'_, str>> {
    if super::withheld_input(row) {
        return None;
    }
    user_message(row)
        .filter(|text| !text.is_empty() && !vapor_core::followup::is_question_reply(text))
}

pub(super) fn new_request(row: &Value) -> bool {
    request_text(row).is_some()
}

/// The third result counts ordinary input records belonging to a resumed
/// form exchange. A fresh request or an unrelated turn clears the count.
pub(crate) fn turn_context(tail: &str) -> (TurnStatus, Vec<PublicTurn>, usize, bool) {
    if !tail.contains("\"turn_id\"")
        && !tail.contains("turn_aborted")
        && !tail.contains("task_aborted")
        && !tail.contains("request_user_input")
        && !tail.contains("RequestUserInput")
        && !tail.contains("send_user_message_question_reply")
        && !tail.contains("is_secret")
        && !tail.contains("isSecret")
        && !tail.contains("SubAgentActivity")
        && !tail.contains("CollabAgentToolCall")
    {
        return (TurnStatus::default(), Vec::new(), 0, false);
    }
    let mut calls = HashSet::new();
    let mut running = HashSet::new();
    let mut forms = Forms::default();
    let mut completions = Completions::default();
    let mut replayed = false;
    let mut open_turn: Option<String> = None;
    let mut completed = false;
    for line in tail.lines() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let item = &row["payload"];
        match completions.observe(&row, open_turn.as_deref()) {
            Disposition::Ignore => {
                // A known late record need not make this turn disputed.
                // Never let a later reverse scan put the record back.
                replayed = true;
                continue;
            }
            Disposition::NewRequestAfterAbort => {
                replayed = true;
                forms = Forms::default();
                calls.clear();
                running.clear();
                completed = false;
                open_turn = item["turn_id"].as_str().map(str::to_owned);
            }
            Disposition::Keep => {}
        }
        // Older logs omit turn starts. A real request after completion
        // starts a new exchange even without a marker.
        if completed && new_request(&row) {
            open_turn = None;
            calls.clear();
            running.clear();
            completed = false;
        }
        forms.observe(&row, open_turn.as_deref());
        match (row["type"].as_str(), item["type"].as_str()) {
            (Some("event_msg"), Some("turn_complete" | "task_complete")) => {
                open_turn = item["turn_id"].as_str().map(str::to_owned);
                completed = true;
            }
            (Some("event_msg"), Some("turn_started" | "task_started")) => {
                open_turn = item["turn_id"].as_str().map(str::to_owned);
                completed = false;
                calls.clear();
                running.clear();
            }
            // A side message also emits "interacted". Only a call that
            // started work can put a thread in the running set.
            (Some("response_item"), Some("function_call"))
                if matches!(item["name"].as_str(), Some("followup_task" | "spawn_agent")) =>
            {
                if let Some(id) = item["call_id"].as_str().filter(|id| !id.is_empty()) {
                    calls.insert(id.to_owned());
                }
            }
            (Some("event_msg"), Some("item_completed")) => {
                let record = &item["item"];
                if record["type"] == "SubAgentActivity"
                    && let Some(thread) = record["agent_thread_id"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                {
                    match record["kind"].as_str() {
                        Some("interacted")
                            if record["id"].as_str().is_some_and(|id| calls.remove(id)) =>
                        {
                            running.insert(thread.to_owned());
                        }
                        Some("completed") => {
                            running.remove(thread);
                        }
                        _ => {}
                    }
                } else if record["type"] == "CollabAgentToolCall"
                    && let Some(states) = record["agents_states"].as_object()
                {
                    for (thread, state) in states {
                        match state["status"].as_str() {
                            Some("running" | "pending_init") => {
                                running.insert(thread.clone());
                            }
                            Some("completed" | "failed" | "shutdown") => {
                                running.remove(thread);
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    (
        TurnStatus {
            has_pending_question: forms.pending(),
            has_active_background: !running.is_empty(),
            disputed_completion: completions.disputed,
            aborted: completions.aborted,
        },
        forms.take_replies(),
        if forms.resumed_request.is_some() {
            forms.request_records
        } else {
            0
        },
        replayed,
    )
}

#[cfg(test)]
mod answer_tests {
    use super::*;
    use serde_json::json;

    fn waiting(title: &str, question: &str, call: &str, index: usize) -> bool {
        let start = json!({"type":"response_item","payload":{"type":"function_call","name":ASK,"call_id":"q","arguments":{"questions":[{"title":title}]}}});
        let entries = json!([{"questionItemId":json!([ASK,call,index]).to_string(),"question":question,"answer":"Phone"}]);
        let end = json!({"type":"event_msg","payload":{"type":"user_message","message":format!("<send_user_message_question_reply>{entries}</send_user_message_question_reply>")}});
        turn_status(&format!("{start}\n{end}")).has_pending_question
    }

    // [queue.answer-once] Codex 0.180 caps the title in the answer on
    // a UTF-8 boundary. One byte less, another ID, or another index
    // must not resolve the original question.
    #[test]
    fn codex_reply_uses_the_client_title_and_the_original_item() {
        let head = "Q".repeat(511);
        for (title, expected) in [
            (format!("{head}界?"), head.clone()),
            (format!("{head}xy"), format!("{head}x")),
            (
                "First\r\nSecond\nThird?".to_string(),
                "First  Second Third?".to_string(),
            ),
        ] {
            assert!(!waiting(&title, &expected, "q", 0));
            assert!(!waiting(&title, &title, "q", 0));
            assert!(waiting(&title, &expected, "other", 0));
            assert!(waiting(&title, &expected, "q", 1));
            assert!(waiting(&title, &expected[..expected.len() - 1], "q", 0));
            assert!(waiting(&title, &format!("{expected}x"), "q", 0));
        }
    }
}
