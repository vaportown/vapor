// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What Vapor keeps of an Antigravity conversation.
//!
//! As with Claude, a long turn can push its request out of any window at the end of the file.
//! [`Steps`] keeps requests, answers, and errors as the client wrote them. Of the work between
//! them it keeps the first and the newest step of each kind, without what they say, and which
//! tasks and agents go on beside it.

use std::collections::VecDeque;

use serde_json::{Value, json};

use super::antigravity::{Beside, agy_content_truncated, agy_has_tool_calls, agy_step_text};
use super::follow::KeptRows;
use crate::interrupted::record_ms;

/// How many bytes of the earlier exchanges stay. A review sees a few of them, and a retry
/// counts the failures of the last hours.
const MAX_EARLIER: usize = 256 * 1024;

/// More failures in one exchange than any policy retries.
const MAX_FAILURES: usize = 64;

/// The state of a conversation after the steps read so far.
#[derive(Default)]
pub(super) struct Steps {
    earlier: VecDeque<String>,
    /// The size of `earlier`.
    bytes: usize,
    /// The current exchange, from its request on.
    current: Vec<Step>,
}

struct Step {
    kind: String,
    number: Option<u64>,
    line: String,
}

impl KeptRows for Steps {
    fn push(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        let row = serde_json::from_str::<Value>(line).unwrap_or_default();
        let mut step = Step::slim(&row);
        let whole = match row["type"].as_str() {
            Some("USER_INPUT") => {
                self.end_exchange();
                true
            }
            Some("ERROR_MESSAGE") => true,
            Some("PLANNER_RESPONSE") => !agy_has_tool_calls(&row),
            _ => false,
        };
        if whole {
            line.clone_into(&mut step.line);
        }
        let failed = row["type"] == "ERROR_MESSAGE";
        self.make_room(&step, if failed { MAX_FAILURES } else { 2 });
        self.current.push(step);
    }

    fn text(&self) -> String {
        let current = self.current.iter().map(|step| &step.line);
        (self.earlier.iter().chain(current))
            .flat_map(|line| [line.as_str(), "\n"])
            .collect()
    }
}

impl Steps {
    fn end_exchange(&mut self) {
        for step in self.current.drain(..) {
            self.bytes += step.line.len();
            self.earlier.push_back(step.line);
        }
        while self.bytes > MAX_EARLIER
            && let Some(line) = self.earlier.pop_front()
        {
            self.bytes -= line.len();
        }
    }

    /// Lets go of a step like `step` if there are as many as `most`. The first one stays, and
    /// so does one with a higher number: it shows that the client wrote an old step again. One
    /// with the number of the request shows that the request was taken back.
    fn make_room(&mut self, step: &Step, most: usize) {
        let request = self.current.first().and_then(|step| step.number);
        let alike: Vec<usize> = (0..self.current.len())
            .filter(|at| self.current[*at].kind == step.kind)
            .collect();
        let older = |at: &usize| {
            let number = self.current[*at].number;
            number.is_none() || (number < step.number && number != request)
        };
        if alike.len() >= most
            && let Some(at) = alike.into_iter().skip(1).find(older)
        {
            self.current.remove(at);
        }
    }
}

impl Step {
    /// A step without what it says, except for the work beside the agent that it names. Its
    /// kind is everything that a reader asks about, apart from its place and time.
    fn slim(row: &Value) -> Self {
        if !row.is_object() {
            // A reader has to see that a step is damaged. It can have been a question.
            return Self {
                kind: String::new(),
                number: None,
                line: "{".into(),
            };
        }
        let calls = agy_has_tool_calls(row);
        let beside = Beside::of(row);
        let text = agy_step_text(row).map(|_| "...");
        let mut slim = json!({
            "type": row["type"],
            "source": row["source"],
            "status": row["status"],
            "error": !row["error"].is_null(),
            "tool_calls": if calls { json!([{}]) } else { Value::Null },
            "content": beside.as_ref().map(|beside| beside.id).or(text),
            "truncated_fields": agy_content_truncated(row).then_some(["content"]),
        });
        let kind = format!("{slim}{}", record_ms(&row["created_at"]).is_some());
        for key in ["error", "step_index", "created_at"] {
            slim[key] = row[key].clone();
        }
        if let Some(beside) = beside {
            slim["content"] = beside.head.into();
        }
        Self {
            kind,
            number: row["step_index"].as_u64(),
            line: slim.to_string(),
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::completed_turn::antigravity_completed_turn;
    use crate::completed_turn::antigravity_rows::{framed, shortened};
    use crate::interrupted::{
        CONTINUE_PROMPT, agy_asked, antigravity_turn_failure, handoff_progress,
    };
    use proptest::prelude::*;
    use proptest::sample::{Index, select};
    use vapor_proto::ProviderKind;

    pub(in crate::completed_turn) fn kept(text: &str) -> String {
        let mut steps = Steps::default();
        text.lines().for_each(|line| steps.push(line));
        steps.text()
    }

    fn step(kind: &str, content: impl Into<Value>) -> Value {
        let source = match kind {
            "USER_INPUT" => "USER_EXPLICIT",
            "SYSTEM_MESSAGE" | "CHECKPOINT" | "ERROR_MESSAGE" => "SYSTEM",
            _ => "MODEL",
        };
        json!({"type": kind, "source": source, "status": "DONE", "content": content.into()})
    }

    /// The steps with their numbers and times, as the client writes them.
    fn written(steps: &[Value]) -> String {
        (steps.iter().enumerate())
            .map(|(at, step)| {
                let mut step = step.clone();
                if step.is_object() {
                    step["step_index"] = at.into();
                    step["created_at"] = stamp(at);
                }
                row(&step)
            })
            .collect()
    }

    fn stamp(second: usize) -> Value {
        format!("2026-12-13T01:{:02}:{:02}Z", second / 60, second % 60).into()
    }

    fn row(step: &Value) -> String {
        if step.is_object() {
            format!("{}\n", framed(step))
        } else {
            "{\"type\":\n".into()
        }
    }

    /// The client's words when a task in the background or another agent starts, and its news.
    pub(in crate::completed_turn) fn beside(kind: &str, id: &str) -> String {
        match kind {
            "RUNNING" => format!(
                "Created At: now\nTool is running as a background task with task id: {id}\nTask: a sender=b"
            ),
            "DONE" => format!(
                "Created At: now\nCompleted At: now\nCreated the following subagent:\n{{\n  \"conversationId\":  \"{id}\"\n}}"
            ),
            _ => format!(
                "Not sent by the person.\n[Message] timestamp=now sender={id} priority=high content=\"{id}\" ended, sender=other"
            ),
        }
    }

    /// Any step that the client writes, or a damaged one.
    fn any_step() -> impl Strategy<Value = Value> {
        let kinds = select(vec![
            "USER_INPUT",
            "GENERIC",
            "GENERIC",
            "PLANNER_RESPONSE",
            "PLANNER_RESPONSE",
            "PLANNER_RESPONSE",
            "SYSTEM_MESSAGE",
            "CHECKPOINT",
            "ERROR_MESSAGE",
            "SOMETHING_NEW",
        ]);
        let statuses = select(vec!["DONE", "DONE", "DONE", "RUNNING", "CANCELED", "ERROR"]);
        let errors = select(vec![
            "quota exceeded",
            "The stream was interrupted.",
            "UNAVAILABLE (code 503): try later",
            "Something new",
        ]);
        let words = prop::option::of("[a-c]{1,2}");
        let ids = prop::option::of(select(vec!["one", "two"]));
        let whole = (kinds, statuses, errors, words, any::<bool>(), ids).prop_map(
            |(kind, status, error, words, calls, id)| {
                let mut step = step(kind, words);
                match kind {
                    "ERROR_MESSAGE" => step["error"] = error.into(),
                    "GENERIC" => {
                        step["status"] = status.into();
                        if let Some(id) = id {
                            step["content"] = beside(status, id).into();
                        }
                    }
                    "SYSTEM_MESSAGE" if id.is_some() => {
                        step["content"] = beside(kind, id.unwrap_or_default()).into();
                    }
                    "PLANNER_RESPONSE" if calls => step["tool_calls"] = json!([{"name": "edit"}]),
                    "PLANNER_RESPONSE" => step["status"] = status.into(),
                    "USER_INPUT" if calls => step["content"] = CONTINUE_PROMPT.into(),
                    _ => {}
                }
                step
            },
        );
        prop_oneof![30 => whole, 1 => Just(Value::Null)]
    }

    /// What the client's two files say about one conversation: the short one, in which some
    /// texts are cut, and the full one. The person can take the conversation back to an
    /// earlier step, and the client can write an old step again. Most end with an answer,
    /// because the readers have little to say about the others.
    pub(in crate::completed_turn) fn any_files() -> impl Strategy<Value = (String, String)> {
        let steps = prop::collection::vec((any_step(), any::<bool>()), 1..40);
        let answer = Just((step("PLANNER_RESPONSE", "Done."), false));
        let answer = prop::option::weighted(0.8, answer);
        let change = prop::option::of((any::<bool>(), any::<Index>(), any::<Index>()));
        (steps, answer, change).prop_map(|(mut steps, answer, change)| {
            steps.extend(answer);
            let mut back = 0;
            let mut rows: Vec<(Value, bool)> = Vec::new();
            for (at, (mut step, cut)) in steps.into_iter().enumerate() {
                if let Some((again, place, first)) = &change
                    && at > 0
                    && place.index(40) == at
                {
                    let first = first.index(at);
                    if *again {
                        rows.push(rows[first].clone());
                    } else {
                        back = at - first;
                    }
                }
                if step.is_object() {
                    step["step_index"] = (at - back).into();
                    step["created_at"] = stamp(at);
                }
                rows.push((step, cut));
            }
            let short = |(step, cut): &(Value, bool)| match agy_step_text(step).filter(|_| *cut) {
                Some(text) => row(&shortened(step, &text[1..])),
                None => row(step),
            };
            let full = rows.iter().map(|(step, _)| row(step)).collect();
            (rows.iter().map(short).collect(), full)
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(if vapor_proto::off("many") { 20_000 } else { 128 }))]

        #[test]
        fn the_kept_steps_tell_every_reader_what_the_whole_files_tell(
            (short, full) in any_files(),
            prompt in "[a-c]{1,2}",
        ) {
            let turn = |short: &str, full: Option<&str>| antigravity_completed_turn(short, full)
                .map(|turn| (
                    turn.id,
                    turn.earlier_requests,
                    turn.user_prompt,
                    turn.assistant_response,
                    turn.has_active_background,
                ));
            prop_assert_eq!(turn(&kept(&short), None), turn(&short, None));
            prop_assert_eq!(
                turn(&kept(&short), Some(&kept(&full))),
                turn(&short, Some(&full))
            );
            for text in [&short, &full] {
                let kept = kept(text);
                prop_assert_eq!(antigravity_turn_failure(&kept), antigravity_turn_failure(text));
                let progress = |text: &str|
                    handoff_progress(ProviderKind::Antigravity, text, &prompt, 0);
                prop_assert_eq!(progress(&kept), progress(text));
                let asked = |text: &str| {
                    let steps = text.lines().filter_map(|line| serde_json::from_str(line).ok());
                    let history = agy_asked(&steps.collect::<Vec<Value>>(), 20);
                    (history.last_request(), history.finish())
                };
                prop_assert_eq!(asked(&kept), asked(text));
            }
        }
    }

    #[test]
    fn a_turn_of_any_length_keeps_its_request_and_little_else() {
        let mut steps = vec![step("USER_INPUT", "Build it.")];
        for _ in 0..500 {
            let mut call = step("PLANNER_RESPONSE", "Next.");
            call["tool_calls"] = json!([{"name": "edit", "arguments": "x".repeat(4_000)}]);
            steps.push(call);
            steps.push(step("GENERIC", "x".repeat(8_000)));
            steps.push(step("SYSTEM_MESSAGE", "x".repeat(100)));
        }
        steps.push(step("PLANNER_RESPONSE", "Built."));
        let text = written(&steps);
        let kept = kept(&text);
        assert!(text.len() > 5_000_000, "{}", text.len());
        assert!(kept.len() < 3_000, "{}", kept.len());
        let turn = antigravity_completed_turn(&kept, None).unwrap();
        assert_eq!(turn.user_prompt.as_deref(), Some("Build it."));
        assert_eq!(turn.assistant_response, "Built.");
    }

    #[test]
    fn a_conversation_of_any_length_keeps_its_newest_exchanges() {
        let mut steps = Vec::new();
        for turn in 0..1_000 {
            steps.push(step("USER_INPUT", format!("Request {turn}.")));
            steps.push(step("PLANNER_RESPONSE", "x".repeat(2_000)));
        }
        let text = written(&steps);
        let kept = kept(&text);
        assert!(kept.len() < MAX_EARLIER + 10_000, "{}", kept.len());
        let turn = antigravity_completed_turn(&kept, None).unwrap();
        assert_eq!(turn.user_prompt.as_deref(), Some("Request 999."));
        assert_eq!(turn.recent_turns.len(), 4);
    }

    #[test]
    fn a_request_that_was_taken_back_stays_so_after_any_amount_of_work() {
        // The client goes on from an earlier step, and its work passes the request's number.
        let mut steps = vec![(2, step("USER_INPUT", "Build it."))];
        steps.extend((1..9).map(|number| (number, step("GENERIC", "Edited."))));
        steps.push((9, step("PLANNER_RESPONSE", "Built.")));
        let numbered = |(at, (number, mut step)): (usize, (u64, Value))| {
            step["step_index"] = number.into();
            step["created_at"] = stamp(at);
            row(&step)
        };
        let text: String = steps.into_iter().enumerate().map(numbered).collect();
        for text in [kept(&text), text] {
            assert!(antigravity_completed_turn(&text, Some(&text)).is_none());
        }
    }

    #[test]
    fn a_damaged_step_stays_one_until_the_next_request() {
        let exchange = [
            step("USER_INPUT", "Build it."),
            step("PLANNER_RESPONSE", "Built."),
        ];
        let damaged = [exchange[0].clone(), Value::Null, exchange[1].clone()];
        assert!(antigravity_completed_turn(&kept(&written(&damaged)), None).is_none());
        let next = [&damaged[..], &exchange[..]].concat();
        assert!(antigravity_completed_turn(&kept(&written(&next)), None).is_some());
    }
}
