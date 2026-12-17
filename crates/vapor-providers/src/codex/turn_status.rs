// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Acknowledging a request for input only opens the form. Match every
//! answer to its own call and item before allowing automatic follow-up.
//! Keep the result local. This never selects or sends an answer.

use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

const ASK: &str = "request_user_input_async";

#[derive(Deserialize)]
struct Form {
    questions: Vec<Question>,
}

#[derive(Deserialize)]
struct Question {
    title: String,
    #[serde(skip)]
    answered: bool,
}

#[derive(Deserialize)]
struct Reply {
    #[serde(rename = "questionItemId")]
    id: String,
    question: String,
    answer: String,
}

// Both log representations use a user message for an answer. It is still
// activity, but it supplies context for the task instead of replacing it.
// Keep malformed answers out of the request slot too. Only apply_reply can
// establish that all items were answered.
pub(crate) fn question_reply_body(text: &str) -> Option<&str> {
    text.trim()
        .strip_prefix("<send_user_message_question_reply>")?
        .strip_suffix("</send_user_message_question_reply>")
}

fn apply_reply(forms: &mut HashMap<String, Form>, text: &str) {
    let Some(body) = question_reply_body(text) else {
        return;
    };
    let Ok(replies) = serde_json::from_str::<Vec<Reply>>(body) else {
        return;
    };
    for reply in replies {
        let Ok((name, id, index)) = serde_json::from_str::<(String, String, usize)>(&reply.id)
        else {
            continue;
        };
        if name == ASK
            && !reply.answer.trim().is_empty()
            && let Some(item) = forms.get_mut(&id).and_then(|f| f.questions.get_mut(index))
            && item.title == reply.question
        {
            item.answered = true;
        }
    }
}

// Older synchronous forms also appear as native events. They use question
// identifiers instead of positions. A matching tool reply needs an actual
// answer for every question. Completion of the panel alone isn't a reply.
#[derive(Default)]
struct NativeForms {
    open: HashMap<String, HashSet<String>>,
    unknown: bool,
}

impl NativeForms {
    fn start(&mut self, id: &Value, data: &Value) {
        let Some(id) = id.as_str().filter(|s| !s.is_empty()) else {
            self.unknown = true;
            return;
        };
        let parsed;
        let data = if let Some(raw) = data.as_str() {
            parsed = serde_json::from_str(raw).unwrap_or(Value::Null);
            &parsed
        } else {
            data
        };
        let Some(questions) = data["questions"].as_array().filter(|q| !q.is_empty()) else {
            self.unknown = true;
            return;
        };
        let ids = self.open.entry(id.to_owned()).or_default();
        for question in questions {
            if let Some(key) = question["id"].as_str().filter(|s| !s.is_empty()) {
                ids.insert(key.to_owned());
            } else {
                self.unknown = true;
            }
        }
    }

    fn answer(&mut self, id: &Value, data: &Value) {
        let Some(id) = id.as_str() else { return };
        let Some(pending) = self.open.get_mut(id) else {
            return;
        };
        let parsed;
        let data = if let Some(raw) = data.as_str() {
            let Ok(value) = serde_json::from_str::<Value>(raw) else {
                return;
            };
            parsed = value;
            &parsed
        } else {
            data
        };
        if data["is_error"] == true || !data["error"].is_null() {
            return;
        }
        if let Some(answers) = data["answers"].as_object() {
            pending.retain(|key| {
                !answers
                    .get(key)
                    .and_then(|a| a["answers"].as_array())
                    .is_some_and(|list| {
                        list.iter()
                            .any(|a| a.as_str().is_some_and(|s| !s.trim().is_empty()))
                    })
            });
        }
        if pending.is_empty() {
            self.open.remove(id);
        }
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
    if !tail.contains("request_user_input")
        && !tail.contains("RequestUserInput")
        && !tail.contains("SubAgentActivity")
        && !tail.contains("CollabAgentToolCall")
    {
        return TurnStatus::default();
    }
    let mut calls = HashSet::new();
    let mut running = HashSet::new();
    let mut forms = HashMap::new();
    let mut native = NativeForms::default();
    let mut unknown = false;
    for line in tail.lines() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let item = &row["payload"];
        match (row["type"].as_str(), item["type"].as_str()) {
            (Some("event_msg"), Some("turn_started" | "task_started")) => {
                forms.clear();
                native = NativeForms::default();
                calls.clear();
                running.clear();
                unknown = false;
            }
            (Some("event_msg"), Some("request_user_input")) => {
                native.start(&item["call_id"], item);
            }
            (Some("event_msg"), Some("item_started" | "item_completed"))
                if item["item"]["type"] == "RequestUserInput" =>
            {
                let record = &item["item"];
                let id = &record["id"];
                if item["type"] == "item_started" {
                    native.start(id, record);
                } else {
                    native.answer(id, record);
                }
            }
            (Some("response_item"), Some("function_call"))
                if item["name"] == "request_user_input" =>
            {
                native.start(&item["call_id"], &item["arguments"]);
            }
            (Some("response_item"), Some("function_call_output")) if item["is_error"] != true => {
                native.answer(&item["call_id"], &item["output"]);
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
            (Some("response_item"), Some("function_call")) if item["name"] == ASK => {
                let Some(id) = item["call_id"].as_str().filter(|s| !s.is_empty()) else {
                    unknown = true;
                    continue;
                };
                let form = match &item["arguments"] {
                    Value::String(args) => serde_json::from_str::<Form>(args),
                    args => Form::deserialize(args),
                };
                match form {
                    Ok(form) if !form.questions.is_empty() && !forms.contains_key(id) => {
                        forms.insert(id.to_owned(), form);
                    }
                    _ => unknown = true,
                }
            }
            (Some("event_msg"), Some("user_message")) if !forms.is_empty() => {
                if let Some(text) = item["message"].as_str() {
                    apply_reply(&mut forms, text);
                }
            }
            (Some("response_item"), Some("message"))
                if !forms.is_empty() && item["role"] == "user" =>
            {
                if let Some(text) = super::response_request(&row) {
                    apply_reply(&mut forms, &text);
                }
            }
            _ => {}
        }
    }
    TurnStatus {
        has_pending_question: unknown
            || native.unknown
            || !native.open.is_empty()
            || forms
                .values()
                .any(|f| f.questions.iter().any(|q| !q.answered)),
        has_active_background: !running.is_empty(),
    }
}
