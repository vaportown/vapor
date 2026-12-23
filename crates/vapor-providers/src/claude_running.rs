// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The model, effort, and ultracode setting a Claude Code conversation last ran with.
//!
//! A person changes these inside a session with `/model`, `/effort`, and
//! `/effort ultracode`, or with the effort picker. Claude Code keeps the effort and
//! ultracode choices in the running client, so a client started again for the same
//! conversation falls back to its profile's defaults, and a client started under another
//! profile falls back to that profile's model. The transcript is the one record of those
//! choices that outlives the client. A caller that moves or resumes a session reads them
//! here and gives them to the client it starts.

use crate::mode::Mode;
use crate::trail;
use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::fmt;
use std::fs;
use std::io::{self, BufRead, BufReader};
use std::path::Path;
use vapor_core::choice;

/// What the transcript says a conversation last ran with.
///
/// `None` means the transcript does not say. A conversation that began as the
/// continuation of another one says nothing about ultracode until the person sets it
/// again, so a caller keeps the value it started that client with.
///
/// `model` passes [`trail::model_id`] and `effort` is a short lowercase word, so neither
/// can be read as another option on a command line. The effort is the word Claude Code
/// wrote. It is not compared with the levels a client version accepts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Running {
    /// The model ID from the latest main-thread reply, turn start, or `/model` confirmation.
    pub model: Option<String>,
    /// How the person typed that model after `/model`: as an exact ID, or by a name such as
    /// `opus`, which means the newest release. Absent when they took it from the list.
    pub typed: Option<bool>,
    /// The effort of that reply, or the effort a later `/effort` command set.
    pub effort: Option<String>,
    /// Whether ultracode was last turned on: by the record Claude Code writes when a turn
    /// starts with it or it ends, or by a later command's output.
    pub ultracode: Option<bool>,
    /// The permission mode of the last prompt, or the one that a later row names.
    pub mode: Option<Mode>,
    /// The folders that the person added with `/add-dir` and that are open since, by their real
    /// paths. Claude Code forgets them when it ends.
    pub folders: Vec<String>,
    /// Those that the person took out in `/permissions`.
    pub closed: Vec<String>,
    /// All that the client last had open beside its own, however they came there.
    pub open: Option<Vec<String>>,
    /// What the rows so far say about the next ones. Whoever reads a record in parts gives it
    /// to the next part.
    pub aside: Aside,
}

/// What the client did by itself for a while. The replies of that time say what ran, and it
/// was nobody's choice.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Aside {
    /// Vapor typed the last request by itself.
    pub(crate) vapor_asked: bool,
    /// The model that the client put another one in the place of: after a message that the
    /// safeguards flagged, or when the login didn't have it at that moment.
    model: Option<String>,
    /// The prompt has the word `ultrathink`, which raises the level for its replies alone.
    level: bool,
    /// The picked model has no ultracode, so the client ends it until the next one.
    ultracode: bool,
    /// See [`Running::typed`]. The row of the command comes before the one of its output.
    typed: Option<bool>,
}

/// The longest transcript line that is parsed. A reply or a command's output is far
/// smaller, and a longer line is a pasted file or an image.
const LONGEST_LINE: usize = 8 * 1024 * 1024;

const OUTPUT: &str = "<local-command-stdout>";
const MODEL_TYPED: &str = "<command-name>/model</command-name>";
/// Claude Code writes an attachment row of type `ultra_effort_enter` when a turn starts
/// with ultracode on, and one of type `ultra_effort_exit` when ultracode ends.
const ULTRACODE_ROW: &str = "\"ultra_effort_";
/// Claude Code writes an attachment row of type `model` when a turn starts. It names the
/// model when the turn's reply is missing or is one Claude Code wrote itself, as at a
/// usage limit.
const MODEL_ROW: &str = "\"modelId\"";
const EFFORT_SET: &str = "Set effort level to ";
/// The folder stands between these in the answer to `/add-dir`, in bold,
const FOLDER_ADDED: (&str, &str) = ("Added \u{1b}[1m", "\u{1b}[22m as a working directory");
/// and between these when the person takes it out in `/permissions`.
const FOLDER_CLOSED: (&str, &str) = ("Removed directory \u{1b}[1m", "\u{1b}[22m from workspace");
/// Claude Code writes an attachment row of type `environment` when a turn starts and this has
/// changed.
const OPEN_FOLDERS: &str = "\"additionalWorkingDirectories\"";
/// Claude Code names its permission mode in the row of each prompt, and in a row of type
/// `permission-mode` near both ends of a turn and when it ends. The last one is the mode
/// that a resumed conversation comes back in.
const PERMISSION_MODE: &str = "\"permissionMode\"";
/// Claude Code writes a `system` row with this when it goes on with another model by itself.
const REPLACED_ROW: &str = "\"originalModel\"";
/// An attachment row of this type stands between a prompt with that word and its replies.
const ULTRATHINK_ROW: &str = "\"ultrathink_effort\"";
/// Claude Code says this about a model that has no ultracode.
const NOT_HERE: &str = " for this model";

/// A JSON string, or nothing for any other value. Another value is passed over without
/// being built, so a long reply costs one pass over its bytes and its nesting has no
/// limit.
#[derive(Default)]
struct Text(Option<String>);

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Seen;
        impl<'de> Visitor<'de> for Seen {
            type Value = Text;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON value")
            }
            fn visit_str<E>(self, text: &str) -> Result<Text, E> {
                Ok(Text(Some(text.to_owned())))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Text, E> {
                Ok(Text(None))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Text, E> {
                Ok(Text(None))
            }
            fn visit_u64<E>(self, _: u64) -> Result<Text, E> {
                Ok(Text(None))
            }
            fn visit_f64<E>(self, _: f64) -> Result<Text, E> {
                Ok(Text(None))
            }
            fn visit_unit<E>(self) -> Result<Text, E> {
                Ok(Text(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Text, A::Error> {
                while items.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Text(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Text, A::Error> {
                while entries.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(Text(None))
            }
        }
        from.deserialize_any(Seen)
    }
}

#[derive(Deserialize)]
struct Row {
    #[serde(default, rename = "type")]
    kind: Text,
    #[serde(default)]
    subtype: Text,
    #[serde(default, rename = "isSidechain")]
    sidechain: Value,
    #[serde(default, rename = "agentId")]
    agent: Value,
    #[serde(default, rename = "isApiErrorMessage")]
    api_error: Value,
    #[serde(default)]
    effort: Text,
    #[serde(default, rename = "permissionMode")]
    mode: Text,
    #[serde(default, rename = "originalModel")]
    replaced: Text,
    /// The output of a command in a `system` row.
    #[serde(default)]
    content: Text,
    /// `local` for a command that ran in the client. Typed text can have the same words.
    #[serde(default, rename = "rowSource")]
    source: Text,
    #[serde(default)]
    message: Option<Message>,
    #[serde(default)]
    attachment: Option<Attachment>,
}

#[derive(Deserialize)]
struct Attachment {
    #[serde(default, rename = "type")]
    kind: Text,
    #[serde(default)]
    identity: Option<Identity>,
}

#[derive(Deserialize)]
struct Identity {
    #[serde(default, rename = "modelId")]
    model: Text,
}

#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    model: Text,
    #[serde(default)]
    content: Text,
}

pub(crate) fn effort_word(text: &str) -> bool {
    (1..=16).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_lowercase())
}

/// The last statement about ultracode in a command's output, if it makes one.
///
/// Claude Code writes `Ultracode on (this session only): ...`, `Ultracode off. Effort
/// stays max`, and appends `· Ultracode on` or `· Ultracode off for this model` to the
/// output of `/effort` and `/model`. The last of these isn't about what the person wants.
fn ultracode_said(output: &str) -> Option<bool> {
    let said = |words: &str| {
        output.rmatch_indices(words).map(|(at, _)| at).find(|at| {
            let rest = &output[at + words.len()..];
            !rest.starts_with(|next: char| next.is_ascii_alphanumeric())
                && !rest.starts_with(NOT_HERE)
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
        let said = [
            "\"assistant\"",
            OUTPUT,
            MODEL_TYPED,
            ULTRACODE_ROW,
            MODEL_ROW,
            PERMISSION_MODE,
            REPLACED_ROW,
            ULTRATHINK_ROW,
            OPEN_FOLDERS,
        ];
        if !said.iter().any(|mark| line.contains(mark)) {
            return;
        }
        let Ok(row) = serde_json::from_str::<Row>(line) else {
            return;
        };
        // Rows written by a subagent report the subagent's model, not the session's.
        if row.sidechain == true || !row.agent.is_null() {
            return;
        }
        if let (Some("user" | "permission-mode"), Some(word)) =
            (row.kind.0.as_deref(), row.mode.0.as_deref())
        {
            self.mode = Mode::claude(word);
            self.aside.level &= row.kind.0.as_deref() != Some("user");
        }
        match (row.kind.0.as_deref(), row.subtype.0.as_deref()) {
            (Some("attachment"), _) => {
                let Some(attachment) = row.attachment else {
                    return;
                };
                match attachment.kind.0.as_deref() {
                    Some("ultra_effort_enter") => self.ultracode = Some(true),
                    Some("ultra_effort_exit")
                        if !self.aside.ultracode && self.aside.model.is_none() =>
                    {
                        self.ultracode = Some(false);
                    }
                    Some("ultrathink_effort") => self.aside.level = true,
                    Some("environment") => {
                        if let Some(open) = open_folders(line) {
                            self.folders.retain(|folder| open.contains(folder));
                            self.open = Some(open);
                        }
                    }
                    Some("model") => {
                        let named = attachment.identity.and_then(|identity| identity.model.0);
                        self.runs(named);
                    }
                    _ => {}
                }
            }
            (Some("assistant"), _) => {
                if row.api_error == true {
                    return;
                }
                // A reply Claude Code wrote itself names the model `<synthetic>`.
                let named = row.message.and_then(|message| message.model.0);
                if self.runs(named)
                    && !self.aside.level
                    && let Some(effort) = row.effort.0.filter(|word| effort_word(word))
                {
                    self.effort = Some(effort);
                }
            }
            // Claude Code records a command's output as the string content of a `user`
            // row, or as the content of a `system` row.
            (Some("user"), _) => {
                if let Some(text) = row.message.and_then(|message| message.content.0) {
                    self.command_said(&text);
                    if row.source.0.as_deref() == Some("local") {
                        self.folder_said(&text);
                    }
                }
            }
            (Some("system"), Some("local_command")) => {
                if let Some(text) = row.content.0 {
                    self.command_said(&text);
                }
            }
            (Some("system"), _) => {
                // The model that stands in for another one can be replaced in turn.
                if self.runs(row.replaced.0.clone()) {
                    self.aside.model = row.replaced.0;
                }
            }
            _ => {}
        }
    }

    /// Takes the model of a turn or a reply. Says whether it's the session's own, and not one
    /// that the client put in its place.
    fn runs(&mut self, model: Option<String>) -> bool {
        let Some(model) = model.filter(|id| trail::model_id(id)) else {
            return false;
        };
        if self.aside.model.as_ref().is_some_and(|own| *own != model) {
            return false;
        }
        self.aside.model = None;
        if self.model.as_ref() != Some(&model) {
            (self.model, self.typed) = (Some(model), None);
        }
        true
    }

    fn command_said(&mut self, content: &str) {
        let content = content.trim_start();
        if let Some(row) = content.strip_prefix(MODEL_TYPED) {
            let word = row.split_once("<command-args>").map(|(_, rest)| rest);
            let word = word.and_then(|rest| rest.split('<').next()).map(str::trim);
            self.aside.typed = word.filter(|word| !word.is_empty()).map(choice::is_exact);
        }
        let Some(text) = content.strip_prefix(OUTPUT) else {
            return;
        };
        // Before the next turn, /model only records the display name, such as Sonnet 5.6. For
        // a model that is newer than the program, that is its ID.
        if let Some((name, _)) = text
            .strip_prefix("Set model to `")
            .and_then(|rest| rest.split_once('`'))
            && name.starts_with(|c: char| c.is_ascii_alphabetic())
            && name.len() <= 160
        {
            let id = match name.starts_with("claude-") {
                true => name.to_owned(),
                false => {
                    let name = name.to_ascii_lowercase().replace([' ', '.'], "-");
                    format!("claude-{name}")
                }
            };
            if trail::model_id(&id) {
                (self.aside.model, self.model) = (None, Some(id));
                self.typed = self.aside.typed.take();
            }
        }
        if let Some(effort) = text
            .split_once(EFFORT_SET)
            .and_then(|(_, rest)| rest.split([' ', ':', '(', '<', '.']).next())
            .filter(|word| effort_word(word))
        {
            self.effort = Some(effort.to_owned());
        }
        self.aside.ultracode = text.contains(&format!("Ultracode off{NOT_HERE}"));
        if let Some(on) = ultracode_said(text) {
            self.ultracode = Some(on);
        }
    }

    /// Takes the answer to `/add-dir` or `/permissions`.
    fn folder_said(&mut self, content: &str) {
        let text = content.trim_start().strip_prefix(OUTPUT);
        let between = |(before, after): (&str, &str)| {
            let (folder, _) = text?.strip_prefix(before)?.split_once(after)?;
            Some(real(folder))
        };
        if let Some(folder) = between(FOLDER_ADDED) {
            self.closed.retain(|closed| *closed != folder);
            self.folders.push(folder);
        } else if let Some(folder) = between(FOLDER_CLOSED) {
            self.folders.retain(|added| *added != folder);
            if let Some(open) = &mut self.open {
                open.retain(|one| *one != folder);
            }
            self.closed.push(folder);
        }
    }
}

/// The folders that an `environment` row says are open beside the session's own.
fn open_folders(line: &str) -> Option<Vec<String>> {
    let row: Value = serde_json::from_str(line).ok()?;
    let open = row.pointer("/attachment/snapshot/additionalWorkingDirectories")?;
    let open = open.as_array()?.iter().filter_map(Value::as_str);
    Some(open.map(real).collect())
}

/// Claude Code writes a folder as the person typed it, and asks about its real path.
fn real(folder: &str) -> String {
    let whole = Path::new(folder).is_absolute();
    let real = whole.then(|| fs::canonicalize(folder).ok()).flatten();
    let real = real.and_then(|path| path.into_os_string().into_string().ok());
    real.unwrap_or_else(|| folder.to_owned())
}

/// Reads what the conversation in `transcript` last ran with.
///
/// The whole file is read once, a line at a time, because a statement about ultracode
/// can sit anywhere in it. Only lines that could say something about these settings are
/// parsed. Only a regular file is read, and a link is not followed. A last line that the
/// client has not finished writing is skipped.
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

    fn remove(path: &Path) {
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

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
        // The person picked a model without it, and has it again in the next one.
        let switched = "Set model to `Sonnet 5.6` and saved as your default for new sessions \
            · Ultracode off for this model";
        let exit = ultracode_row("ultra_effort_exit");
        assert_eq!(
            read(&[output(on), output(switched), exit]).ultracode,
            Some(true)
        );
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
    fn command_output_in_a_system_row_is_read() {
        let system = |text: &str| {
            serde_json::json!({
                "parentUuid": "p", "isSidechain": false, "type": "system",
                "subtype": "local_command", "level": "info", "isMeta": false,
                "content": format!("<local-command-stdout>{text}</local-command-stdout>"),
            })
            .to_string()
        };
        let said = read(&[
            reply("claude-opus-5-6", Some("medium")),
            system(&format!("{MAX} · Ultracode on")),
        ]);
        assert_eq!(said.effort.as_deref(), Some("max"));
        assert_eq!(said.ultracode, Some(true));
        let switched = "Set model to `Sonnet 5.6` · Ultracode off for this model";
        let said = read(&[output("Ultracode on"), system(switched)]);
        assert_eq!(said.model.as_deref(), Some("claude-sonnet-5-6"));
        assert_eq!(said.ultracode, Some(true));
        // A system row of another kind that quotes the words changes nothing.
        let mut other: Value = serde_json::from_str(&system("Ultracode on")).unwrap();
        other["subtype"] = "informational".into();
        assert_eq!(read(&[other.to_string()]), Running::default());
    }

    /// The rows of Claude Code 2.1.357.
    #[test]
    fn the_folders_that_the_person_adds_and_takes_out_are_read() {
        let added = |folder: &str, rest: &str| {
            output(&format!(
                "Added \u{1b}[1m{folder}\u{1b}[22m as a working directory{rest}"
            ))
        };
        let closed = |folder: &str| {
            output(&format!(
                "Removed directory \u{1b}[1m{folder}\u{1b}[22m from workspace"
            ))
        };
        let open = |folders: &[&str]| {
            let snapshot = serde_json::json!({"additionalWorkingDirectories": folders});
            serde_json::json!({"type": "attachment", "isSidechain": false,
                "attachment": {"type": "environment", "snapshot": snapshot}})
            .to_string()
        };
        let mut subagent: Value = serde_json::from_str(&added("/other", "")).unwrap();
        subagent["isSidechain"] = true.into();
        // Somebody types the same words as a prompt.
        let mut typed: Value = serde_json::from_str(&added("/typed", "")).unwrap();
        typed["rowSource"] = Value::Null;
        let mut rows = vec![
            added(
                "/work/the library",
                " for this session \u{b7} /permissions to manage",
            ),
            subagent.to_string(),
            typed.to_string(),
            output("\u{1b}[1m/work\u{1b}[22m is already added as a working directory."),
            added("/work/docs", " and saved to local settings"),
        ];
        let said = read(&rows);
        assert_eq!(said.folders, ["/work/the library", "/work/docs"]);
        assert_eq!(said.open, None);

        rows.push(open(&["/work/docs", "/work/the library", "/from/settings"]));
        let said = read(&rows);
        assert_eq!(said.folders, ["/work/the library", "/work/docs"]);
        assert_eq!(said.open.unwrap().len(), 3);

        rows.push(closed("/work/docs"));
        let said = read(&rows);
        assert_eq!(said.folders, ["/work/the library"]);
        assert_eq!(said.closed, ["/work/docs"]);
        assert_eq!(said.open.unwrap(), ["/work/the library", "/from/settings"]);

        // A later client went on without the library, and the person adds one again.
        rows.extend([open(&[]), added("/work/docs", "")]);
        let said = read(&rows);
        assert_eq!(said.folders, ["/work/docs"]);
        assert!(said.closed.is_empty());
    }

    /// The question at the next start names the real path.
    #[cfg(unix)]
    #[test]
    fn an_added_folder_is_known_by_its_real_path() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().canonicalize().unwrap().join("library");
        fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let said = read(&[output(&format!(
            "Added \u{1b}[1m{}\u{1b}[22m as a working directory",
            link.display()
        ))]);
        assert_eq!(said.folders, [real.to_str().unwrap()]);
    }

    // [sessions.options]
    #[test]
    fn only_a_model_confirmation_changes_the_model_until_the_next_turn() {
        let mut rows = vec![
            reply("claude-opus-5-6", Some("high")),
            output("Set model to `Fable 5.2`"),
            output("Example: Set model to `Sonnet 5.6`"),
            output("Set model to `--bad`"),
            output("Set model to `Sonnet 5.6"),
        ];
        let said = read(&rows);
        assert_eq!(said.model.as_deref(), Some("claude-fable-5-2"));
        assert_eq!(said.effort.as_deref(), Some("high"));
        rows.push(reply("claude-sonnet-5-6", Some("low")));
        assert_eq!(read(&rows).model.as_deref(), Some("claude-sonnet-5-6"));
        // Claude Code shows the ID itself for a model whose name it doesn't know.
        rows.push(output(
            "Set model to `claude-opus-5-9` and saved as your default for new sessions",
        ));
        assert_eq!(read(&rows).model.as_deref(), Some("claude-opus-5-9"));
    }

    /// The rows of Claude Code 2.1.357. Its answer names the release in either case.
    #[test]
    fn an_exact_model_is_told_from_the_name_of_one() {
        let command = |args: &str| {
            let text = format!(
                "<command-name>/model</command-name>\n            <command-message>model\
                 </command-message>\n            <command-args>{args}</command-args>"
            );
            serde_json::json!({"type": "user", "message": {"role": "user", "content": text}})
                .to_string()
        };
        let answer = output("Set model to `Opus 5.5` and saved as your default for new sessions");
        for (args, typed) in [
            ("claude-opus-5-5", Some(true)),
            ("opus", Some(false)),
            ("opus[1m]", Some(false)),
            // Taken from the list.
            ("", None),
        ] {
            let mut rows = vec![command(args), answer.clone()];
            for _ in 0..2 {
                let said = read(&rows);
                assert_eq!(said.model.as_deref(), Some("claude-opus-5-5"));
                assert_eq!(said.typed, typed, "{args}");
                // The reply names the same model, and nobody typed that.
                rows.push(reply("claude-opus-5-5", Some("max")));
            }
            rows.push(reply("claude-opus-5-6", Some("max")));
            assert_eq!(read(&rows).typed, None);
        }
        // A command without an answer changed nothing, and the next answer isn't its own.
        let said = read(&[command("claude-opus-5-5"), command(""), answer]);
        assert_eq!(said.typed, None);
    }

    fn prompt(text: &str) -> String {
        serde_json::json!({
            "isSidechain": false, "type": "user", "permissionMode": "auto", "sessionId": "s",
            "message": {"role": "user", "content": text},
        })
        .to_string()
    }

    /// One prompt can ask for more thought. The next one is answered at the session's own
    /// level again, and so is every login that comes later.
    #[test]
    fn a_prompt_with_ultrathink_changes_no_level() {
        let thinks = serde_json::json!({
            "isSidechain": false, "type": "attachment", "sessionId": "s",
            "attachment": {"type": "ultrathink_effort"},
        })
        .to_string();
        let mut rows = vec![
            prompt("Do it."),
            reply("claude-opus-5-6", Some("medium")),
            prompt("ultrathink and do it."),
            thinks,
            reply("claude-opus-5-6", Some("xhigh")),
            reply("claude-opus-5-6", Some("xhigh")),
        ];
        assert_eq!(read(&rows).effort.as_deref(), Some("medium"));
        rows.extend([prompt("Go on."), reply("claude-opus-5-6", Some("high"))]);
        assert_eq!(read(&rows).effort.as_deref(), Some("high"));
    }

    /// Recorded from Claude Code 2.1.357. After a flagged message it stays on an older Opus, and
    /// a model that the login lacks for a moment is another one for that reply.
    #[test]
    fn a_model_that_the_client_picked_by_itself_is_nobodys_choice() {
        let replaced = |kind: &str, trigger: &str| {
            serde_json::json!({
                "isSidechain": false, "type": "system", "subtype": kind, "level": "warning",
                "content": "Switched to another model.", "trigger": trigger, "isMeta": false,
                "originalModel": "claude-opus-5-6",
            })
            .to_string()
        };
        for row in [
            replaced("model_refusal_fallback", "refusal"),
            replaced("model_fallback", "model_not_found"),
        ] {
            let mut rows = vec![
                reply("claude-opus-5-6", Some("max")),
                row,
                reply("claude-opus-4-8", Some("high")),
                prompt("Go on."),
                model_row("claude-opus-4-8"),
                reply("claude-opus-4-8", Some("high")),
            ];
            let said = read(&rows);
            assert_eq!(said.model.as_deref(), Some("claude-opus-5-6"));
            assert_eq!(said.effort.as_deref(), Some("max"));
            // The same model is a choice when the person names it.
            rows.push(output("Set model to `Opus 4.8`"));
            rows.push(reply("claude-opus-4-8", Some("high")));
            let said = read(&rows);
            assert_eq!(said.model.as_deref(), Some("claude-opus-4-8"));
            assert_eq!(said.effort.as_deref(), Some("high"));
        }
        // Another one can stand in for the one that stood in.
        let mut again: Value =
            serde_json::from_str(&replaced("model_fallback", "model_not_found")).unwrap();
        again["originalModel"] = "claude-opus-4-8".into();
        let said = read(&[
            reply("claude-opus-5-6", Some("max")),
            replaced("model_refusal_fallback", "refusal"),
            again.to_string(),
            reply("claude-opus-4-8", Some("high")),
            reply("claude-sonnet-5-6", Some("high")),
        ]);
        assert_eq!(said.model.as_deref(), Some("claude-opus-5-6"));
        assert_eq!(said.effort.as_deref(), Some("max"));
        // It's over as soon as the session's own model replies.
        let said = read(&[
            replaced("model_fallback", "model_not_found"),
            reply("claude-opus-5-5", Some("max")),
            reply("claude-opus-5-6", Some("high")),
            reply("claude-sonnet-5-6", Some("low")),
        ]);
        assert_eq!(said.model.as_deref(), Some("claude-sonnet-5-6"));
        assert_eq!(said.effort.as_deref(), Some("low"));
    }

    fn model_row(id: &str) -> String {
        serde_json::json!({
            "parentUuid": "p", "isSidechain": false, "type": "attachment", "sessionId": "s",
            "attachment": {"type": "model", "text": "You are powered by a model.",
                "identity": {"modelId": id, "marketingName": "A model"}},
        })
        .to_string()
    }

    #[test]
    fn the_model_a_turn_started_with_is_read_when_its_reply_names_none() {
        // A turn that a usage limit ended has a reply Claude Code wrote itself.
        let said = read(&[
            reply("claude-fable-5-2", Some("high")),
            model_row("claude-opus-5-6"),
            reply("<synthetic>", None),
        ]);
        assert_eq!(said.model.as_deref(), Some("claude-opus-5-6"));
        assert_eq!(said.effort.as_deref(), Some("high"));
        // An id that is no option value, and a subagent's row, change nothing.
        let mut subagent: Value = serde_json::from_str(&model_row("claude-haiku-5-5")).unwrap();
        subagent["agentId"] = "a1b2".into();
        let said = read(&[
            reply("claude-fable-5-2", Some("high")),
            model_row("--dangerous"),
            model_row("claude opus"),
            subagent.to_string(),
        ]);
        assert_eq!(said.model.as_deref(), Some("claude-fable-5-2"));
    }

    #[test]
    fn a_reply_of_any_depth_and_shape_is_read() {
        // Content nested deeper than a JSON parser's usual limit, and scalar fields of
        // unexpected types, do not hide the row's model.
        let deep = format!("{}1{}", "[".repeat(600), "]".repeat(600));
        let row = format!(
            "{{\"type\":\"assistant\",\"isSidechain\":false,\"effort\":7,\"subtype\":[1],\
             \"content\":{{\"a\":null}},\
             \"message\":{{\"model\":\"claude-opus-5-6\",\"content\":{deep}}}}}"
        );
        let said = read(&[reply("claude-fable-5-2", Some("high")), row]);
        assert_eq!(said.model.as_deref(), Some("claude-opus-5-6"));
        assert_eq!(said.effort.as_deref(), Some("high"));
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
        writeln!(file, "{}", reply("claude-opus-5-6", Some("max"))).unwrap();
        // A line longer than any reply is skipped whole. This one is a row that would be
        // read at any shorter length, and so would the part of it past the limit.
        let pad = " ".repeat(LONGEST_LINE + 1);
        writeln!(file, "{pad}{}", reply("claude-sonnet-5-6", Some("low"))).unwrap();
        // The client has written its last row but not the end of the line.
        write!(file, "{}", reply("claude-haiku-5-5", Some("low"))).unwrap();
        drop(file);
        assert_eq!(
            running(&path).unwrap(),
            Running {
                model: Some("claude-opus-5-6".into()),
                effort: Some("max".into()),
                ultracode: Some(true),
                ..Running::default()
            }
        );
        // With the end of the line written, the last row counts.
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file).unwrap();
        drop(file);
        assert_eq!(
            running(&path).unwrap().model.as_deref(),
            Some("claude-haiku-5-5")
        );
        remove(&path);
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
        remove(&path);
    }

    proptest! {
        /// A reply's model and effort are read exactly when they are safe as option
        /// values: a value that begins with a dash, holds a space, or is empty is
        /// never returned, and a safe one is never dropped.
        #[test]
        fn a_reply_yields_its_model_and_effort_only_when_they_are_safe(
            model in prop_oneof!["[a-z0-9][a-z0-9.:/_-]{0,20}", ".{0,24}"],
            effort in prop_oneof!["[a-z]{1,16}", ".{0,24}"],
            junk in ".{0,80}",
        ) {
            let said = read(&[junk, reply(&model, Some(&effort))]);
            let safe = trail::model_id(&model);
            prop_assert_eq!(said.model.as_deref(), safe.then_some(model.as_str()));
            let word = safe && effort_word(&effort);
            prop_assert_eq!(said.effort.as_deref(), word.then_some(effort.as_str()));
            for value in said.model.iter().chain(&said.effort) {
                prop_assert!(!value.is_empty() && !value.starts_with('-'));
                prop_assert!(!value.contains(|c: char| c.is_whitespace() || c.is_control()));
            }
        }

        /// A command's output sets the effort only to a short lowercase word, whatever
        /// follows `Set effort level to`, and sets ultracode only when it says so.
        #[test]
        fn command_output_yields_only_a_short_lowercase_effort(
            said in ".{0,40}",
            state in proptest::option::of(any::<bool>()),
        ) {
            let quiet = said.replace("Ultracode", "");
            let mut text = format!("Set effort level to {quiet}");
            match state {
                Some(true) => text.push_str(" · Ultracode on"),
                Some(false) => text.push_str(" · Ultracode off for this model"),
                None => {}
            }
            let read = read(&[output(&text)]);
            prop_assert_eq!(read.ultracode, state.filter(|on| *on));
            prop_assert_eq!(read.model, None);
            if let Some(effort) = read.effort {
                prop_assert!(effort_word(&effort));
                prop_assert!(quiet.starts_with(&effort));
            }
        }
    }
}
