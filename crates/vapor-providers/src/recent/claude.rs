// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Claude Code writes a row for each block of a message, and one for each result.

use super::{Shelf, came_back, doing, edited, signed, stopped, unsuccessful, whole};
use crate::claude::{
    blocks_answer, extract_text_content, final_message, main_record, parse_claude_turn,
    recent_turn, same_answer,
};
use serde_json::Value;
use vapor_proto::home::{LineKind, MomentKind};

/// Rows that look like the person's words and aren't begin like this.
const NOT_ASKED: [&str; 3] = ["<bash-input>", "<bash-stdout>", crate::stage::STOPPED];

/// A saved fragment can end in a later, empty row. Remember only
/// whether the matching message supplied text and could be an answer.
#[derive(Default)]
pub(super) struct Reply {
    id: Option<String>,
    blocked: bool,
    said: bool,
}

impl Reply {
    fn observe(&mut self, row: &Value, said: bool) -> bool {
        if !same_answer(self.id.as_deref(), row) {
            self.id = row["message"]["id"].as_str().map(str::to_owned);
            self.blocked = false;
            self.said = false;
        }
        self.blocked |= blocks_answer(row);
        self.said |= said;
        self.said && !self.blocked && final_message(row)
    }
}

pub(super) fn take(shelf: &mut Shelf, row: &Value) {
    shelf.told.row(row);
    if !main_record(row) {
        return;
    }
    let parse = if shelf.reading == super::Reading::Receipt {
        parse_claude_turn
    } else {
        recent_turn
    };
    let mut said = false;
    if let Some(turn) = parse(row) {
        if turn.role == "assistant" && row["message"]["stop_reason"] == "tool_use" {
            shelf.words(MomentKind::Update, &turn.text);
        } else if turn.role == "assistant" {
            shelf.words(MomentKind::Said, &turn.text);
            said = shelf.answered;
        } else if by_person(row) {
            asked(shelf, &turn.text);
        }
    }
    let blocks = || row["message"]["content"].as_array().into_iter().flatten();
    let is_result = |block: &Value| block["type"] == "tool_result";
    match row["type"].as_str() {
        Some("assistant") => {
            let id = row["message"]["id"].as_str();
            shelf.calls.message(id.unwrap_or_default());
            shelf.answered = shelf.claude_reply.observe(row, said);
        }
        // A request or an interruption. What is typed while a call runs has another type.
        Some("user") if !blocks().any(is_result) => {
            shelf.clear_reply();
            shelf.calls.stop();
        }
        Some("attachment") if row["attachment"]["type"] == "queued_command" => {
            shelf.clear_reply();
        }
        _ => {}
    }
    for block in blocks() {
        match block["type"].as_str() {
            Some("tool_use") => {
                let id = block["id"].as_str().unwrap_or_default();
                shelf.calls.begin(id, does(block), shelf.now);
                call(shelf, block);
            }
            Some("tool_result") => {
                let id = block["tool_use_id"].as_str().unwrap_or_default();
                shelf.calls.end(id, shelf.now);
                result(shelf, block, &row["toolUseResult"]);
            }
            _ => {}
        }
    }
}

/// What a call does, for the line under its session. A tool that isn't here says nothing about
/// the work, such as the one that asks the person.
fn does(block: &Value) -> Option<String> {
    let input = &block["input"];
    let file = |verb| {
        let path = input["file_path"].as_str();
        doing::file(verb, path.or(input["notebook_path"].as_str()))
    };
    Some(match block["name"].as_str()? {
        "Bash" => doing::command(input["command"].as_str().unwrap_or_default()),
        // Its rules aren't those of the other shells.
        "PowerShell" => "Running a command".into(),
        "Read" => file("Reading"),
        "Edit" | "MultiEdit" | "NotebookEdit" => file("Editing"),
        "Write" => file("Writing"),
        "Grep" | "Glob" | "LS" => "Searching files".into(),
        "WebSearch" => "Searching the web".into(),
        "WebFetch" => "Reading a web page".into(),
        "Agent" | "Task" => doing::agent(),
        name => doing::server(name)?,
    })
}

/// Other agents and finished tasks write to a session, too. Earlier versions don't say who did.
fn by_person(row: &Value) -> bool {
    row["origin"]["kind"]
        .as_str()
        .is_none_or(|kind| kind == "human")
}

fn asked(shelf: &mut Shelf, text: &str) {
    if !NOT_ASKED.iter().any(|begin| text.starts_with(begin)) {
        let skill = skill(text);
        shelf.words(MomentKind::Asked, skill.as_deref().unwrap_or(text));
    }
}

/// A skill that the person called, such as `/review 12`. Its record names each part in tags.
fn skill(text: &str) -> Option<String> {
    let part = |tag: &str| {
        let (_, rest) = text.split_once(&format!("<{tag}>"))?;
        Some(rest.split_once("</")?.0)
    };
    let called = text.starts_with("<command-message>");
    let name = part("command-name").filter(|_| called)?;
    Some(format!("{name} {}", part("command-args").unwrap_or("")))
}

fn call(shelf: &mut Shelf, block: &Value) {
    let id = block["id"].as_str().unwrap_or_default();
    let input = &block["input"];
    let file = input["file_path"].as_str();
    let file = file.or(input["notebook_path"].as_str());
    let file = file.map(|file| shelf.file(file));
    let name = block["name"].as_str().unwrap_or_default();
    if matches!(name, "Agent" | "Task") {
        if id.trim().is_empty() {
            return;
        }
        let label = input["name"]
            .as_str()
            .or_else(|| input["description"].as_str());
        shelf.agent(id, label.unwrap_or("Agent"), true);
        return;
    }
    match (name, file) {
        ("Bash" | "PowerShell", _) => {
            if id.is_empty() {
                return;
            }
            let command = input["command"].as_str().unwrap_or_default();
            shelf.add(id, MomentKind::Ran, command)
        }
        ("Read", Some(file)) => shelf.add(id, MomentKind::Read, &file),
        ("Edit" | "MultiEdit" | "Write" | "NotebookEdit", Some(file)) => {
            if id.is_empty() {
                return;
            }
            shelf.add(id, MomentKind::Edited, &file)
        }
        (name, _) => shelf.used(id, name, input),
    };
}

fn result(shelf: &mut Shelf, block: &Value, full: &Value) {
    let id = block["tool_use_id"].as_str().unwrap_or_default();
    let Some(moment) = shelf.result(id, true) else {
        return;
    };
    if moment.kind == MomentKind::Agent {
        // The result can include the delegate's entire transcript.
        if block["is_error"] == true {
            came_back(moment, "failed", LineKind::Failed);
        } else if full["status"] == "async_launched"
            && let Some(task) = full["agentId"].as_str().filter(|s| !s.is_empty())
        {
            let label = moment.text.clone();
            shelf
                .entries
                .retain(|e| e.call != id || e.moment.kind != MomentKind::Agent);
            shelf.agent(task, &label, true);
        }
        return;
    }
    let text = extract_text_content(&block["content"]).unwrap_or_default();
    let error = block["is_error"] == true;
    // Claude Code can correct a rejection later in the same message.
    let interrupted = |message: &str| {
        let message = message.strip_prefix("Error: ").unwrap_or(message);
        !message.starts_with("Exit code ")
            && (message.contains("stopped while running")
                || message.contains("may have run in part or in full"))
    };
    let notice = error || !full["stdout"].is_string();
    if matches!(moment.kind, MomentKind::Ran | MomentKind::Edited)
        && (full.as_str().is_some_and(interrupted) || (notice && interrupted(&text)))
    {
        return stopped(moment);
    }
    let refused = |message: &str| {
        message.starts_with("User rejected tool use")
            || message.starts_with("The user doesn't want to proceed with this tool use")
    };
    if full.as_str().is_some_and(refused) || (notice && refused(&text)) {
        return unsuccessful(moment, true);
    }
    if notice && text.starts_with("[Tool call skipped:") {
        return unsuccessful(moment, false);
    }
    match moment.kind {
        MomentKind::Ran if error => {
            // An approval can time out before the command starts. Only a command
            // timeout or an exit code tells us the command actually ran.
            let output = [text.as_str(), full.as_str().unwrap_or_default()]
                .into_iter()
                .map(|line| line.strip_prefix("Error: ").unwrap_or(line))
                .find(|line| {
                    line.starts_with("Exit code ") || line.starts_with("Command timed out after ")
                });
            let Some(output) = output else {
                return unsuccessful(moment, false);
            };
            came_back(moment, output, LineKind::Failed);
        }
        MomentKind::Edited if error => return unsuccessful(moment, false),
        _ if error => came_back(moment, &text, LineKind::Failed),
        MomentKind::Read => {}
        MomentKind::Edited if full["type"] == "create" => {
            edited(moment, whole(LineKind::Added, &full["content"]));
        }
        MomentKind::Edited if full["structuredPatch"].is_array() => {
            edited(moment, hunks(&full["structuredPatch"]));
        }
        MomentKind::Ran if full["isImage"] == true => {}
        // The agent gets a long output shortened. Here it is as it was.
        MomentKind::Ran if full["stdout"].is_string() => {
            let out = [&full["stdout"], &full["stderr"]];
            let out = out.map(|out| out.as_str().unwrap_or_default());
            came_back(moment, &out.join("\n"), LineKind::Plain);
        }
        _ => came_back(moment, &text, LineKind::Plain),
    }
    // Commands change files, too. The client compares the files before and after some of them.
    let diff = &full["bashEditDiff"];
    if diff["screened"] == true {
        return;
    }
    for file in diff["files"].as_array().into_iter().flatten() {
        let path = shelf.file(file["filePath"].as_str().unwrap_or_default());
        let entry = shelf.add("", MomentKind::Edited, &path);
        edited(&mut entry.moment, hunks(&file["hunks"]));
    }
}

fn hunks(patch: &Value) -> impl Iterator<Item = (LineKind, &str)> {
    let hunks = patch.as_array().into_iter().flatten();
    let lines = hunks.flat_map(|hunk| hunk["lines"].as_array().into_iter().flatten());
    lines.filter_map(|line| signed(line.as_str()?))
}
