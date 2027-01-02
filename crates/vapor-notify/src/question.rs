// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A volatile exchange with the owner of an interactive question. Permission
//! answers and question values have disjoint wire types and routes.

use crate::menu::Took;
use serde::{Deserialize, Serialize};

pub const PATH: &str = "/v2/question/timed";
pub const LIFETIME_MS: u64 = 5_000;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub session_id: String,
    pub instance: String,
    pub form: Option<Form>,
    pub took: Option<Took>,
    /// A one-time reply to ReadDraft for this form. Never part of a poll renewal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<Draft>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    pub issued_ms: u64,
    pub text: String,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Form {
    pub id: u64,
    pub original: String,
    pub input: Input,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Input {
    Choices(Vec<String>),
    /// The first `answers` buttons submit a choice. The rest change
    /// the editor or page without submitting anything.
    Menu {
        labels: Vec<String>,
        answers: usize,
    },
    /// Named choices only. The write-in slot is a distinct control.
    WithOther(Vec<String>),
    /// These choices stay available while the person edits the last row.
    /// The draft itself stays in the client until the person requests it.
    WithDraft {
        labels: Vec<String>,
        /// Rows and columns available for checking the pasted answer.
        room: (usize, usize),
    },
    Text,
    Reveal,
    Preview,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Value {
    Choice(usize),
    Text(String),
    ReadDraft,
    Reveal,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub id: u64,
    pub value: Value,
    pub issued_ms: u64,
}
#[derive(Default, Serialize, Deserialize)]
pub struct Reply {
    pub answer: Option<Answer>,
}

fn valid(s: &str, lines: bool) -> bool {
    !s.trim().is_empty()
        && !s.chars().any(|c| {
            (c.is_control() && !(lines && c == '\n'))
                || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
}
pub fn valid_text(text: &str) -> bool {
    text.len() <= 4000 && text.trim() == text && valid(text, false)
}

impl Form {
    pub fn valid(&self) -> bool {
        self.id > 0
            && self.original.len() <= 16_384
            && valid(&self.original, true)
            && !matches!(&self.input, Input::Menu { labels, answers } if *answers > labels.len())
            && match &self.input {
                Input::WithDraft {
                    room: (rows, cols), ..
                } if !(1..=6).contains(rows) || !(8..=65_535).contains(cols) => false,
                Input::Choices(labels)
                | Input::Menu { labels, .. }
                | Input::WithOther(labels)
                | Input::WithDraft { labels, .. } => {
                    (1..=32).contains(&labels.len())
                        && labels.iter().all(|s| s.len() <= 1024 && valid(s, false))
                }
                _ => true,
            }
    }
    pub fn accepts(&self, value: &Value) -> bool {
        match (&self.input, value) {
            (
                Input::Choices(labels)
                | Input::Menu { labels, .. }
                | Input::WithOther(labels)
                | Input::WithDraft { labels, .. },
                Value::Choice(i),
            ) => (1..=labels.len()).contains(i),
            (Input::Reveal, Value::Reveal) | (Input::WithDraft { .. }, Value::ReadDraft) => true,
            (Input::Text | Input::WithOther(_) | Input::WithDraft { .. }, Value::Text(s)) => {
                valid_text(s)
            }
            _ => false,
        }
    }
}
impl Answer {
    pub fn current(&self, now: Option<u64>) -> bool {
        now.and_then(|at| at.checked_sub(self.issued_ms))
            .is_some_and(|elapsed| elapsed < LIFETIME_MS)
    }
}

/// A tool invocation can wait directly for an ordinary answer. There are
/// no permission or terminal controls in this protocol.
pub const ASK: &str = "/v2/question/ask";
pub const OPENCODE: &str = "/v2/question/opencode";
pub const PERMIT_TOOL: &str = "Allow once";
pub const DECLINE_TOOL: &str = "Decline";
pub const WAIT_SECS: u64 = 270;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub prompt: String,
    pub labels: Vec<String>,
    pub many: bool,
}

impl Field {
    pub fn valid(&self) -> bool {
        self.prompt.len() <= 16_384
            && valid(&self.prompt, true)
            && self.labels.len() <= 32
            && (!self.many || !self.labels.is_empty())
            && self
                .labels
                .iter()
                .enumerate()
                .all(|(i, s)| s.len() <= 512 && valid(s, false) && !self.labels[..i].contains(s))
    }
}
/// An OpenCode answer is complete when its private form API accepts it.
/// Intermediate questions are staged until the person reviews the group.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum OpenCode {
    PermitQuestion,
    Field { field: Field, staged: bool },
    Receipt { id: String, accepted: bool },
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub id: String,
    pub values: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    // [queue.changed] A control can only use a numbered button of
    // its own menu. The count cannot authorize a missing answer.
    #[test]
    fn a_menu_keeps_its_control_boundary_and_rejects_missing_buttons() {
        for answers in [0, 1, 2, 3, usize::MAX] {
            let menu = Form {
                id: 1,
                original: "Which option?".into(),
                input: Input::Menu {
                    labels: vec!["First".into(), "Next option".into()],
                    answers,
                },
            };
            let json = serde_json::to_vec(&menu).unwrap();
            let copy: Form = serde_json::from_slice(&json).unwrap();
            assert!(copy == menu);
            assert_eq!(copy.valid(), answers <= 2);
            assert!(!copy.accepts(&Value::Choice(0)));
            assert!(copy.accepts(&Value::Choice(2)));
            assert!(!copy.accepts(&Value::Choice(3)));
            assert!(!copy.accepts(&Value::Text("Second".into())));
            assert!(!copy.accepts(&Value::ReadDraft));
            assert!(!copy.accepts(&Value::Reveal));
        }
    }
    // [queue.unsure] A write-in has a bounded editor, separate
    // from the numbered answers.
    #[test]
    fn a_draft_needs_room_to_check_its_echo() {
        let offer = |room| Form {
            id: 1,
            original: "Size?".into(),
            input: Input::WithDraft {
                labels: vec!["Small".into()],
                room,
            },
        };
        for room in [(0, 70), (7, 70), (1, 7), (6, 65_536)] {
            assert!(!offer(room).valid());
        }
        let draft = offer((6, 70));
        assert!(draft.valid() && draft.accepts(&Value::ReadDraft));
        assert!(draft.accepts(&Value::Choice(1)));
        assert!(!draft.accepts(&Value::Choice(2)));
        assert!(!draft.accepts(&Value::Text("x\ny".into())));
    }

    #[test]
    fn input_is_data_for_one_field_only() {
        let form = Form {
            id: 1,
            original: "Name?".into(),
            input: Input::Text,
        };
        assert!(!form.accepts(&Value::Choice(1)));
        for bad in ["\r", "\u{001b}[201~", "x\ny", "x\u{202e}"] {
            assert!(!form.accepts(&Value::Text(bad.into())));
        }
        let answer = Answer {
            id: 1,
            value: Value::Text("猫".into()),
            issued_ms: 1000,
        };
        assert!(form.accepts(&answer.value));
        assert!(answer.current(Some(1000)));
        for now in [None, Some(999), Some(6000)] {
            assert!(!answer.current(now));
        }
    }
}
