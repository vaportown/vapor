// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Match native forms before extracting any public text. Tool output can
//! contain private fields alongside the person's answers.

use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use vapor_proto::PublicTurn;

/// A provider can flag any level of a form, including the enclosing
/// message. Check each level before looking at its text.
pub(crate) fn available(value: &Value) -> bool {
    [
        "is_secret",
        "isSecret",
        "is_error",
        "isError",
        "cancelled",
        "canceled",
    ]
    .iter()
    .all(|key| matches!(value.get(*key), None | Some(Value::Bool(false))))
        && value["error"].is_null()
        && !matches!(
            value["status"].as_str(),
            Some("failed" | "cancelled" | "canceled" | "error" | "aborted")
        )
}

pub(crate) fn successful(result: &Value) -> bool {
    available(result)
        && (result["status"].is_null()
            || matches!(
                result["status"].as_str(),
                Some("completed" | "success" | "succeeded")
            ))
}

/// A client can log a single answer several times. Stage the public
/// fields until every copy in this exchange has been checked. A late
/// privacy or cancellation marker must win in either order.
#[derive(Default)]
pub(crate) struct Replies<K> {
    turns: Vec<(K, PublicTurn)>,
    withheld: HashSet<K>,
}

impl<K: Eq + std::hash::Hash> Replies<K> {
    pub fn push(&mut self, key: K, reply: PublicTurn) {
        if !self.withheld.contains(&key) {
            self.turns.push((key, reply));
        }
    }

    pub fn answer(&mut self, key: K, form: &mut Form, data: &Value, format: Format) {
        // Some result records repeat the questions with more metadata
        // than was available when the form first opened.
        let field = match format {
            Format::Codex => "id",
            Format::Claude => "question",
        };
        if !successful(data)
            || data.get("questions").is_some_and(|items| {
                Form::read(items, field).is_none_or(|other| !form.same_questions(&other))
            })
            || data["answers"].as_object().is_some_and(|answers| {
                answers
                    .iter()
                    .any(|(id, value)| form.questions.contains_key(id) && !successful(value))
            })
        {
            self.withhold(key);
        } else if let Some(reply) = form.answer(data, format) {
            self.push(key, reply);
        }
    }

    pub fn withhold(&mut self, key: K) {
        self.withheld.insert(key);
    }

    pub fn blocked(&self) -> bool {
        !self.withheld.is_empty()
    }

    pub fn take(&mut self) -> Vec<PublicTurn> {
        self.turns
            .drain(..)
            .filter_map(|(key, turn)| (!self.withheld.contains(&key)).then_some(turn))
            .collect()
    }
}

/// Use existing reply boundaries so the next client can distinguish a
/// person's answers from a new task. Never copy the whole result object.
pub(crate) fn public_reply(items: Vec<Value>) -> Option<PublicTurn> {
    (!items.is_empty()).then(|| PublicTurn {
        role: "user".into(),
        text: format!(
            "<send_user_message_question_reply>\n{}\n</send_user_message_question_reply>",
            Value::Array(items)
        ),
    })
}

struct Question {
    title: String,
    answers: Option<Vec<String>>,
}

pub(crate) struct Form {
    questions: BTreeMap<String, Question>,
    conflict: bool,
}

impl Form {
    /// Codex identifies an answer by item ID. Claude uses the question
    /// itself. Never let two declared questions share a single answer.
    pub fn read(items: &Value, key: &str) -> Option<Self> {
        let mut questions = BTreeMap::new();
        for q in items.as_array()? {
            let id = q[key].as_str()?;
            if id.trim().is_empty() || !available(q) {
                return None;
            }
            let title = q.get("question").map_or(Some(id), Value::as_str)?;
            if title.trim().is_empty()
                || questions
                    .insert(
                        id.to_owned(),
                        Question {
                            title: title.to_owned(),
                            answers: None,
                        },
                    )
                    .is_some()
            {
                return None;
            }
        }
        (!questions.is_empty()).then_some(Self {
            questions,
            conflict: false,
        })
    }

    pub fn same_questions(&self, other: &Self) -> bool {
        self.questions
            .iter()
            .map(|(k, q)| (k, &q.title))
            .eq(other.questions.iter().map(|(k, q)| (k, &q.title)))
    }

    pub fn pending(&self) -> bool {
        self.conflict || self.questions.values().any(|q| q.answers.is_none())
    }

    // spec[impl session.rotation.at-limit]
    fn answer(&mut self, data: &Value, format: Format) -> Option<PublicTurn> {
        let answers = data["answers"].as_object()?;
        let mut public = Vec::new();
        for (id, value) in answers {
            let Some(question) = self.questions.get_mut(id) else {
                continue;
            };
            let values = match format {
                Format::Codex => &value["answers"],
                Format::Claude => value,
            };
            let choices: Vec<_> = match values {
                Value::String(s) if matches!(format, Format::Claude) => vec![s.clone()],
                Value::Array(items) => {
                    let Some(choices) = items
                        .iter()
                        .map(|v| v.as_str().map(str::to_owned))
                        .collect()
                    else {
                        continue;
                    };
                    choices
                }
                _ => continue,
            };
            if choices.is_empty() || choices.iter().any(|s| s.trim().is_empty()) {
                continue;
            }
            if let Some(old) = &question.answers {
                self.conflict |= old != &choices;
                continue;
            }
            public.push(json!({"question":question.title,"answer":choices}));
            question.answers = Some(choices);
        }
        public_reply(public)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Format {
    Claude,
    Codex,
}
