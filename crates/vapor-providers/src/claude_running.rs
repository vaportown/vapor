// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The model, effort, and ultracode setting a Claude Code conversation last ran with.
//!
//! A person changes these inside a session with `/model`, `/effort`, and
//! `/effort ultracode`, or with the effort picker. Claude Code keeps the effort and
//! ultracode choices in the running client, so a client started again for the same conversation falls back to its
//! profile's defaults, and a client started under another profile falls back to that
//! profile's model. The transcript is the one record of those choices that outlives the
//! client. A caller that moves or resumes a session reads them here and gives them to
//! the client it starts.

use crate::trail;
use serde::Deserialize;
use serde_json::Value;
use std::fs;
use std::io::{self, BufRead, BufReader};
use std::path::Path;

/// What the transcript says a conversation last ran with.
///
/// `None` means the transcript does not say. A conversation that began as the
/// continuation of another one says nothing about ultracode until the person sets it
/// again, so a caller keeps the value it started that client with.
///
/// `model` passes [`trail::model_id`] and `effort` is a short lowercase word, so both are
/// safe to pass as option values on a command line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Running {
    /// The model id of the last reply in the main thread, such as `claude-opus-5-6`.
    pub model: Option<String>,
    /// The effort of that reply, or the effort a later `/effort` command set.
    pub effort: Option<String>,
    /// Whether ultracode was last turned on: by the record Claude Code writes when a turn
    /// starts with it or it ends, or by a later command's output.
    pub ultracode: Option<bool>,
}

/// The longest transcript line that is parsed. A reply or a command's output is far
/// smaller, and a longer line is a pasted file or an image.
const LONGEST_LINE: usize = 8 * 1024 * 1024;

const OUTPUT: &str = "<local-command-stdout>";
/// Claude Code writes an attachment row of type `ultra_effort_enter` when a turn starts
/// with ultracode on, and one of type `ultra_effort_exit` when ultracode ends.
const ULTRACODE_ROW: &str = "\"ultra_effort_";
const EFFORT_SET: &str = "Set effort level to ";

#[derive(Deserialize)]
struct Row {
    #[serde(default, rename = "type")]
    kind: Value,
    #[serde(default, rename = "isSidechain")]
    sidechain: Value,
    #[serde(default, rename = "agentId")]
    agent: Value,
    #[serde(default, rename = "isApiErrorMessage")]
    api_error: Value,
    #[serde(default)]
    effort: Value,
    #[serde(default)]
    message: Option<Message>,
    #[serde(default)]
    attachment: Option<Attachment>,
}

#[derive(Deserialize)]
struct Attachment {
    #[serde(default, rename = "type")]
    kind: Value,
}

#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    model: Value,
    #[serde(default)]
    content: Value,
}

fn effort_word(text: &str) -> bool {
    (1..=16).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_lowercase())
}

/// The last statement about ultracode in a command's output, if it makes one.
///
/// Claude Code writes `Ultracode on (this session only): ...`, `Ultracode off. Effort
/// stays max`, and appends `· Ultracode on` or `· Ultracode off for this model` to the
/// output of `/effort` and `/model`.
fn ultracode_said(output: &str) -> Option<bool> {
    let said = |words: &str| {
        output.rmatch_indices(words).map(|(at, _)| at).find(|at| {
            !output[at + words.len()..].starts_with(|next: char| next.is_ascii_alphanumeric())
        })
    };
    match (said("Ultracode on"), said("Ultracode off")) {
        (Some(on), Some(off)) => Some(on > off),
        (Some(_), None) => Some(true),
        (None, Some(_)) => Some(false),
        (None, None) => None,
    }
}

impl Running {
    /// Takes one transcript line into account. A later line replaces what an earlier one
    /// said. A line that is not a whole JSON row, or says nothing about these settings,
    /// changes nothing.
    pub fn note(&mut self, line: &str) {
        if line.len() > LONGEST_LINE {
            return;
        }
        let reply = line.contains("\"assistant\"");
        let output = line.contains(OUTPUT);
        if !reply && !output && !line.contains(ULTRACODE_ROW) {
            return;
        }
        let Ok(row) = serde_json::from_str::<Row>(line) else {
            return;
        };
        // Rows written by a subagent report the subagent's model, not the session's.
        if row.sidechain == true || !row.agent.is_null() {
            return;
        }
        if row.kind == "attachment" {
            match row.attachment.as_ref().and_then(|a| a.kind.as_str()) {
                Some("ultra_effort_enter") => self.ultracode = Some(true),
                Some("ultra_effort_exit") => self.ultracode = Some(false),
                _ => {}
            }
            return;
        }
        let Some(message) = row.message else {
            return;
        };
        if row.kind == "assistant" {
            if row.api_error == true {
                return;
            }
            // A reply Claude Code wrote itself names the model `<synthetic>`.
            let Some(model) = message.model.as_str().filter(|id| trail::model_id(id)) else {
                return;
            };
            self.model = Some(model.to_owned());
            if let Some(effort) = row.effort.as_str().filter(|word| effort_word(word)) {
                self.effort = Some(effort.to_owned());
            }
        } else if row.kind == "user" {
            let Some(text) = message
                .content
                .as_str()
                .and_then(|text| text.trim_start().strip_prefix(OUTPUT))
            else {
                return;
            };
            if let Some(effort) = text
                .split_once(EFFORT_SET)
                .and_then(|(_, rest)| rest.split([' ', ':', '(', '<', '.']).next())
                .filter(|word| effort_word(word))
            {
                self.effort = Some(effort.to_owned());
            }
            if let Some(on) = ultracode_said(text) {
                self.ultracode = Some(on);
            }
        }
    }
}

/// Reads what the conversation in `transcript` last ran with.
///
/// The whole file is read once, a line at a time, because a statement about ultracode
/// can sit anywhere in it. Only lines that could be a reply or a command's output are
/// parsed. Only a regular file is read, and a link is not followed. A last line that is
/// still being written is skipped.
pub fn running(transcript: &Path) -> io::Result<Running> {
    if !fs::symlink_metadata(transcript)?.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "transcript is not a regular file",
        ));
    }
    let mut file = BufReader::with_capacity(1024 * 1024, fs::File::open(transcript)?);
    let mut running = Running::default();
    let mut line = Vec::new();
    loop {
        line.clear();
        // Read at most one byte past the longest parsed line, then skip the rest of it.
        let limit = LONGEST_LINE as u64 + 1;
        let read = io::Read::take(&mut file, limit).read_until(b'\n', &mut line)?;
        if read == 0 {
            return Ok(running);
        }
        if line.last() != Some(&b'\n') {
            if read as u64 == limit {
                file.skip_until(b'\n')?;
            }
            continue;
        }
        if let Ok(text) = std::str::from_utf8(&line) {
            running.note(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_file(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "vapor-claude-running-test-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir.join("transcript.jsonl")
    }

    fn reply(model: &str, effort: Option<&str>) -> String {
        let mut row = serde_json::json!({
            "parentUuid": "p", "isSidechain": false, "type": "assistant", "sessionId": "s",
            "message": {"model": model, "role": "assistant",
                "content": [{"type": "text", "text": "Done."}]},
        });
        if let Some(effort) = effort {
            row["effort"] = effort.into();
            row["perTurnEffort"] = effort.into();
        }
        row.to_string()
    }

    fn output(text: &str) -> String {
        serde_json::json!({
            "parentUuid": "p", "isSidechain": false, "type": "user", "rowSource": "local",
            "sessionId": "s",
            "message": {"role": "user",
                "content": format!("<local-command-stdout>{text}</local-command-stdout>")},
        })
        .to_string()
    }

    fn read(lines: &[String]) -> Running {
        let mut running = Running::default();
        for line in lines {
            running.note(line);
        }
        running
    }

    const MAX: &str = "Set effort level to max (this session only): Maximum capability with \
        deepest reasoning. May use excessive tokens.";

    #[test]
    fn the_last_reply_in_the_main_thread_names_the_model_and_effort() {
        let said = read(&[
            reply("claude-fable-5-2", Some("high")),
            reply("claude-opus-5-6", Some("medium")),
            reply("claude-opus-5-6", Some("max")),
        ]);
        assert_eq!(said.model.as_deref(), Some("claude-opus-5-6"));
        assert_eq!(said.effort.as_deref(), Some("max"));
        assert_eq!(said.ultracode, None);
    }

    #[test]
    fn subagent_rows_synthetic_replies_and_api_errors_are_not_the_sessions_model() {
        let mut subagent: Value =
            serde_json::from_str(&reply("claude-haiku-5-5", Some("low"))).unwrap();
        subagent["isSidechain"] = true.into();
        let mut named: Value =
            serde_json::from_str(&reply("claude-haiku-5-5", Some("low"))).unwrap();
        named["agentId"] = "a1b2".into();
        let mut failed: Value =
            serde_json::from_str(&reply("claude-sonnet-5-6", Some("low"))).unwrap();
        failed["isApiErrorMessage"] = true.into();
        let said = read(&[
            reply("claude-opus-5-6", Some("max")),
            subagent.to_string(),
            named.to_string(),
            failed.to_string(),
            reply("<synthetic>", None),
        ]);
        assert_eq!(said.model.as_deref(), Some("claude-opus-5-6"));
        assert_eq!(said.effort.as_deref(), Some("max"));
    }

    #[test]
    fn an_effort_command_after_the_last_reply_sets_the_effort() {
        let said = read(&[reply("claude-opus-5-6", Some("medium")), output(MAX)]);
        assert_eq!(said.effort.as_deref(), Some("max"));
        // A reply after the command reports what the client used.
        let said = read(&[
            reply("claude-opus-5-6", Some("medium")),
            output("Set effort level to high (saved as your default for new sessions): More."),
            reply("claude-opus-5-6", Some("xhigh")),
        ]);
        assert_eq!(said.effort.as_deref(), Some("xhigh"));
    }

    #[test]
    fn a_reply_without_an_effort_keeps_the_effort_known_before_it() {
        let said = read(&[
            reply("claude-opus-5-6", Some("max")),
            reply("claude-opus-5-6", None),
        ]);
        assert_eq!(said.effort.as_deref(), Some("max"));
    }

    #[test]
    fn the_last_statement_about_ultracode_wins() {
        let on = "Ultracode on (this session only): dynamic workflows on every task. Effort \
            stays max.";
        assert_eq!(read(&[output(on)]).ultracode, Some(true));
        assert_eq!(
            read(&[output(on), output("Ultracode off. Effort stays max")]).ultracode,
            Some(false)
        );
        assert_eq!(
            read(&[output(&format!("{MAX} · Ultracode on"))]).ultracode,
            Some(true)
        );
        let switched = "Set model to `Sonnet 5.6` and saved as your default for new sessions \
            · Ultracode off for this model";
        assert_eq!(read(&[output(on), output(switched)]).ultracode, Some(false));
        // Output that says nothing about it leaves the earlier statement in place.
        assert_eq!(read(&[output(on), output(MAX)]).ultracode, Some(true));
        assert_eq!(
            read(&[output("Ultracode isn't available on Haiku 5.5")]).ultracode,
            None
        );
        assert_eq!(
            read(&[output("Ultracode only helps on long tasks")]).ultracode,
            None
        );
    }

    fn ultracode_row(kind: &str) -> String {
        serde_json::json!({
            "parentUuid": "p", "isSidechain": false, "type": "attachment", "sessionId": "s",
            "attachment": {"type": kind, "reminderType": "carried"},
        })
        .to_string()
    }

    #[test]
    fn the_record_of_a_turn_with_ultracode_and_of_its_end_is_read() {
        let enter = ultracode_row("ultra_effort_enter");
        let exit = ultracode_row("ultra_effort_exit");
        assert_eq!(read(std::slice::from_ref(&enter)).ultracode, Some(true));
        assert_eq!(read(&[enter.clone(), exit.clone()]).ultracode, Some(false));
        // A command typed after the record is the later word, and the other way round.
        assert_eq!(
            read(&[exit.clone(), output("Ultracode on (this session only): x")]).ultracode,
            Some(true)
        );
        assert_eq!(
            read(&[output("Ultracode on (this session only): x"), exit]).ultracode,
            Some(false)
        );
        // Other attachments, and a subagent's, say nothing.
        let mut subagent: Value = serde_json::from_str(&enter).unwrap();
        subagent["isSidechain"] = true.into();
        let other = serde_json::json!({
            "isSidechain": false, "type": "attachment",
            "attachment": {"type": "prompt_snapshot", "text": "\"ultra_effort_enter\""},
        });
        assert_eq!(
            read(&[
                subagent.to_string(),
                other.to_string(),
                reply("claude-opus-5-6", Some("max"))
            ])
            .ultracode,
            None
        );
    }

    #[test]
    fn text_that_quotes_a_command_is_not_a_command() {
        // A reply and a tool result that quote the words, and a prompt that is not
        // command output, change nothing.
        let quoting = serde_json::json!({
            "isSidechain": false, "type": "user",
            "message": {"role": "user", "content": [{"type": "tool_result",
                "content": "<local-command-stdout>Ultracode on</local-command-stdout>"}]},
        });
        let prompt = serde_json::json!({
            "isSidechain": false, "type": "user",
            "message": {"role": "user",
                "content": "Why did <local-command-stdout>Ultracode on show up?"},
        });
        let mut subagent: Value = serde_json::from_str(&output("Ultracode on")).unwrap();
        subagent["isSidechain"] = true.into();
        let said = read(&[
            quoting.to_string(),
            prompt.to_string(),
            subagent.to_string(),
            output("Set effort level to MAX; rm -rf"),
        ]);
        assert_eq!(said, Running::default());
    }

    #[test]
    fn a_transcript_file_is_read_to_its_last_whole_line() {
        let path = temp_file("file");
        let mut file = fs::File::create(&path).unwrap();
        writeln!(file, "{}", reply("claude-fable-5-2", Some("high"))).unwrap();
        writeln!(file, "not json \"assistant\"").unwrap();
        file.write_all(b"\xff\xfe \"assistant\" not utf-8\n")
            .unwrap();
        writeln!(file, "{}", output("Ultracode on (this session only): x")).unwrap();
        // A line longer than any reply is skipped without being parsed.
        let long = "a".repeat(LONGEST_LINE + 10);
        writeln!(file, "{{\"type\":\"assistant\",\"pad\":\"{long}\"}}").unwrap();
        writeln!(file, "{}", reply("claude-opus-5-6", Some("max"))).unwrap();
        // The client is still writing its last row.
        let unfinished = reply("claude-haiku-5-5", Some("low"));
        file.write_all(&unfinished.as_bytes()[..unfinished.len() - 5])
            .unwrap();
        drop(file);
        assert_eq!(
            running(&path).unwrap(),
            Running {
                model: Some("claude-opus-5-6".into()),
                effort: Some("max".into()),
                ultracode: Some(true),
            }
        );
    }

    #[test]
    fn an_empty_transcript_says_nothing_and_a_missing_one_is_an_error() {
        let path = temp_file("empty");
        fs::write(&path, "").unwrap();
        assert_eq!(running(&path).unwrap(), Running::default());
        fs::remove_file(&path).unwrap();
        assert_eq!(running(&path).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(
            running(path.parent().unwrap()).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    proptest! {
        /// Whatever a transcript holds, a value read from it is safe as an option value:
        /// it cannot begin with a dash, hold a space, or be empty.
        #[test]
        fn any_row_yields_only_safe_option_values(
            model in ".{0,24}",
            effort in ".{0,24}",
            said in ".{0,40}",
            junk in ".{0,80}",
        ) {
            let lines = [
                junk,
                reply(&model, Some(&effort)),
                output(&format!("Set effort level to {said}")),
                output(&said),
            ];
            let read = read(&lines);
            if let Some(model) = read.model {
                prop_assert!(trail::model_id(&model));
                prop_assert!(!model.starts_with('-'));
            }
            if let Some(effort) = read.effort {
                prop_assert!(effort_word(&effort));
            }
        }
    }
}
