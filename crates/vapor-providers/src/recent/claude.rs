// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Claude Code writes a row for each block of a message, and one for each result.

use super::{Shelf, came_back, edited, signed, stopped, unsuccessful, whole};
use crate::claude::{extract_text_content, main_record, parse_claude_turn};
use serde_json::Value;
use vapor_proto::home::{LineKind, MomentKind};

/// Rows that look like the person's words and aren't begin like this.
const NOT_ASKED: [&str; 3] = [
    "<bash-input>",
    "<bash-stdout>",
    "[Request interrupted by user",
];

pub(super) fn take(shelf: &mut Shelf, row: &Value) {
    if !main_record(row) {
        return;
    }
    // Words that the person typed while the agent worked have no other row.
    let typed = &row["attachment"];
    if typed["type"] == "queued_command" && typed["commandMode"] == "prompt" && by_person(typed) {
        let text = extract_text_content(&typed["prompt"]);
        asked(shelf, &text.unwrap_or_default());
    }
    if let Some(turn) = parse_claude_turn(row) {
        if turn.role == "assistant" {
            shelf.words(MomentKind::Said, &turn.text);
        } else if by_person(row) {
            asked(shelf, &turn.text);
        }
    }
    for block in row["message"]["content"].as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("tool_use") => call(shelf, block),
            Some("tool_result") => result(shelf, block, &row["toolUseResult"]),
            _ => {}
        }
    }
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
    match (block["name"].as_str().unwrap_or_default(), file) {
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
