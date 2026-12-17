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

#[derive(Deserialize)]
struct AsyncForm {
    questions: Vec<Question>,
}

#[derive(Deserialize)]
struct Question {
    title: String,
    #[serde(skip)]
    answer: Option<String>,
}

#[derive(Deserialize)]
struct Reply {
    #[serde(rename = "questionItemId")]
    id: String,
    question: String,
    answer: String,
}

#[derive(Default)]
pub(super) struct Forms {
    asynchronous: HashMap<String, AsyncForm>,
    calls: HashMap<String, crate::questions::Form>,
    unknown: bool,
}

// Both log representations use a user message for an answer. Retain
// just matching replies and coalesce duplicates from the two streams.
impl Forms {
    fn apply_reply(&mut self, text: &str) -> Option<PublicTurn> {
        if !vapor_core::followup::is_question_reply(text) {
            return None;
        }
        let replies = text
            .trim()
            .strip_prefix("<send_user_message_question_reply>")
            .and_then(|s| s.strip_suffix("</send_user_message_question_reply>"))
            .and_then(|s| serde_json::from_str::<Vec<Reply>>(s).ok());
        let Some(replies) = replies else {
            self.unknown = true;
            return None;
        };
        let mut public = Vec::new();
        for reply in replies {
            let Ok((name, id, index)) = serde_json::from_str::<(String, String, usize)>(&reply.id)
            else {
                continue;
            };
            let Some(item) = self
                .asynchronous
                .get_mut(&id)
                .and_then(|f| f.questions.get_mut(index))
            else {
                continue;
            };
            if name != ASK || item.title != reply.question {
                continue;
            }
            if let Some(prior) = &item.answer {
                if prior == &reply.answer {
                    continue;
                }
                if !prior.trim().is_empty() {
                    self.unknown = true;
                    continue;
                }
            }
            public.push(serde_json::json!({"questionItemId":reply.id,"question":item.title,"answer":reply.answer}));
            item.answer = Some(reply.answer);
        }
        crate::questions::public_reply(public)
    }

    fn open_async(&mut self, item: &Value) {
        let Some(id) = item["call_id"].as_str().filter(|s| !s.trim().is_empty()) else {
            self.unknown = true;
            return;
        };
        let form = match &item["arguments"] {
            Value::String(args) => serde_json::from_str::<AsyncForm>(args),
            args => AsyncForm::deserialize(args),
        };
        match form {
            Ok(form)
                if !form.questions.is_empty()
                    && !self.asynchronous.contains_key(id)
                    && !self.calls.contains_key(id)
                    && form.questions.iter().all(|q| !q.title.trim().is_empty()) =>
            {
                self.asynchronous.insert(id.to_owned(), form);
            }
            _ => self.unknown = true,
        }
    }

    fn pending(&self) -> bool {
        self.unknown
            || self.calls.values().any(crate::questions::Form::pending)
            || self.asynchronous.values().any(|f| {
                f.questions
                    .iter()
                    .any(|q| q.answer.as_ref().is_none_or(|a| a.trim().is_empty()))
            })
    }

    // Synchronous forms use identifiers instead of positions. Closing
    // the panel alone supplies no answers.
    fn start(&mut self, id: &Value, data: &Value) {
        use std::collections::hash_map::Entry;
        let Some(id) = id.as_str().filter(|s| !s.trim().is_empty()) else {
            self.unknown = true;
            return;
        };
        if self.asynchronous.contains_key(id) {
            self.unknown = true;
            return;
        }
        let parsed;
        let data = if let Some(raw) = data.as_str() {
            parsed = serde_json::from_str(raw).unwrap_or(Value::Null);
            &parsed
        } else {
            data
        };
        let Some(form) = crate::questions::Form::read(&data["questions"], "id") else {
            self.calls.remove(id);
            self.unknown = true;
            return;
        };
        match self.calls.entry(id.to_owned()) {
            Entry::Vacant(v) => {
                v.insert(form);
            }
            Entry::Occupied(o) if !o.get().same_questions(&form) => {
                o.remove();
                self.unknown = true;
            }
            Entry::Occupied(_) => {}
        }
    }

    fn answer(&mut self, id: &Value, data: &Value) -> Option<PublicTurn> {
        let form = self.calls.get_mut(id.as_str()?)?;
        let parsed;
        let data = if let Some(raw) = data.as_str() {
            parsed = serde_json::from_str(raw).ok()?;
            &parsed
        } else {
            data
        };
        form.answer(data, crate::questions::Format::Codex)
    }

    pub(super) fn observe(&mut self, row: &Value) -> Option<PublicTurn> {
        let item = &row["payload"];
        match (row["type"].as_str(), item["type"].as_str()) {
            (Some("event_msg"), Some("turn_started" | "task_started")) => *self = Self::default(),
            (Some("response_item"), Some("function_call")) if item["name"] == ASK => {
                self.open_async(item);
            }
            (Some("event_msg"), Some("user_message")) => {
                return self.apply_reply(item["message"].as_str()?);
            }
            (Some("response_item"), Some("message")) if item["role"] == "user" => {
                return self.apply_reply(&super::response_request(row)?);
            }
            (Some("event_msg"), Some("request_user_input")) => {
                self.start(&item["call_id"], item);
            }
            (Some("event_msg"), Some("item_started" | "item_completed"))
                if item["item"]["type"] == "RequestUserInput" =>
            {
                let record = &item["item"];
                let id = &record["id"];
                if item["type"] == "item_started" {
                    self.start(id, record);
                } else if crate::questions::successful(item) {
                    return self.answer(id, record);
                }
            }
            (Some("response_item"), Some("function_call"))
                if item["name"] == "request_user_input" =>
            {
                self.start(&item["call_id"], &item["arguments"]);
            }
            (Some("response_item"), Some("function_call_output"))
                if !self.calls.is_empty() && crate::questions::successful(item) =>
            {
                return self.answer(&item["call_id"], &item["output"]);
            }
            _ => {}
        }
        None
    }
}

/// Only client records can show a question or background task in progress.
#[derive(Default)]
pub struct TurnStatus {
    pub has_pending_question: bool,
    pub has_active_background: bool,
}

impl TurnStatus {
    #[must_use]
    pub fn waiting(&self) -> bool {
        self.has_pending_question || self.has_active_background
    }
}

// spec[impl session.rotation.at-limit]
/// Only a top-level user reply resolves an asynchronous form. A synchronous
/// tool has to return the corresponding answers, not just an acknowledgement.
#[must_use]
pub fn turn_status(tail: &str) -> TurnStatus {
    turn_context(tail).0
}

pub(crate) fn turn_context(tail: &str) -> (TurnStatus, Vec<PublicTurn>) {
    if !tail.contains("request_user_input")
        && !tail.contains("RequestUserInput")
        && !tail.contains("SubAgentActivity")
        && !tail.contains("CollabAgentToolCall")
    {
        return (TurnStatus::default(), Vec::new());
    }
    let mut calls = HashSet::new();
    let mut running = HashSet::new();
    let mut forms = Forms::default();
    let mut answers = Vec::new();
    for line in tail.lines() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(reply) = forms.observe(&row) {
            answers.push(reply);
        }
        let item = &row["payload"];
        match (row["type"].as_str(), item["type"].as_str()) {
            (Some("event_msg"), Some("turn_started" | "task_started")) => {
                answers.clear();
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
        },
        answers,
    )
}
