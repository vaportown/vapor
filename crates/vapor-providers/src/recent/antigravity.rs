// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Antigravity writes a row for each step, and the results of a step's calls right after it.

use super::{Shelf, came_back, doing, edited, failed_tool, printed, stopped, unsuccessful, whole};
use crate::antigravity::parse_rfc3339_to_unix_secs;
use crate::completed_turn::agy_step_text;
use serde_json::Value;
use vapor_proto::home::{LineKind, Live, Moment, MomentKind, Secs};

pub(super) fn take(shelf: &mut Shelf, row: &Value) {
    let step = row["step_index"].as_u64().unwrap_or_default();
    let text = agy_step_text(row).unwrap_or_default();
    shelf.tasks.row(row);
    match row["type"].as_str().unwrap_or_default() {
        "USER_INPUT" => {
            // Its steps were for the request before.
            shelf.calls.stop();
            shelf.list = None;
            // The client adds facts of its own around the person's words.
            let asked = text.split_once("<USER_REQUEST>").map_or(text, |cut| cut.1);
            let asked = asked
                .split_once("</USER_REQUEST>")
                .map_or(asked, |cut| cut.0);
            shelf.words(MomentKind::Asked, asked);
        }
        "PLANNER_RESPONSE" => {
            shelf.words(MomentKind::Said, text);
            // The agent has the results of all calls that it made before.
            shelf.calls.stop();
            let calls = row["tool_calls"].as_array().into_iter().flatten();
            for (n, made) in calls.enumerate() {
                let result = step.wrapping_add(n as u64 + 1).to_string();
                shelf.calls.begin(&result, does(made), shelf.now);
                if made["name"] == "update_steps" {
                    shelf.list = list(&made["args"]["steps"]);
                }
                call(shelf, &result, made);
            }
        }
        _ => {
            let status = row["status"].as_str().unwrap_or_default();
            let finished = matches!(
                status,
                "DONE" | "ERROR" | "FAILED" | "CANCELED" | "CANCELLED" | "INTERRUPTED" | "HALTED"
            );
            let step = step.to_string();
            // What still runs goes on in the background, and the agent doesn't wait for it.
            if finished || status == "RUNNING" {
                shelf.calls.end(&step, completed(text).unwrap_or(shelf.now));
            }
            if let Some(moment) = shelf.result(&step, finished) {
                result(moment, row, text);
            }
        }
    }
}

/// What a call does, for the line under its session. A tool that isn't here says nothing about
/// the work, such as the one that asks the person.
fn does(call: &Value) -> Option<String> {
    let args = &call["args"];
    let file = |verb| Some(doing::file(verb, args["Path"].as_str()));
    match call["name"].as_str()? {
        "run_command" => {
            let script = args["CommandLine"].as_str();
            Some(doing::command(script.unwrap_or_default()))
        }
        "read_file" => file("Reading"),
        "edit_file" => file("Editing"),
        "write_file" => file("Writing"),
        "search_web" => Some("Searching the web".into()),
        _ => None,
    }
}

/// How far the agent is in its own list of steps, counted as the client does above its prompt.
/// The list says nothing any more once no step is open.
fn list(steps: &Value) -> Option<Live> {
    let steps = steps.as_array()?;
    let are = |states: &[&str]| {
        let is = |step: &&Value| states.contains(&step["status"].as_str().unwrap_or_default());
        steps.iter().filter(is).count() as u32
    };
    (are(&["pending", "in_progress"]) > 0).then(|| Live::Steps {
        name: "Steps".into(),
        done: are(&["done"]),
        of: steps.len() as u32,
    })
}

/// A result has its times above it.
fn completed(text: &str) -> Option<Secs> {
    let mut lines = text.lines().take(2);
    lines.find_map(|line| parse_rfc3339_to_unix_secs(line.strip_prefix("Completed At: ")?))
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
