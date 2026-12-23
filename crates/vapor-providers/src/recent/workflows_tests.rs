// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Made-up runs, in the forms that Claude Code 2.1.357 writes.

use super::*;
use crate::claude_usage::{TestDir, test_dir};
use serde_json::json;
use std::fs::OpenOptions;
use std::io::Write;

const RUN: &str = "wf_0a1b2c3d-4e5";
const SECOND: Duration = Duration::from_secs(1);

/// A conversation in a folder of its own.
struct Bench {
    home: TestDir,
    runs: Runs,
    told: Told,
}

fn add(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = OpenOptions::new();
    let mut file = file.create(true).append(true).open(path).unwrap();
    file.write_all(text.as_bytes()).unwrap();
}

/// The agents with these numbers begin, are done, or fail.
fn agents(says: &str, numbers: std::ops::Range<u32>) -> String {
    let row = |n| {
        format!(
            "{{\"type\":\"{says}\",\"key\":\"k{n}\",\"agentId\":\"a{n}\",\"label\":\"Sort\"}}\n"
        )
    };
    numbers.map(row).collect()
}

impl Bench {
    fn new() -> Self {
        let home = test_dir();
        let runs = Runs::new(&home.join("talk.jsonl"));
        add(&home.join("talk.jsonl"), "");
        Self {
            home,
            runs,
            told: Told::default(),
        }
    }

    fn folder(&self, run: &str) -> PathBuf {
        self.home.join("talk/subagents/workflows").join(run)
    }

    /// A run begins with these rows in its journal.
    fn begins(&mut self, run: &str, rows: &str) {
        self.writes(run, "{\"type\":\"launched\",\"inputSha256\":\"0a\"}\n");
        self.writes(run, rows);
        self.runs.look(SystemTime::now()).unwrap();
    }

    fn writes(&self, run: &str, rows: &str) {
        add(&self.folder(run).join("journal.jsonl"), rows);
    }

    fn says(&self, row: Value) {
        add(&self.home.join("talk.jsonl"), &format!("{row}\n"));
    }

    /// What the line says this long after now.
    fn after(&mut self, time: Duration) -> Vec<String> {
        let (record, now) = (self.home.join("talk.jsonl"), SystemTime::now() + time);
        let steps = self.runs.steps(&record, &mut self.told, now);
        let steps = steps.into_iter().map(|step| match step {
            Live::Steps { name, done, of } => format!("{name} {done}/{of}"),
            other => panic!("{other:?}"),
        });
        steps.collect()
    }

    fn reads(&mut self) -> Vec<String> {
        self.after(2 * SECOND)
    }
}

/// The row that comes back when a workflow begins.
fn launch(run: &str, name: &str, id: &str) -> Value {
    let said = json!([{"type": "tool_result", "tool_use_id": "t1", "content": "It runs."}]);
    json!({"type": "user", "message": {"role": "user", "content": said},
           "toolUseResult": {"status": "async_launched", "runId": run, "taskId": id,
                             "taskType": "local_workflow", "workflowName": name}})
}

/// The row that names it again while it goes on.
fn goes_on(run: &str, name: &str, id: &str) -> Value {
    json!({"type": "attachment", "attachment": {
        "type": "task_status", "taskId": id, "taskType": "local_workflow", "status": "running",
        "workflow": {"runId": run, "name": name}}})
}

fn note(id: &str, status: &str) -> Value {
    let text = format!(
        "<task-notification>\n<task-id>{id}</task-id>\n<status>{status}</status>\n\
         </task-notification>"
    );
    json!({"type": "user", "message": {"role": "user", "content": text}})
}

#[test]
fn an_agent_that_failed_is_not_done() {
    let mut a = Bench::new();
    assert_eq!(a.reads(), [""; 0]);
    a.begins(RUN, "");
    assert_eq!(a.reads(), [""; 0]);
    a.writes(RUN, &agents("started", 0..12));
    assert_eq!(a.reads(), ["Workflow 0/12"]);
    a.writes(RUN, &agents("result", 0..9));
    // Only one that the person skipped leaves a row.
    a.writes(RUN, &agents("failed", 9..10));
    assert_eq!(a.reads(), ["Workflow 9/12"]);
    a.writes(RUN, &agents("started", 12..14));
    assert_eq!(a.reads(), ["Workflow 9/14"]);
}

#[test]
fn a_run_has_the_name_that_its_conversation_says() {
    let mut a = Bench::new();
    a.begins(RUN, &agents("started", 0..2));
    a.told.row(&launch(RUN, "sort-menu", "w1"));
    assert_eq!(a.reads(), ["sort-menu 0/2"]);

    for named in [launch, goes_on] {
        // Nobody looked when it began, and much was said since.
        let mut a = Bench::new();
        a.begins(RUN, &agents("started", 0..2));
        a.says(named(RUN, "sort-menu", "w1"));
        a.says(json!({"type": "assistant", "text": "x".repeat(1 << 20)}));
        assert_eq!(a.reads(), ["sort-menu 0/2"]);
    }

    // The conversation is searched once, and the rest comes with its new rows.
    let mut a = Bench::new();
    a.begins(RUN, &agents("started", 0..2));
    assert_eq!(a.reads(), ["Workflow 0/2"]);
    a.says(goes_on(RUN, "hidden", "w1"));
    assert_eq!(a.reads(), ["Workflow 0/2"]);
    a.told.row(&goes_on(RUN, "sort-menu", "w1"));
    assert_eq!(a.reads(), ["sort-menu 0/2"]);

    a.told.row(&goes_on(RUN, "sort-\u{1b}[31mmenu", "w1"));
    assert_eq!(a.reads(), ["sort-[31mmenu 0/2"]);
    a.told.row(&goes_on(RUN, &"long-name-".repeat(9), "w1"));
    assert_eq!(a.reads(), ["long-name-long-name-long-name… 0/2"]);
}

#[test]
fn a_run_ends_with_its_own_file_or_with_a_note() {
    let mut a = Bench::new();
    a.begins(RUN, &agents("started", 0..2));
    a.told.row(&launch(RUN, "sort-menu", "w1"));
    // Another one ended.
    a.told.row(&note("w2", "completed"));
    assert_eq!(a.reads(), ["sort-menu 0/2"]);
    add(&a.home.join(format!("talk/workflows/{RUN}.json")), "{}");
    assert_eq!(a.reads(), [""; 0]);

    // A client that comes back says which ones were lost with the one before it.
    let mut a = Bench::new();
    a.begins(RUN, &agents("started", 0..2));
    a.told.row(&launch(RUN, "sort-menu", "w1"));
    a.told.row(&note("w1", "stopped"));
    assert_eq!(a.reads(), [""; 0]);

    let mut a = Bench::new();
    a.begins(RUN, &agents("started", 0..2));
    a.says(launch(RUN, "sort-menu", "w1"));
    a.says(note("w1", "stopped"));
    assert_eq!(a.reads(), [""; 0]);
}

#[test]
fn a_run_that_its_client_left_behind_goes_when_nothing_changes_any_more() {
    let mut a = Bench::new();
    a.begins(RUN, &agents("started", 0..2));
    assert_eq!(a.after(SILENT - 5 * SECOND), ["Workflow 0/2"]);
    assert_eq!(a.after(SILENT + 5 * SECOND), [""; 0]);

    // An agent works, and the journal rests.
    let agent = a.folder(RUN).join("agent-a1.jsonl");
    add(&agent, "{}\n");
    let file = OpenOptions::new().append(true).open(agent).unwrap();
    file.set_modified(SystemTime::now() + SILENT).unwrap();
    assert_eq!(a.after(SILENT + 5 * SECOND), [""; 0]);
    assert_eq!(a.after(SILENT + 20 * SECOND), ["Workflow 0/2"]);
}

#[test]
fn a_run_shows_after_a_second() {
    let mut a = Bench::new();
    a.begins(RUN, &agents("started", 0..2));
    assert_eq!(a.after(Duration::ZERO), [""; 0]);
    assert_eq!(a.after(SECOND), ["Workflow 0/2"]);
}

#[test]
fn a_row_counts_when_it_is_whole() {
    let mut a = Bench::new();
    let rows = agents("started", 0..2);
    let (begin, end) = rows.split_at(rows.len() - 9);
    a.begins(RUN, begin);
    assert_eq!(a.reads(), ["Workflow 0/1"]);
    a.writes(RUN, end);
    assert_eq!(a.reads(), ["Workflow 0/2"]);

    // What an agent said can be long, and can look like another row.
    let quoted = agents("started", 5..6).replace('\n', "").repeat(9_000);
    let quoted = json!(quoted);
    let row =
        format!("{{\"type\":\"result\",\"key\":\"k0\",\"agentId\":\"a0\",\"result\":{quoted}}}\n");
    a.writes(RUN, &row);
    assert_eq!(a.reads(), ["Workflow 1/2"]);
    a.writes(
        RUN,
        "[]\n\n{\"type\":\"result\"}\n{\"type\":\"result\",\"agentId\":7}\n",
    );
    assert_eq!(a.reads(), ["Workflow 1/2"]);

    // Somebody wrote it anew.
    let journal = a.folder(RUN).join("journal.jsonl");
    fs::write(journal, agents("started", 0..1)).unwrap();
    assert_eq!(a.reads(), ["Workflow 0/1"]);
}

#[test]
fn a_line_names_the_oldest_runs() {
    let mut a = Bench::new();
    for n in 0..MOST as u32 + 1 {
        let run = format!("wf_{n}");
        a.begins(&run, &agents("started", 0..n + 1));
        a.told
            .row(&launch(&run, &format!("step-{n}"), &format!("w{n}")));
    }
    let first = ["step-0 0/1", "step-1 0/2", "step-2 0/3", "step-3 0/4"];
    assert_eq!(a.reads(), first);
    a.told.row(&note("w1", "completed"));
    let then = ["step-0 0/1", "step-2 0/3", "step-3 0/4", "step-4 0/5"];
    assert_eq!(a.reads(), then);
}
