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
    /// Can include scrolling, recovery, or a menu from an older wrapper.
    Choices(Vec<String>),
    /// Every button selects a named answer on a complete menu.
    Answers(Vec<String>),
    /// A menu that stays in the terminal. The first `answers` buttons
    /// submit an answer. Any others open an editor or change the page.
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
    /// The prompt is known. Only the client's own editor can receive an answer.
    InPane,
    /// The panel is incomplete. It may still need a question hint.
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
// A wrap in Home can turn any gap between words into the same line break.
fn distinct(labels: &[String]) -> bool {
    labels.iter().enumerate().all(|(i, label)| {
        labels[..i]
            .iter()
            .all(|other| other.split_whitespace().ne(label.split_whitespace()))
    })
}

impl Input {
    /// Use the same labels for redaction, validation and dispatch.
    pub fn labels(&self) -> Option<&[String]> {
        match self {
            Self::Choices(labels)
            | Self::Answers(labels)
            | Self::Menu { labels, .. }
            | Self::WithDraft { labels, .. }
            | Self::WithOther(labels) => Some(labels),
            Self::Text | Self::Reveal | Self::InPane | Self::Preview => None,
        }
    }
}

pub fn valid_text(text: &str) -> bool {
    text.len() <= 4000 && text.trim() == text && valid(text, false)
}

impl Form {
    pub fn valid(&self) -> bool {
        self.id > 0
            && self.original.len() <= 16_384
            && valid(&self.original, true)
            && !matches!(&self.input, Input::WithDraft { room: (rows, cols), .. }
                if !(1..=6).contains(rows) || !(8..=65_535).contains(cols))
            && !matches!(&self.input, Input::Menu { labels, answers } if *answers > labels.len())
            && self.input.labels().is_none_or(|labels| {
                (1..=32).contains(&labels.len())
                    && labels.iter().all(|s| s.len() <= 1024 && valid(s, false))
            })
    }

    /// [queue.unsure] An older wrapper can send identical first rows for
    /// different choices. Keep the original offer for renewal checks, but
    /// use the same controls to display and accept an answer.
    pub fn controls(&self) -> &Input {
        if self.input.labels().is_some_and(|labels| !distinct(labels)) {
            &Input::InPane
        } else {
            &self.input
        }
    }

    pub fn accepts(&self, value: &Value) -> bool {
        let input = self.controls();
        match value {
            Value::Choice(i) => input
                .labels()
                .is_some_and(|labels| (1..=labels.len()).contains(i)),
            Value::Reveal => *input == Input::Reveal,
            Value::ReadDraft => matches!(input, Input::WithDraft { .. }),
            Value::Text(s) => {
                matches!(
                    input,
                    Input::Text | Input::WithOther(_) | Input::WithDraft { .. }
                ) && valid_text(s)
            }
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
                .all(|s| s.len() <= 512 && valid(s, false))
            && distinct(&self.labels)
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

    #[test]
    fn a_menu_can_only_identify_answers_among_its_own_buttons() {
        let menu = |answers| Form {
            id: 1,
            original: "Which device?".into(),
            input: Input::Menu {
                labels: vec!["Desktop".into(), "Open notes".into()],
                answers,
            },
        };
        for n in 0..=2 {
            let form = menu(n);
            assert!(form.valid());
            assert!(form.accepts(&Value::Choice(1)));
            assert!(form.accepts(&Value::Choice(2)));
            assert!(!form.accepts(&Value::Choice(3)));
            assert!(!form.accepts(&Value::Text("Notes".into())));
        }
        assert!(!menu(3).valid());
    }

    // [queue.unsure] Options from a client hook or the OpenCode broker
    // must stay distinct even when whitespace falls at the end of a row.
    #[test]
    fn choices_cannot_differ_only_in_the_spacing_between_words() {
        for many in [false, true] {
            let mut field = Field {
                prompt: "Which copy?".into(),
                labels: vec!["Keep the client".into(), "Keep the server".into()],
                many,
            };
            assert!(field.valid());
            for duplicate in ["Keep the client", "Keep  the client", " Keep the client "] {
                field.labels[1] = duplicate.into();
                assert!(!field.valid(), "{duplicate:?}");
            }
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
        let hidden = Form {
            input: Input::WithDraft {
                labels: vec!["Use mine".into(), "Use  mine".into()],
                room: (6, 70),
            },
            ..draft.clone()
        };
        for value in [
            Value::ReadDraft,
            Value::Choice(1),
            Value::Text("New".into()),
        ] {
            assert!(!hidden.accepts(&value));
        }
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
