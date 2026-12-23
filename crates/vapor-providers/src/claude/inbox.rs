// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What came in for Claude Code while its agent worked, and who sent it.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{HELD_ROW, extract_text_content, has_result, main_record};

/// Vapor types a message that waited into the next client. Typed text counts as the person's,
/// so these words stand before a message that they did not write.
pub const WAITED: &str = "Vapor: this waited in the previous client. The person did not write it.";

/// A message that the agent has not worked on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    pub text: String,
    /// The person typed it, or Vapor did. A job or another agent sent the others.
    pub typed: bool,
    /// The client gave it to the agent. Until then it waits in the client's queue.
    #[serde(skip)]
    given: bool,
}

/// The messages that nobody answered, oldest first.
#[derive(Default)]
pub(crate) struct Inbox(Vec<Waiting>);

impl Inbox {
    /// Takes in the next row. Where the agent speaks in it, this returns what the agent was
    /// given before. Results that were still in the queue have reached it too, without a row
    /// that says so. What a person typed has not: it stays until a row takes it out.
    pub fn observe(&mut self, row: &Value) -> Vec<String> {
        let text = [
            &row["message"]["content"],
            &row["attachment"]["prompt"],
            &row["content"],
        ]
        .into_iter()
        .find_map(extract_text_content)
        .unwrap_or_default();
        let arrived = arrived(row).is_some();
        match (row["type"].as_str(), row["operation"].as_str()) {
            (Some(HELD_ROW), _) => {
                self.0 = Deserialize::deserialize(&row["waiting"]).unwrap_or_default();
            }
            // The client writes a refusal itself. The agent did nothing yet.
            (Some("assistant"), _)
                if main_record(row)
                    && row["isApiErrorMessage"] != true
                    && row["message"]["model"] != "<synthetic>" =>
            {
                let (seen, waiting): (Vec<_>, _) = std::mem::take(&mut self.0)
                    .into_iter()
                    .partition(|message| message.given || !message.typed);
                self.0 = waiting;
                return (seen.into_iter().filter(|message| message.given))
                    .map(|message| message.text)
                    .collect();
            }
            (Some("queue-operation"), Some("enqueue"))
                if !text.is_empty() && !is_bare_command(&text) =>
            {
                let typed = !from_elsewhere(&text);
                self.0.push(Waiting {
                    text,
                    typed,
                    given: false,
                });
            }
            (Some("queue-operation"), Some("remove")) => self.take_out(|waiting| waiting == text),
            (Some("queue-operation"), Some("popAll")) => self.0.retain(|message| message.given),
            (Some("user" | "attachment" | "system"), _) if arrived || main_record(row) => {
                // The queue holds an agent's words in an envelope of its own, and the client
                // records a command that was typed with its name and its arguments apart.
                let body = [&row["origin"], &row["attachment"]["origin"]]
                    .into_iter()
                    .find_map(|origin| origin["body"].as_str())
                    .map(str::trim)
                    .filter(|body| arrived && !body.is_empty());
                let command = (text.strip_prefix("<command-"))
                    .and_then(|rest| rest.split_once("name>/"))
                    .and_then(|(_, rest)| rest.split_once('<'))
                    .map(|(name, _)| format!("/{name} "));
                let typed = text.strip_prefix(WAITED).unwrap_or(&text);
                self.take_out(|waiting| {
                    same_words(waiting, typed)
                        || body.is_some_and(|body| waiting.contains(body))
                        || (command.as_ref()).is_some_and(|name| waiting.starts_with(name))
                });
                if arrived {
                    self.0.push(Waiting {
                        text,
                        typed: false,
                        given: true,
                    });
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn take_out(&mut self, is_it: impl Fn(&str) -> bool) {
        let mut waiting = self.0.iter();
        if let Some(at) = waiting.position(|message| !message.given && is_it(&message.text)) {
            self.0.remove(at);
        }
    }

    /// What the client has not given to the agent.
    pub fn waiting(&self) -> Vec<&Waiting> {
        self.0.iter().filter(|message| !message.given).collect()
    }

    pub fn unanswered(self) -> Vec<Waiting> {
        self.0
    }

    /// What waits in the end, where `before` waited until more `rows` came in. The next client
    /// opened a copy of the conversation. A message that its agent was given in a row that is
    /// in the copy too is known there.
    pub fn after(before: &[Waiting], rows: &str, copy: &str) -> Vec<Waiting> {
        let mut inbox = Self(before.to_vec());
        for line in rows.lines() {
            if let Ok(row) = serde_json::from_str(line) {
                inbox.observe(&row);
            }
            if copy.lines().any(|copied| copied == line) {
                inbox.0.retain(|message| !message.given);
            }
        }
        inbox.0
    }

    /// The messages that wait after `rows`, from the note that the follower ends them with.
    pub fn held(rows: &str) -> Vec<Waiting> {
        let mut inbox = Self::default();
        let last = rows.lines().next_back().unwrap_or_default();
        if let Ok(note) = serde_json::from_str(last) {
            inbox.observe(&note);
        }
        inbox.0
    }
}

/// Vapor types a message of several lines as one line.
fn same_words(one: &str, other: &str) -> bool {
    one.split_whitespace().eq(other.split_whitespace())
}

/// A command alone, such as `/usage`, asks the agent for nothing. Typed again, it would open a
/// dialog over the work.
fn is_bare_command(text: &str) -> bool {
    text.starts_with('/') && !text.contains(char::is_whitespace)
}

const JOB_NOTICE: &str = "<task-notification>";

/// Whether a message in the client's queue is from a background job or another agent.
fn from_elsewhere(text: &str) -> bool {
    [
        JOB_NOTICE,
        "<cross-session-message",
        "<agent-message",
        "<teammate-message",
        "Another Claude session",
    ]
    .iter()
    .any(|start| text.starts_with(start))
}

/// A message that neither the person nor Vapor wrote: the end of a background job, the words
/// of another agent, or a prompt that was scheduled. The agent works on it all the same.
pub(crate) fn arrived(row: &Value) -> Option<String> {
    let queued = &row["attachment"];
    let (origin, content) = match row["type"].as_str()? {
        "user" if row["isCompactSummary"] != true => (&row["origin"], &row["message"]["content"]),
        "attachment" if queued["type"] == "queued_command" => {
            (&queued["origin"], &queued["prompt"])
        }
        _ => return None,
    };
    if row["isSidechain"] == true || !row["agentId"].is_null() || has_result(content) {
        return None;
    }
    let text = extract_text_content(content)?;
    (matches!(origin["kind"].as_str(), Some("peer" | "task-notification"))
        || !row["scheduledTaskId"].is_null()
        || text.starts_with(JOB_NOTICE))
    .then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn queue(operation: &str, text: &str) -> Value {
        json!({"type": "queue-operation", "operation": operation, "content": text})
    }

    fn user(text: &str) -> Value {
        json!({"type": "user", "message": {"role": "user", "content": text}})
    }

    /// What waits after these rows. The typed messages begin with `>`.
    fn waiting(rows: &[Value]) -> Vec<String> {
        let mut inbox = Inbox::default();
        for row in rows {
            inbox.observe(row);
        }
        (inbox.waiting().iter())
            .map(|message| format!("{}{}", if message.typed { ">" } else { "" }, message.text))
            .collect()
    }

    #[test]
    fn typed_words_wait_until_the_client_hands_them_over_or_the_person_takes_them_back() {
        let agent = "<agent-message>Rename the crate.</agent-message>";
        let mut rows = vec![
            queue("enqueue", "Add a note."),
            queue("enqueue", JOB_NOTICE),
            queue("enqueue", agent),
        ];
        assert_eq!(waiting(&rows), [">Add a note.", JOB_NOTICE, agent]);
        rows.push(json!({"type": "assistant", "isApiErrorMessage": true}));
        assert_eq!(waiting(&rows).len(), 3);
        // The agent has seen what jobs and other agents sent. Typed words have a row of their own.
        rows.push(json!({"type": "assistant", "message": {"role": "assistant"}}));
        assert_eq!(waiting(&rows), [">Add a note."]);
        for taken in [
            queue("remove", "Add a note."),
            queue("popAll", ""),
            user("Add a note."),
            json!({"type": "attachment", "attachment": {"type": "queued_command",
                "commandMode": "prompt", "prompt": "Add a note."}}),
        ] {
            let rows = [&rows[..], &[taken]].concat();
            assert_eq!(waiting(&rows), [""; 0], "{rows:?}");
        }
        rows.push(queue("dequeue", ""));
        rows.push(user("Something else."));
        assert_eq!(waiting(&rows), [">Add a note."]);
    }

    /// The next client has a message once, whether it waited before the move, came with the
    /// copy of the conversation, or came after it.
    #[test]
    fn a_message_that_came_during_a_move_is_missing_only_where_the_copy_lacks_it() {
        let given = |text: &str| {
            json!({"type": "user", "origin": {"kind": "peer"},
                "message": {"role": "user", "content": text}})
        };
        let [first, second] = ["<agent-message>One.", "<agent-message>Two."];
        let waits = |text: &str| Waiting {
            text: text.into(),
            typed: false,
            given: false,
        };
        let refused = json!({"type": "assistant", "isApiErrorMessage": true});
        let text =
            |rows: &[Value]| -> String { rows.iter().map(|row| format!("{row}\n")).collect() };
        let rows = [
            queue("enqueue", second),
            given(first),
            given(second),
            refused,
        ];
        // The next client adds rows of its own to its copy.
        let own = json!({"type": "mode", "mode": "normal"});
        let left = |copied: usize| -> Vec<String> {
            let copy = text(&rows[..copied]) + &text(std::slice::from_ref(&own));
            (Inbox::after(&[waits(first)], &text(&rows), &copy).into_iter())
                .map(|message| message.text)
                .collect()
        };
        assert_eq!(left(0), [first, second]);
        assert_eq!(left(1), [first, second]);
        assert_eq!(left(2), [second]);
        assert_eq!(left(3), [""; 0]);
        // In the queue it never reaches the next client by itself, however old it is.
        let queued = text(&rows[..1]);
        for copy in ["", &queued] {
            let left = Inbox::after(&[waits(first)], &queued, copy);
            assert_eq!(left, [waits(first), waits(second)]);
        }
    }

    #[test]
    fn a_message_that_vapor_typed_into_the_next_client_waits_no_more() {
        let agent = "<agent-message>\nRename the crate.\n</agent-message>";
        let mut rows = vec![
            queue(
                "enqueue",
                "Two things:\n\n\t- add a note\n\t- run the tests",
            ),
            queue("enqueue", agent),
        ];
        assert_eq!(waiting(&rows).len(), 2);
        rows.push(user("Two things: - add a note - run the tests"));
        assert_eq!(waiting(&rows), [agent]);
        let line = agent.replace('\n', " ");
        rows.push(user(&format!("{WAITED} {line}")));
        assert_eq!(waiting(&rows), [""; 0]);
    }

    #[test]
    fn a_command_is_not_typed_again_after_the_client_ran_it() {
        assert_eq!(waiting(&[queue("enqueue", "/usage")]), [""; 0]);
        for (typed, name, args) in [
            ("/review 12", "review", "12"),
            ("/model opus", "model", "opus"),
        ] {
            let waits = queue("enqueue", typed);
            assert_eq!(waiting(std::slice::from_ref(&waits)), [format!(">{typed}")]);
            let name = format!("<command-name>/{name}</command-name>");
            let args = format!("<command-args>{args}</command-args>");
            for ran in [
                user(&format!(
                    "<command-message>x</command-message>\n{name}\n{args}"
                )),
                user(&format!("{name}\n{args}")),
                json!({"type": "system", "subtype": "local_command", "content": name}),
            ] {
                assert_eq!(waiting(&[waits.clone(), ran]), [""; 0], "{typed}");
            }
        }
    }
}
