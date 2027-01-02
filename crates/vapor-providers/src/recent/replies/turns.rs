// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] Hold at most one tentative exchange. A tool result,
//! progress update, error, or cancellation must never become the final reply.

use super::{History, public_message, public_parts};
use crate::claude::{AssistantMessage, main_record, request_text, same_answer};
use crate::codex::{
    event_request, extract_text_content, final_message, repeated_start, response_request,
    withheld_input,
};
use crate::completed_turn::{agy_finished, agy_step_text};
use crate::interrupted::{codex_turn_activity, record_ms};
use crate::questions::available;
use serde_json::Value;
use vapor_proto::ProviderKind;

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

    pub(super) fn record(
        &mut self,
        history: &mut History,
        kind: ProviderKind,
        row: &Value,
        position: u64,
    ) {
        match kind {
            ProviderKind::Claude => self.claude(history, row, position),
            ProviderKind::Codex => self.codex(history, row, position),
            ProviderKind::Antigravity => self.agy(history, row, position),
            ProviderKind::Grok => unreachable!("Grok owns its branch and receipts"),
        }
    }

    pub(super) fn end(&mut self, history: &mut History) {
        let turn = std::mem::take(self);
        if !turn.withheld
            && !turn.provisional
            && let Some(prompt) = turn.prompt
            && let Some(answer) = turn.answer.or_else(|| turn.message.final_text())
        {
            history.push(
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
        history: &mut History,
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
        self.end(history);
        self.task = task;
        self.position = position;
        self.withheld = withheld;
        self.prompt = prompt.filter(|_| !withheld);
    }

    fn claude(&mut self, history: &mut History, row: &Value, position: u64) {
        if crate::claude::arrived(row).is_some() {
            self.end(history);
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
            self.start(history, position, id, prompt, !visible);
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

    fn agy(&mut self, history: &mut History, row: &Value, position: u64) {
        let visible = available(row);
        let complete = visible
            && (row["truncated_fields"].is_null()
                || row["truncated_fields"]
                    .as_array()
                    .is_some_and(Vec::is_empty));
        history.partial |= !row["truncated_fields"].is_null() && !complete;
        if row["type"] == "USER_INPUT" {
            let person = matches!(row["source"].as_str(), Some("USER" | "USER_EXPLICIT"));
            let prompt =
                agy_step_text(row).filter(|_| person && complete && row["status"] == "DONE");
            let step = row["step_index"].as_u64().map(|id| id.to_string());
            self.start(history, position, step, prompt.map(str::to_owned), !visible);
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
    fn codex(&mut self, history: &mut History, row: &Value, position: u64) {
        let event = &row["payload"];
        let at = record_ms(&row["timestamp"]).unwrap_or_default();
        let kind = if row["type"] == "event_msg" {
            event["type"].as_str()
        } else {
            None
        };
        let item = &event["item"];
        let done = item["type"]
            .as_str()
            .filter(|_| kind == Some("item_completed"));
        let response = row["type"] == "response_item" && event["type"] == "message";
        let allowed = available(row) && public_message(event) && public_message(item);
        if matches!(kind, Some("task_started" | "turn_started")) {
            if repeated_start(self.task.as_deref(), event) {
                self.withheld |= !allowed;
                return;
            }
            self.end(history);
            self.task = event["turn_id"].as_str().map(str::to_owned);
            self.withheld = !allowed;
            return;
        }
        if let (Some(start), Some(end)) = (self.task.as_deref(), event["turn_id"].as_str())
            && start != end
        {
            history.partial = true;
            *self = Self::after_gap(ProviderKind::Codex);
            return;
        }
        let complete = matches!(kind, Some("task_complete" | "turn_complete"));
        if matches!(
            kind,
            Some("turn_aborted" | "task_aborted" | "task_failed" | "turn_failed")
        ) {
            *self = Self::default();
            return;
        }
        // A private copy can precede or follow its public echo. A repeated
        // start or a transient error does not establish a new task.
        let input = done == Some("UserMessage")
            || kind == Some("user_message")
            || response && event["role"] == "user";
        let spoken = done == Some("AgentMessage")
            || kind == Some("agent_message")
            || response && event["role"] == "assistant";
        if self.withheld
            || kind == Some("error")
            || withheld_input(row)
            || !allowed && (input || spoken || complete)
        {
            *self = Self {
                task: self.task.take().filter(|_| !complete),
                withheld: !complete,
                ..Self::default()
            };
            return;
        }
        let request = if done == Some("UserMessage") {
            extract_text_content(&item["content"], true)
        } else if kind == Some("user_message") {
            event_request(event).map(str::to_owned)
        } else {
            response_request(row)
        };
        if request.is_some() || done == Some("UserMessage") || kind == Some("user_message") {
            let task = self.task.take();
            self.start(history, position, task, request, false);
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
            self.end(history);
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
