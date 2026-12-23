// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Antigravity writes a row for each step, and the results of a step's calls right after it.

use super::{Shelf, came_back, edited, printed};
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
            if let Some(moment) = shelf.result(&step.to_string()) {
                result(moment, row, text);
            }
        }
    }
}

fn call(shelf: &mut Shelf, id: &str, call: &Value) {
    let args = &call["args"];
    let path = shelf.file(&words(&args["Path"]));
    match call["name"].as_str().unwrap_or_default() {
        "run_command" => shelf.add(id, MomentKind::Ran, &words(&args["CommandLine"])),
        "read_file" => shelf.add(id, MomentKind::Read, &path),
        "edit_file" => {
            let one = std::slice::from_ref(args);
            let edits = args["Edits"].as_array().map_or(one, |edits| &edits[..]);
            let edits = edits
                .iter()
                .map(|edit| [&edit["Target"], &edit["Replacement"]]);
            let edits: Vec<_> = edits.map(|edit| edit.map(words)).collect();
            let entry = shelf.add(id, MomentKind::Edited, &path);
            let lines = edits.iter().flat_map(|[old, new]| replaced(old, new));
            edited(&mut entry.moment, lines);
            entry.open = true;
            entry
        }
        "write_file" => {
            let content = words(&args["Content"]);
            let entry = shelf.add(id, MomentKind::Edited, &path);
            let lines = content.lines().map(|line| (LineKind::Added, line));
            edited(&mut entry.moment, lines);
            // Nothing says how many lines the file had before.
            if args["Overwrite"] == true {
                (entry.moment.added, entry.moment.removed) = (None, None);
            }
            entry.open = true;
            entry
        }
        name => shelf.used(id, name, args),
    };
}

/// The shorter one of the two records keeps each argument as JSON inside a string.
fn words(arg: &Value) -> String {
    let text = arg.as_str().unwrap_or_default();
    serde_json::from_str(text).unwrap_or_else(|_| text.to_owned())
}

/// The lines that went and came, without the ones that both texts begin and end with. An agent
/// repeats those to say where the edit belongs.
fn replaced<'a>(old: &'a str, new: &'a str) -> Vec<(LineKind, &'a str)> {
    let mut old: Vec<_> = old.lines().collect();
    let mut new: Vec<_> = new.lines().collect();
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

fn result(moment: &mut Moment, row: &Value, text: &str) {
    if row["status"] != "DONE" && row["status"] != "RUNNING" {
        (moment.added, moment.removed) = (None, None);
        return came_back(moment, unframed(text), LineKind::Failed);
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
        MomentKind::Used => came_back(moment, unframed(text), LineKind::Plain),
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
