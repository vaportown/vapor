// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Codex writes a row for each item of a conversation when the item is complete.

use super::{Shelf, came_back, doing, edited, printed, unified, unsuccessful, whole};
use crate::codex::{extract_text_content, recent_answer};
use crate::questions::available;
use serde_json::Value;
use vapor_proto::home::{LineKind, MomentKind};

fn final_phase(item: &Value) -> bool {
    item["phase"].is_null() || item["phase"] == "final_answer"
}

pub(super) fn take(shelf: &mut Shelf, row: &Value) {
    let event = &row["payload"];
    let message = row["type"] == "event_msg";
    let start = message && event["type"] == "task_started";
    let complete = message && event["type"] == "item_completed";
    if !start && !shelf.answered && !complete {
        return;
    }
    // Only decoded facts reach the shared projection. A second rendering
    // of a final answer and a new request have different effects.
    let duplicate = shelf.answered
        && (message && event["type"] == "agent_message"
            || row["type"] == "response_item" && event["role"] == "assistant")
        && final_phase(event);
    let next = vapor_core::recording::Activity::project([
        start,
        shelf.answered,
        !available(event),
        matches!(
            event["type"].as_str(),
            Some("error" | "turn_failed" | "task_failed")
        ),
        duplicate,
        shelf.answered && crate::interrupted::codex_turn_activity(row),
        complete,
    ]);
    if next.clear_reply {
        shelf.clear_reply();
    }
    if next.show_item {
        let done = &event["item"];
        if let Some(what) = did(done) {
            let took = done["duration"]["secs"].as_u64();
            shelf.calls.did(what, took.unwrap_or_default(), shelf.now);
        }
        item(shelf, done);
        if next.withhold_answer {
            shelf.answered = false;
        }
    }
}

/// What an item did, for the line under its session. What nobody allowed did nothing.
fn did(item: &Value) -> Option<String> {
    let text = |key: &str| item[key].as_str();
    let ended = matches!(text("status"), None | Some("completed" | "failed"));
    Some(match text("type")? {
        "CommandExecution" if ended && item["exit_code"].is_number() => ran(item),
        "FileChange" if text("status") == Some("completed") => changed(item)?,
        "ImageView" => doing::file("Reading", Some(&picture(item))),
        "McpToolCall" => doing::server(&format!("mcp__{}__", text("server")?))?,
        "Extension" if text("kind") == Some("web.search") => {
            let page = matches!(
                item["action"]["type"].as_str(),
                Some("openPage" | "findInPage")
            );
            let does = ["Searching the web", "Reading a web page"];
            does[usize::from(page)].into()
        }
        _ => return None,
    })
}

/// Codex reads and searches with commands, and says which ones do nothing else.
fn ran(item: &Value) -> String {
    let steps = item["parsed_cmd"].as_array().into_iter().flatten();
    let kinds: Vec<_> = steps.clone().map(|step| step["type"].as_str()).collect();
    let only = |some: &[&str]| {
        let known = |kind: &Option<&str>| kind.is_some_and(|kind| some.contains(&kind));
        !kinds.is_empty() && kinds.iter().all(known)
    };
    if only(&["read"]) {
        let last = steps.last().and_then(|step| step["path"].as_str());
        doing::file("Reading", last)
    } else if only(&["read", "search", "list_files"]) {
        "Searching files".into()
    } else {
        doing::command(&script(item))
    }
}

fn changed(patch: &Value) -> Option<String> {
    let changes = patch["changes"].as_object()?;
    let (path, change) = changes.iter().next()?;
    let verb = match change["type"].as_str() {
        Some("add") => "Writing",
        Some("delete") => "Deleting",
        _ => "Editing",
    };
    Some(match changes.len() {
        1 => doing::file(verb, Some(path)),
        count => format!("Editing {count} files"),
    })
}

fn picture(item: &Value) -> String {
    // It is a link, in which a space is `%20`.
    let path = item["path"].as_str().unwrap_or_default();
    path.trim_start_matches("file://").replace("%20", " ")
}

fn script(item: &Value) -> String {
    let words = item["command"].as_array().into_iter().flatten();
    let words: Vec<_> = words.filter_map(Value::as_str).collect();
    match words[..] {
        [_, "-lc" | "-c", script] => script.to_owned(),
        _ => words.join(" "),
    }
}

fn item(shelf: &mut Shelf, item: &Value) {
    let text = |key: &str| item[key].as_str().unwrap_or_default();
    let content = &item["content"];
    match text("type") {
        "UserMessage" if available(item) => {
            shelf.words(
                MomentKind::Asked,
                &extract_text_content(content, true).unwrap_or_default(),
            );
        }
        "UserMessage" => shelf.clear_reply(),
        "AgentMessage" => {
            let kind = if text("phase") == "commentary" {
                MomentKind::Update
            } else {
                MomentKind::Said
            };
            let words = if shelf.reading == super::Reading::Receipt {
                extract_text_content(content, false)
            } else {
                recent_answer(content)
            };
            shelf.words(kind, &words.unwrap_or_default());
            shelf.answered &= available(item) && final_phase(item);
        }
        "Reasoning" => {
            // Only the public summary on a completed item. The provider may
            // omit it entirely. Never fall back to raw or encrypted content.
            if let Some(parts) = item["summary_text"].as_array() {
                let words = parts
                    .iter()
                    .filter_map(Value::as_str)
                    .take(8)
                    .collect::<Vec<_>>();
                shelf.words(MomentKind::ReasoningSummary, &words.join("\n"));
            }
        }
        "SubAgentActivity" => {
            let id = text("agent_thread_id");
            let name = text("agent_path").rsplit('/').next().unwrap_or_default();
            let open = match text("kind") {
                "started" => true,
                "interacted" => {
                    // A follow-up can reach an agent that has finished.
                    if shelf
                        .entries
                        .iter()
                        .any(|e| e.call == id && e.moment.kind == MomentKind::Agent)
                    {
                        return;
                    }
                    true
                }
                "completed" => false,
                _ => return,
            };
            if !id.is_empty() && !name.is_empty() && name != "root" {
                shelf.agent(id, name, open);
            }
        }
        "Plan" => {
            shelf.words(MomentKind::Said, text("text"));
            shelf.answered = false;
        }
        "CommandExecution" => command(shelf, item),
        "FileChange" => files(shelf, item),
        "ImageView" => {
            let path = shelf.file(&picture(item));
            shelf.add("", MomentKind::Read, &path);
        }
        "McpToolCall" => {
            let name = format!("{} {}", text("server"), text("tool"));
            let entry = shelf.used("", &name, &item["arguments"]);
            if let Some(error) = item["error"]["message"].as_str() {
                came_back(&mut entry.moment, error, LineKind::Failed);
            } else {
                let back = extract_text_content(&item["result"]["content"], false);
                let back = back.unwrap_or_default();
                came_back(&mut entry.moment, &back, LineKind::Plain);
            }
        }
        "Extension" => {
            shelf.used("", text("kind"), item);
        }
        _ => {}
    }
}

fn command(shelf: &mut Shelf, item: &Value) {
    let script = script(item);
    // A declined read also has a parsed command, but it never opened the file.
    let status = item["status"].as_str();
    let exit = item["exit_code"].as_i64();
    let code = match (status, exit) {
        (Some("completed"), code) => code.unwrap_or_default(),
        (None, Some(code)) if item["status"].is_null() => code,
        (Some("failed"), Some(code)) if code != 0 => code,
        (Some("declined" | "denied" | "rejected" | "canceled" | "cancelled" | "failed"), _) => {
            let entry = shelf.add("", MomentKind::Ran, &script);
            return unsuccessful(&mut entry.moment, status != Some("failed"));
        }
        _ => return,
    };
    let output = item["aggregated_output"].as_str().unwrap_or_default();
    // Codex reads files with commands, and says which ones do nothing else.
    let steps = item["parsed_cmd"].as_array().into_iter().flatten();
    let files = steps.map(|step| {
        let path = step["path"].as_str().filter(|_| step["type"] == "read");
        Some(shelf.file(path?))
    });
    let files = files.collect::<Option<Vec<_>>>().unwrap_or_default();
    if code == 0 && !files.is_empty() {
        shelf.add("", MomentKind::Read, &files.join(", "));
        return;
    }
    let entry = shelf.add("", MomentKind::Ran, &script);
    printed(&mut entry.moment, output, code);
}

/// One moment for each file. A patch that failed changed none.
fn files(shelf: &mut Shelf, patch: &Value) {
    let status = patch["status"].as_str();
    if !matches!(status, Some("completed" | "declined" | "failed")) {
        return;
    }
    for (path, change) in patch["changes"].as_object().into_iter().flatten() {
        let path = shelf.file(path);
        let moment = &mut shelf.add("", MomentKind::Edited, &path).moment;
        if status != Some("completed") {
            unsuccessful(moment, status == Some("declined"));
            continue;
        }
        match change["type"].as_str() {
            Some("add") => edited(moment, whole(LineKind::Added, &change["content"])),
            Some("delete") => edited(moment, whole(LineKind::Removed, &change["content"])),
            _ => {
                let patch = change["unified_diff"].as_str().unwrap_or_default();
                edited(moment, unified(patch));
            }
        }
    }
}
