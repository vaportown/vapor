// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Antigravity writes a row for each step, and the results of a step's calls right after it.

use super::{Shelf, came_back, edited, failed_tool, printed, stopped, unsuccessful, whole};
use crate::completed_turn::agy_step_text;
use serde_json::Value;
use vapor_proto::home::{LineKind, Moment, MomentKind};

pub(super) fn take(shelf: &mut Shelf, row: &Value) {
    let step = row["step_index"].as_u64().unwrap_or_default();
    let text = agy_step_text(row).unwrap_or_default();
    match row["type"].as_str().unwrap_or_default() {
        "USER_INPUT" => {
            // The client adds facts of its own around the person's words.
            let asked = text.split_once("<USER_REQUEST>").map_or(text, |cut| cut.1);
            let asked = asked
                .split_once("</USER_REQUEST>")
                .map_or(asked, |cut| cut.0);
            shelf.words(MomentKind::Asked, asked);
        }
        "PLANNER_RESPONSE" => {
            shelf.words(MomentKind::Said, text);
            let calls = row["tool_calls"].as_array().into_iter().flatten();
            for (n, made) in calls.enumerate() {
                let result = step.wrapping_add(n as u64 + 1);
                call(shelf, &result.to_string(), made);
            }
        }
        _ => {
            let status = row["status"].as_str().unwrap_or_default();
            let finished = matches!(
                status,
                "DONE" | "ERROR" | "FAILED" | "CANCELED" | "CANCELLED" | "INTERRUPTED" | "HALTED"
            );
            if let Some(moment) = shelf.result(&step.to_string(), finished) {
                result(moment, row, text);
            }
        }
    }
}

fn call(shelf: &mut Shelf, id: &str, call: &Value) {
    let args = &call["args"];
    let text = |key: &str| args[key].as_str().unwrap_or_default();
    let path = shelf.file(text("Path"));
    match call["name"].as_str().unwrap_or_default() {
        "run_command" => shelf.add(id, MomentKind::Ran, text("CommandLine")),
        "read_file" => shelf.add(id, MomentKind::Read, &path),
        "edit_file" => {
            // One edit has no list around it.
            let one = std::slice::from_ref(args);
            let edits = args["Edits"].as_array().map_or(one, |edits| &edits[..]);
            let entry = shelf.add(id, MomentKind::Edited, &path);
            edited(&mut entry.moment, edits.iter().flat_map(replaced));
            entry
        }
        "write_file" => {
            let entry = shelf.add(id, MomentKind::Edited, &path);
            edited(&mut entry.moment, whole(LineKind::Added, &args["Content"]));
            // Nothing says how many lines the file had before.
            if args["Overwrite"] == true {
                (entry.moment.added, entry.moment.removed) = (None, None);
            }
            entry
        }
        name => shelf.used(id, name, args),
    };
}

/// The lines that went and came, without the ones that both texts begin and end with. An agent
/// repeats those to say where the edit belongs.
fn replaced(edit: &Value) -> Vec<(LineKind, &str)> {
    let lines = |key: &str| edit[key].as_str().unwrap_or_default().lines();
    let mut old: Vec<_> = lines("Target").collect();
    let mut new: Vec<_> = lines("Replacement").collect();
    let same = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    old.drain(..same);
    new.drain(..same);
    while !old.is_empty() && old.last() == new.last() {
        old.pop();
        new.pop();
    }
    let old = old.into_iter().map(|line| (LineKind::Removed, line));
    let new = new.into_iter().map(|line| (LineKind::Added, line));
    old.chain(new).collect()
}

fn reason(line: &str) -> &str {
    let line = line.trim();
    let line = line.strip_prefix("Error: ").unwrap_or(line);
    line.strip_prefix("Encountered error in step execution:")
        .unwrap_or(line)
        .trim_start()
}

fn denied(message: &str) -> bool {
    message.starts_with("permission check failed")
        || message.starts_with("User denied permission")
        || message.starts_with("user denied permission")
        || message.starts_with("The user declined this action")
}

fn result(moment: &mut Moment, row: &Value, text: &str) {
    let text = unframed(text);
    if matches!(moment.kind, MomentKind::Ran | MomentKind::Edited) {
        if matches!(row["status"].as_str(), Some("CANCELED" | "CANCELLED")) {
            return stopped(moment);
        }
        // A denial can end with instructions for the model. Check before taking the last line.
        if row["status"] == "ERROR" {
            let mut messages = text.lines().map(reason);
            if messages.clone().any(denied) {
                return unsuccessful(moment, true);
            }
            let last = messages.next_back().filter(|line| !line.is_empty());
            return failed_tool(moment, last.unwrap_or("failed"));
        }
        let refused = denied(reason(text));
        if refused || row["status"] != "DONE" {
            return unsuccessful(moment, refused);
        }
    }
    if row["status"] != "DONE" && row["status"] != "RUNNING" {
        return came_back(moment, text, LineKind::Failed);
    }
    match moment.kind {
        MomentKind::Ran => {
            // What it printed stands after the first one of these.
            let heads = ["Command output:", "output truncated:", "Log output:"];
            let begins = heads
                .iter()
                .filter_map(|head| Some(text.find(head)? + head.len()));
            let (frame, output) = text.split_at(begins.min().unwrap_or(text.len()));
            let code = frame.split_once("exited with code ").map(|cut| cut.1);
            let code = code.and_then(|rest| rest.split_once('.')?.0.parse().ok());
            printed(moment, output, code.unwrap_or_default());
        }
        MomentKind::Used => came_back(moment, text, LineKind::Plain),
        _ => {}
    }
}

/// A result without the two times above it.
fn unframed(text: &str) -> &str {
    let mut rest = text;
    while rest.starts_with("Created At:") || rest.starts_with("Completed At:") {
        rest = rest.split_once('\n').map_or("", |cut| cut.1);
    }
    rest
}
