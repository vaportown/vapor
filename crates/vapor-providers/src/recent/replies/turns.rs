// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] Hold at most one tentative exchange. A tool result,
//! progress update, error, or cancellation must never become the final reply.

use super::{History, field, is_question_reply, public_message, public_parts};
use crate::claude::{AssistantMessage, main_record, request_text, same_answer};
use crate::codex::{
    context_only, event_request, extract_text_content, final_message, repeated_start,
    response_request, withheld_content, withheld_input,
};
use crate::completed_turn::{agy_finished, agy_step_text};
use crate::interrupted::{codex_turn_activity, record_ms};
use crate::questions::available;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, hash_map::Entry};
use vapor_proto::ProviderKind;

/// A replay can follow a completion or even a different conversation turn.
/// Keep only the first position and the fingerprint during this bounded read.
/// A withheld copy vetoes earlier and later copies of that request.
pub(super) struct Log<'a> {
    pub(super) history: &'a mut History,
    first: HashMap<String, Option<(u64, [u8; 32])>>,
}

impl<'a> Log<'a> {
    pub(super) fn new(history: &'a mut History) -> Self {
        Self {
            history,
            first: HashMap::new(),
        }
    }

    fn accepts(
        &mut self,
        task: Option<String>,
        position: u64,
        words: Option<(&str, &str)>,
    ) -> bool {
        let Some(task) = task.filter(|s| !s.is_empty()) else {
            return words.is_some();
        };
        let fingerprint = words.map(|(prompt, answer)| {
            let mut hash = Sha256::new();
            field(&mut hash, prompt.trim().as_bytes());
            field(&mut hash, answer.trim().as_bytes());
            <[u8; 32]>::from(hash.finalize())
        });
        match self.first.entry(task) {
            Entry::Vacant(slot) => {
                slot.insert(fingerprint.map(|hash| (position, hash)));
                words.is_some()
            }
            Entry::Occupied(mut slot) => {
                if let Some((prior, hash)) = *slot.get()
                    && fingerprint != Some(hash)
                {
                    self.history.rows.retain(|r| r.position != prior);
                    self.history.partial |= words.is_some();
                    slot.insert(None);
                }
                false
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Turn {
    prompt: Option<String>,
    position: u64,
    answer: Option<String>,
    at: u64,
    id: Option<String>,
    task: Option<String>,
    withheld: bool,
    provisional: bool,
    message: AssistantMessage,
}

impl Turn {
    // The discarded prefix can contain the only privacy marker for a
    // later Codex echo. Wait for a turn boundary before accepting one.
    pub(super) fn after_gap(kind: ProviderKind) -> Self {
        Self {
            withheld: kind == ProviderKind::Codex,
            ..Self::default()
        }
    }

    // A later copy of a damaged turn cannot establish what the gap hid.
    pub(super) fn discard(&mut self, log: &mut Log<'_>, kind: ProviderKind) {
        log.history.partial = true;
        log.accepts(self.task.take(), self.position, None);
        *self = Self::after_gap(kind);
    }

    pub(super) fn record(
        &mut self,
        log: &mut Log<'_>,
        kind: ProviderKind,
        row: &Value,
        position: u64,
    ) {
        match kind {
            ProviderKind::Claude => self.claude(log, row, position),
            ProviderKind::Codex => self.codex(log, row, position),
            ProviderKind::Antigravity => self.agy(log, row, position),
            ProviderKind::Grok => unreachable!("Grok owns its branch and receipts"),
        }
    }

    pub(super) fn end(&mut self, log: &mut Log<'_>) {
        let turn = std::mem::take(self);
        if turn.withheld {
            log.accepts(turn.task, turn.position, None);
        } else if !turn.provisional
            && let Some(prompt) = turn.prompt
            && let Some(answer) = turn.answer.or_else(|| turn.message.final_text())
            && log.accepts(turn.task, turn.position, Some((&prompt, &answer)))
        {
            log.history.push(
                turn.position,
                turn.at,
                turn.id.as_deref().unwrap_or_default(),
                &prompt,
                &answer,
            );
        }
    }

    fn start(
        &mut self,
        log: &mut Log<'_>,
        position: u64,
        task: Option<String>,
        prompt: Option<String>,
        withheld: bool,
    ) {
        // Replaying an identified request cannot make either copy public.
        // A different request may repeat the very same words.
        if task.is_some() && self.task == task && (self.withheld || withheld) {
            self.withheld = true;
            self.prompt = None;
            return;
        }
        self.end(log);
        self.task = task;
        self.position = position;
        self.withheld = withheld;
        self.prompt = prompt.filter(|_| !withheld);
    }

    fn claude(&mut self, log: &mut Log<'_>, row: &Value, position: u64) {
        if crate::claude::arrived(row).is_some() {
            self.end(log);
            return;
        }
        if !main_record(row) {
            return;
        }
        let message = row.get("message").unwrap_or(row);
        let tool = message["content"]
            .as_array()
            .is_some_and(|parts| parts.iter().any(|p| p["type"] == "tool_result"));
        if row["type"] == "user" && !tool
            || row["type"] == "attachment" && row["attachment"]["type"] == "queued_command"
        {
            let by_person = matches!(row["origin"]["kind"].as_str(), None | Some("human"));
            let visible = available(row)
                && public_message(message)
                && available(&row["attachment"])
                && public_parts(&row["attachment"]["prompt"]);
            let prompt = request_text(row).filter(|s| {
                by_person
                    && !super::super::claude::NOT_ASKED
                        .iter()
                        .any(|prefix| s.starts_with(prefix))
            });
            let id = row["uuid"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            self.start(log, position, id, prompt, !visible);
        } else if row["type"] == "assistant" && self.prompt.is_some() {
            if !available(row) || !public_message(message) {
                self.withheld = true;
                self.prompt = None;
                return;
            }
            if !same_answer(self.id.as_deref(), row) {
                self.message = AssistantMessage::default();
                self.id = message["id"]
                    .as_str()
                    .or_else(|| row["uuid"].as_str())
                    .map(str::to_owned);
            }
            self.message.append(row);
            self.at = record_ms(&row["timestamp"]).unwrap_or_default();
        }
    }

    fn agy(&mut self, log: &mut Log<'_>, row: &Value, position: u64) {
        let visible = available(row);
        let complete = visible
            && (row["truncated_fields"].is_null()
                || row["truncated_fields"]
                    .as_array()
                    .is_some_and(Vec::is_empty));
        log.history.partial |= !row["truncated_fields"].is_null() && !complete;
        if row["type"] == "USER_INPUT" {
            let person = matches!(row["source"].as_str(), Some("USER" | "USER_EXPLICIT"));
            let prompt =
                agy_step_text(row).filter(|_| person && complete && row["status"] == "DONE");
            let step = row["step_index"].as_u64().map(|id| id.to_string());
            self.start(log, position, step, prompt.map(str::to_owned), !visible);
        } else if row["type"] == "PLANNER_RESPONSE" {
            self.withheld |= !visible;
            self.answer = agy_step_text(row)
                .filter(|_| complete && agy_finished(row))
                .map(str::to_owned);
            self.at = record_ms(&row["created_at"]).unwrap_or_default();
            self.id = row["step_index"].as_u64().map(|id| id.to_string());
        }
    }

    // Codex emits the same utterance as a response item, a message event,
    // and a completed item. Wait for a boundary before publishing it once.
    fn codex(&mut self, log: &mut Log<'_>, row: &Value, position: u64) {
        let event = &row["payload"];
        let at = record_ms(&row["timestamp"]).unwrap_or_default();
        let kind = if row["type"] == "event_msg" {
            event["type"].as_str()
        } else {
            None
        };
        let item = &event["item"];
        let message = item["type"]
            .as_str()
            .filter(|_| matches!(kind, Some("item_started" | "item_completed")));
        let done = message.filter(|_| kind == Some("item_completed"));
        let response = row["type"] == "response_item" && event["type"] == "message";
        let allowed = available(row) && public_message(event) && public_message(item);
        if matches!(kind, Some("task_started" | "turn_started")) {
            if repeated_start(self.task.as_deref(), event) {
                self.withheld |= !allowed;
                return;
            }
            self.end(log);
            self.task = event["turn_id"].as_str().map(str::to_owned);
            self.withheld = !allowed;
            return;
        }
        if let (Some(start), Some(end)) = (self.task.as_deref(), event["turn_id"].as_str())
            && start != end
        {
            log.accepts(Some(end.to_owned()), position, None);
            self.discard(log, ProviderKind::Codex);
            return;
        }
        if self.task.is_none() {
            self.task = event["turn_id"].as_str().map(str::to_owned);
        }
        let complete = matches!(kind, Some("task_complete" | "turn_complete"));
        if matches!(
            kind,
            Some("turn_aborted" | "task_aborted" | "task_failed" | "turn_failed")
        ) {
            self.withheld = true;
            self.end(log);
            return;
        }
        // A private copy can precede or follow its public echo. A repeated
        // start or a transient error does not establish a new task.
        let input = message == Some("UserMessage")
            || kind == Some("user_message")
            || response && event["role"] == "user";
        let spoken = message == Some("AgentMessage")
            || kind == Some("agent_message")
            || response && event["role"] == "assistant";
        if self.withheld
            || kind == Some("error")
            || withheld_input(row)
            || message == Some("UserMessage") && withheld_content(&item["content"])
            || !allowed && (input || spoken || complete)
        {
            self.withheld = true;
            self.prompt = None;
            if complete {
                self.end(log);
            }
            return;
        }
        if input && kind != Some("item_started") {
            let (request, content) = if done == Some("UserMessage") {
                (
                    extract_text_content(&item["content"], true),
                    &item["content"],
                )
            } else if kind == Some("user_message") {
                (event_request(event).map(str::to_owned), &event["message"])
            } else {
                (response_request(row), &event["content"])
            };
            // Neither a context refresh nor a form reply is a new request.
            // An unknown or empty input, however, breaks the association.
            if context_only(content) || request.as_deref().is_some_and(is_question_reply) {
                return;
            }
            if request.is_none() {
                self.withheld = true;
                self.prompt = None;
                return;
            }
            let task = self.task.take();
            self.start(log, position, task, request, false);
            return;
        }
        if complete {
            self.provisional = false;
            if let Some(text) = event["last_agent_message"]
                .as_str()
                .filter(|t| !t.trim().is_empty())
            {
                self.answer = Some(text.to_owned());
            }
            if at != 0 {
                self.at = at;
            }
            if let Some(id) = event["turn_id"].as_str() {
                self.id = Some(id.to_owned());
            }
            self.end(log);
            return;
        }
        if self.prompt.is_none() {
            return;
        }
        if done == Some("AgentMessage") {
            self.provisional = self.task.is_some();
            self.answer = if item["phase"].is_null() || item["phase"] == "final_answer" {
                extract_text_content(&item["content"], false)
            } else {
                None
            };
            self.at = at;
            self.id = item["id"].as_str().map(str::to_owned);
        } else if kind == Some("agent_message") || response && event["role"] == "assistant" {
            self.provisional = self.task.is_some() || event["phase"].is_null();
            self.answer = final_message(row);
            self.at = at;
        } else if codex_turn_activity(row) {
            self.answer = None;
        }
    }
}
