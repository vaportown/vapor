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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub picks: Vec<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteIn {
    None,
    Other,
    Draft,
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
    /// The client's own question. The checked options and text
    /// travel together, only in a reply to ReadDraft.
    Native {
        labels: Vec<String>,
        many: bool,
        write: WriteIn,
    },
    Text,
    Reveal,
    Preview,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Value {
    Choice(usize),
    Several {
        picks: Vec<usize>,
        text: Option<String>,
    },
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
            | Self::Menu { labels, .. }
            | Self::Native { labels, .. }
            | Self::WithDraft { labels, .. }
            | Self::WithOther(labels) => Some(labels),
            Self::Text | Self::Reveal | Self::Preview => None,
        }
    }
}

/// [queue.answer-once] Every checked option occurs once in form order.
pub fn valid_picks(picks: &[usize], labels: usize) -> bool {
    picks.last().is_none_or(|last| *last < labels) && picks.windows(2).all(|pair| pair[0] < pair[1])
}

/// [queue.first] An unfinished line can end at a word break. Preserve
/// that space for the next keystroke. Submitted text has its own check.
pub fn valid_draft(text: &str) -> bool {
    text.len() <= 4000 && valid(text, false)
}

pub fn valid_text(text: &str) -> bool {
    text.trim() == text && valid_draft(text)
}

impl Form {
    pub fn valid(&self) -> bool {
        self.id > 0
            && self.original.len() <= 16_384
            && valid(&self.original, true)
            && !matches!(&self.input, Input::Menu { labels, answers } if *answers > labels.len())
            && !matches!(&self.input, Input::WithDraft { room: (rows, cols), .. }
                if !(1..=6).contains(rows) || !(8..=65_535).contains(cols))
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
            &Input::Preview
        } else {
            &self.input
        }
    }

    pub fn accepts(&self, value: &Value) -> bool {
        let input = self.controls();
        match value {
            Value::Several { picks, text } => {
                let Input::Native {
                    labels,
                    many: true,
                    write,
                } = input
                else {
                    return false;
                };
                (!picks.is_empty() || text.is_some())
                    && valid_picks(picks, labels.len())
                    && text
                        .as_ref()
                        .is_none_or(|s| *write != WriteIn::None && valid_text(s))
            }
            Value::Choice(i) => {
                !matches!(input, Input::Native { many: true, .. })
                    && input
                        .labels()
                        .is_some_and(|labels| (1..=labels.len()).contains(i))
            }
            Value::Reveal => *input == Input::Reveal,
            Value::ReadDraft => matches!(
                input,
                Input::WithDraft { .. }
                    | Input::Native {
                        write: WriteIn::Draft,
                        ..
                    }
            ),
            Value::Text(s) => {
                matches!(
                    input,
                    Input::Text
                        | Input::WithOther(_)
                        | Input::WithDraft { .. }
                        | Input::Native {
                            many: false,
                            write: WriteIn::Other | WriteIn::Draft,
                            ..
                        }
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
/// [queue.answer-once] Older hooks and brokers accept only labels for
/// checkboxes. Signal support in the query so old daemons can ignore it
/// without rejecting a field or requiring a second submission.
pub const WITH_TEXT: &str = "with_text=1";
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
    /// [queue.person-answers] The last answer may be the person's
    /// own text. All earlier answers must name different labels.
    pub fn accepts(&self, values: &[String]) -> bool {
        if values.is_empty()
            || (!self.many && values.len() != 1)
            || values.len() > self.labels.len() + 1
        {
            return false;
        }
        values.iter().enumerate().all(|(i, value)| {
            !values[..i].contains(value)
                && (self.labels.contains(value)
                    || (i + 1 == values.len() && value.len() <= 4000 && valid(value, true)))
        })
    }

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
        assert!(valid_draft("North  "));
        assert!(!draft.accepts(&Value::Text("North  ".into())));
        for invalid in ["   ", "North\nwind", "North\t", &"a".repeat(4001)] {
            assert!(!valid_draft(invalid));
        }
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

// [queue.changed] An answer cannot add a hidden check, two write-ins,
// or a write-in when a client has disabled bracketed paste.
#[cfg(test)]
#[test]
fn a_native_question_accepts_only_its_own_kind_of_answer() {
    let form = |many, write: &str| {
        serde_json::from_value::<Form>(serde_json::json!({
        "id":3,"original":"Which platform?","input":{"native":{"labels":["Desktop","Phone"],"many":many,"write":write}}
    })).unwrap()
    };
    let checks = |picks: Vec<usize>, text: Option<&str>| {
        serde_json::from_value(serde_json::json!({"several":{"picks":picks,"text":text}})).unwrap()
    };
    let one = form(false, "draft");
    let multi = form(true, "draft");
    let no_text = form(true, "none");
    assert!(one.accepts(&Value::Choice(1)) && one.accepts(&Value::ReadDraft));
    assert!(!multi.accepts(&Value::Choice(1)));
    assert!(multi.accepts(&Value::ReadDraft));
    let checked = checks(vec![0, 1], Some("Watch"));
    assert!(multi.accepts(&checked));
    assert!(!one.accepts(&checked) && !no_text.accepts(&checked));
    assert!(!no_text.accepts(&Value::ReadDraft));
    assert!(no_text.accepts(&checks(vec![1], None)));
    for invalid in [
        checks(vec![], None),
        checks(vec![2], None),
        checks(vec![1, 0], None),
        checks(vec![1, 1], Some("Watch")),
        checks(vec![0], Some(" ")),
        checks(vec![0], Some("a\u{1b}b")),
    ] {
        assert!(!multi.accepts(&invalid));
    }
}
