// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The model that an Antigravity conversation last ran with.
//!
//! Antigravity has one choice of a model for all its sessions, and `/model` in any of them
//! changes it. A client that opens a conversation again runs that choice. The conversation's own
//! record names the model of each answer, in the word that `--model` takes.

use crate::claude_running::Running;
use crate::completed_turn::agy_step_text;
use crate::interrupted::CONTINUE_PROMPT;
use serde_json::Value;
use vapor_proto::home::Effort;

/// Takes one line of a record into account.
pub fn note(running: &mut Running, line: &str) {
    let kinds = ["\"USER_INPUT\"", "\"PLANNER_RESPONSE\""];
    if !kinds.iter().any(|kind| line.contains(kind)) {
        return;
    }
    let Ok(row) = serde_json::from_str::<Value>(line) else {
        return;
    };
    if row["type"] == "USER_INPUT" {
        running.aside.vapor_asked = agy_step_text(&row) == Some(CONTINUE_PROMPT);
    }
    if row["type"] != "PLANNER_RESPONSE" || row["source"] != "MODEL" {
        return;
    }
    // Both end up on a command line.
    let Some(model) = row["model"]
        .as_str()
        .filter(|id| crate::trail::model_id(id))
    else {
        return;
    };
    // At Gemini's limit, Vapor has an Opus answer its own words. That holds for one turn, and
    // the record doesn't say so.
    if running.aside.vapor_asked && model.starts_with("claude-opus-") {
        return;
    }
    // Each level is a model of its own here.
    let end = model.rsplit('-').next();
    let level = Effort::ALL
        .into_iter()
        .find(|level| level.is_step() && Some(level.name()) == end);
    running.model = Some(model.to_owned());
    running.effort = Some(level.map_or("auto", Effort::name).to_owned());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As version 1.6.3 writes them.
    fn asked(words: &str) -> String {
        let content = format!(
            "<USER_REQUEST>\n{words}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-12-23T12:00:00Z.\n</ADDITIONAL_METADATA>"
        );
        serde_json::json!({"step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT",
            "status": "DONE", "created_at": "2026-12-23T12:00:00Z", "content": content})
        .to_string()
    }

    fn answered(model: &str) -> String {
        serde_json::json!({"step_index": 1, "source": "MODEL", "type": "PLANNER_RESPONSE",
            "status": "DONE", "created_at": "2026-12-23T12:00:05Z", "model": model,
            "input_tokens": 100, "content": "Done."})
        .to_string()
    }

    fn says(lines: &[String]) -> String {
        let mut running = Running::default();
        lines.iter().for_each(|line| note(&mut running, line));
        let word = |word: Option<String>| word.unwrap_or_else(|| "?".into());
        format!("{} {}", word(running.model), word(running.effort))
    }

    #[test]
    fn the_last_answer_names_the_model_and_its_level() {
        let lines = [
            asked("Export it."),
            answered("gemini-4-neon-high"),
            asked("Go on."),
            answered("gemini-4-hydrogen-tiered-xhigh"),
            r#"{"type":"GENERIC","source":"MODEL","model":"claude-opus-5-5-high"}"#.into(),
            r#"{"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":"Done."}"#
                .into(),
            r#"{"type":"PLANNER_RESPONSE","source":"MODEL","model":"claude-opus"#.into(),
        ];
        assert_eq!(says(&lines), "gemini-4-hydrogen-tiered-xhigh xhigh");
        assert_eq!(says(&lines[..3]), "gemini-4-neon-high high");
        assert_eq!(says(&lines[..1]), "? ?");
        assert_eq!(says(&[answered("gemini-5-ultra")]), "gemini-5-ultra auto");
        for name in ["Gemini 4 Neon (High)", "--bad", ""] {
            assert_eq!(says(&[answered(name)]), "? ?", "{name:?}");
        }
    }

    /// The client leaves `/model ID` out of the record when words for one turn stand behind it.
    #[test]
    fn the_turn_that_vapor_runs_once_on_opus_is_nobodys_choice() {
        let (gemini, opus) = ("gemini-4-neon-high", "claude-opus-5-5-high");
        let mut lines = vec![
            asked("Export it."),
            answered(gemini),
            asked(CONTINUE_PROMPT),
            answered(opus),
            answered(opus),
        ];
        assert_eq!(says(&lines), format!("{gemini} high"));
        assert_eq!(says(&lines[2..]), "? ?", "nothing before it");
        lines.extend([asked("Use this one."), answered(opus)]);
        assert_eq!(says(&lines), format!("{opus} high"));
        // After a dropped connection, the same words go to the model of the session.
        lines.extend([asked(CONTINUE_PROMPT), answered(gemini)]);
        assert_eq!(says(&lines), format!("{gemini} high"));
    }
}
