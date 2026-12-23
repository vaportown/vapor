// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The commands that Antigravity left running in the background.
//!
//! Its record says when one goes there, and has a message when one ends. A number of only the
//! latest ones would be wrong, so a record is searched from its beginning once.

use super::tail::{LIMIT, rows_with};
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;

const BEGINS: &str = "background task with task id: ";
/// Every row that says something about a task has one of these.
const NAMED: [&str; 4] = [BEGINS, "Task id ", "manage_task", "tasks have been stopped"];

#[derive(Default)]
pub(super) struct Tasks {
    open: HashSet<String>,
    /// Whether the search had room for the whole record. Nothing before it.
    whole: Option<bool>,
}

impl Tasks {
    /// How many run, or none when nobody can say.
    pub(super) fn count(&mut self, path: &Path) -> u32 {
        // Rows that were read already say the same again, in the same order.
        let whole = self.whole.unwrap_or_else(|| {
            let fits = path.metadata().is_ok_and(|file| file.len() <= LIMIT);
            fits && rows_with(path, &NAMED, |row| self.row(row)).is_ok()
        });
        self.whole = Some(whole);
        if whole { self.open.len() as u32 } else { 0 }
    }

    pub(super) fn row(&mut self, row: &Value) {
        let text = row["content"].as_str().unwrap_or_default();
        match row["type"].as_str().unwrap_or_default() {
            "GENERIC" if row["status"] == "RUNNING" => {
                let id = text.split_once(BEGINS).map(|(_, rest)| rest);
                let id = id.and_then(|rest| rest.split_whitespace().next());
                self.open.extend(id.map(str::to_owned));
            }
            "SYSTEM_MESSAGE" => {
                let Some((sender, said)) = message(text) else {
                    return;
                };
                let all = said.starts_with("[Notice] All your ")
                    && said.contains("background tasks have been stopped");
                if all && sender == "system" {
                    self.open.clear();
                } else if said.starts_with(&format!("Task id \"{sender}\" ")) {
                    self.open.remove(sender);
                }
            }
            "PLANNER_RESPONSE" => {
                for call in row["tool_calls"].as_array().into_iter().flatten() {
                    let args = &call["args"];
                    if call["name"] == "manage_task" && args["Action"] == "kill" {
                        self.open
                            .remove(args["TaskId"].as_str().unwrap_or_default());
                    }
                }
            }
            _ => {}
        }
    }
}

/// Who sent a message, and what it says. The sender of a task's message is the task.
fn message(text: &str) -> Option<(&str, &str)> {
    let (_, text) = text.split_once("\n<SYSTEM_MESSAGE>\n")?;
    let (head, said) = text.split_once(" content=")?;
    let (_, sender) = head.split_once(" sender=")?;
    Some((sender.split(' ').next()?, said))
}
