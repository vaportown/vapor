// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Every conversation here is made up, in the forms that the clients write. What nobody may see
//! has the word "hidden" in it.

use super::tail::ENOUGH;
use super::*;
use crate::claude_usage::{TestDir, test_dir};
use proptest::prelude::*;
use proptest::sample::Index;
use serde_json::json;
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};

const ID: &str = "01a29d31-8d00-7000-8000-000000000001";
const CLIENTS: [ProviderKind; 3] = [
    ProviderKind::Claude,
    ProviderKind::Codex,
    ProviderKind::Antigravity,
];

/// A conversation in a home folder of its own.
struct Bench {
    home: TestDir,
    path: PathBuf,
    record: Record,
}

impl Bench {
    fn new(provider: ProviderKind) -> Self {
        let home = test_dir();
        let path = home.join(match provider {
            ProviderKind::Grok => unreachable!("JSONL clients only"),
            ProviderKind::Claude => format!(".claude/projects/-work-app/{ID}.jsonl"),
            ProviderKind::Codex => {
                format!(".codex/sessions/2026/12/22/rollout-2026-12-22T10-00-00-{ID}.jsonl")
            }
            ProviderKind::Antigravity => {
                let logs = ".system_generated/logs/transcript_full.jsonl";
                format!(".gemini/antigravity-cli/brain/{ID}/{logs}")
            }
        });
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        // Antigravity keeps a record with shortened texts beside the full one.
        let short = asks("hidden");
        fs::write(path.with_file_name("transcript.jsonl"), lines(&[short])).unwrap();
        fs::write(&path, "").unwrap();
        let login: AccountRecord = serde_json::from_value(json!({
            "id": format!("{}:1", provider.as_str()), "label": "sam@example.com",
            "provider": provider, "pinned_host": null, "config_dir": null,
            "readiness": "ready", "usage": null, "active_sessions": 0,
            "active_frontier_sessions": 0, "supports_images": true
        }))
        .unwrap();
        let record = Record::find(&login, &home, "/work/app", ID).unwrap();
        Self { home, path, record }
    }

    fn add(&self, bytes: &[u8]) {
        let mut file = OpenOptions::new().append(true).open(&self.path).unwrap();
        file.write_all(bytes).unwrap();
    }

    /// What the record says after another look.
    fn read(&mut self) -> Vec<String> {
        self.record.read(true).unwrap();
        self.record.moments().iter().map(shown).collect()
    }

    /// What it says after three looks, which go back as far as any does.
    fn read_far(&mut self) -> Vec<String> {
        self.read();
        self.read();
        self.read()
    }
}

/// A moment as one text: what happened, how many lines it changed, and what is under it.
fn shown(moment: &Moment) -> String {
    let mark = if moment.open { "Open " } else { "" };
    let mut text = format!("{mark}{:?} {}", moment.kind, moment.text);
    if let (Some(added), Some(removed)) = (moment.added, moment.removed) {
        text += &format!(" +{added} -{removed}");
    }
    for line in &moment.lines {
        let sign = match line.kind {
            LineKind::Plain => ' ',
            LineKind::Added => '+',
            LineKind::Removed => '-',
            LineKind::Failed => '!',
        };
        text += &format!("\n{sign}{}", line.text);
    }
    text
}

fn lines(rows: &[Value]) -> Vec<u8> {
    let rows = rows.iter().map(|row| format!("{row}\n"));
    rows.collect::<String>().into_bytes()
}

fn asks(text: &str) -> Value {
    json!({"type": "user", "timestamp": "2026-12-22T10:00:00.000Z",
           "message": {"role": "user", "content": text}})
}

fn says(block: Value) -> Value {
    json!({"type": "assistant", "message": {"role": "assistant", "content": [block]}})
}

fn calls(id: &str, name: &str, input: Value) -> Value {
    says(json!({"type": "tool_use", "id": id, "name": name, "input": input}))
}

fn back(id: &str, text: &str, full: Value) -> Value {
    let failed = full.is_string();
    let block =
        json!({"type": "tool_result", "tool_use_id": id, "content": text, "is_error": failed});
    json!({"type": "user", "message": {"role": "user", "content": [block]}, "toolUseResult": full})
}

fn with(mut row: Value, key: &str, value: Value) -> Value {
    row[key] = value;
    row
}

// [queue.unsure] The first line of a block can be an indented example.
// Keep that indentation all the way from the client to the question check.
#[test]
fn notification_context_preserves_indented_examples_in_assistant_blocks() {
    let code = "    Should I continue with the first option?";
    let mut claude = says(json!({"type":"text","text":code}));
    claude["message"]["stop_reason"] = json!("tool_use");
    let codex = json!({"type":"event_msg","payload":{"type":"item_completed","item":{
        "type":"AgentMessage","phase":"commentary","content":[{"type":"Text","text":code}]
    }}});
    let agy = json!({"type":"PLANNER_RESPONSE","content":code});
    for (client, row, kind) in [
        (ProviderKind::Claude, claude, MomentKind::Update),
        (ProviderKind::Codex, codex, MomentKind::Update),
        (ProviderKind::Antigravity, agy, MomentKind::Said),
    ] {
        let mut bench = Bench::new(client);
        bench.add(&lines(&[row]));
        bench.read();
        let moments = bench.record.moments();
        assert_eq!(moments[0].kind, kind);
        assert_eq!(moments[0].text, code, "{client:?}");
        assert_eq!(vapor_core::question::possible(&moments[0].text), None);
    }
}

// [sessions.open] Codex can resume the same conversation in a new file.
#[test]
fn a_new_rollout_keeps_the_full_reader_and_its_receipt_rules() {
    let words = "x".repeat(TEXT + 1);
    let item = json!({"type":"AgentMessage", "phase":"final_answer","content":[
        {"type":"text","text":words},{"type":"text","text":"    Tests passed."}
    ]});
    let row = json!({"type":"event_msg","payload":{"type":"item_completed","item":item}});
    for (receipt, ending) in [(false, "    Tests passed."), (true, "Tests passed.")] {
        let mut first = Bench::new(ProviderKind::Codex);
        let next = Bench::new(ProviderKind::Codex);
        next.add(&lines(std::slice::from_ref(&row)));
        first.record = if receipt {
            first.record.for_receipt()
        } else {
            first.record.for_detail()
        };
        first.record.rollouts = Some(SystemTime::UNIX_EPOCH);
        first.record.follow_rollout(|| Some(next.record));
        first.read();
        assert_eq!(first.record.moments()[0].text, format!("{words}\n{ending}"));
    }
}

fn claude(home: &Path) -> Vec<Value> {
    let (parse, notes) = ("/work/app/src/parse.rs", home.join("notes.md"));
    let hunk = json!([{"oldStart": 1, "lines": [" same", "-old", "+new", "+more"]}]);
    let typed = json!({"type": "queued_command", "prompt": "And the docs", "commandMode": "prompt",
                       "origin": {"kind": "human"}});
    let told = with(typed.clone(), "origin", json!({"kind": "peer"}));
    let skill = "<command-message>review</command-message>\n<command-name>/review</command-name>\n\
                 <command-args>12</command-args>";
    vec![
        asks("Fix the parser"),
        with(asks("hidden"), "origin", json!({"kind": "peer"})),
        with(asks("hidden"), "isMeta", json!(true)),
        with(asks("hidden"), "isSidechain", json!(true)),
        asks("Vapor: hidden"),
        asks("[Request interrupted by user for tool use] hidden"),
        says(json!({"type": "thinking", "thinking": "hidden", "signature": "hidden"})),
        says(json!({"type": "redacted_thinking", "data": "hidden"})),
        says(json!({"type": "text", "text": "I read it first."})),
        calls("1", "Read", json!({"file_path": parse})),
        back("1", "fn parse() {}", json!({"type": "text"})),
        calls(
            "2",
            "Bash",
            json!({"command": "cargo test", "description": "Test"}),
        ),
        back(
            "2",
            "one",
            json!({"stdout": "one\ntwo", "stderr": "three", "isImage": false}),
        ),
        calls("3", "Bash", json!({"command": "cargo run"})),
        back("3", "Exit code 101\nno luck", json!("Error: Exit code 101")),
        calls(
            "4",
            "Edit",
            json!({"file_path": parse, "old_string": "old"}),
        ),
        back("4", "Updated.", json!({"structuredPatch": hunk})),
        calls(
            "5",
            "Write",
            json!({"file_path": notes, "content": "a\nb\n"}),
        ),
        back(
            "5",
            "Created.",
            json!({"type": "create", "content": "a\nb\n", "structuredPatch": []}),
        ),
        calls("6", "Bash", json!({"command": "make tables"})),
        back(
            "6",
            "",
            json!({"stdout": "", "stderr": "", "bashEditDiff": {
                "files": [{"filePath": "/work/app/src/table.rs", "hunks": hunk}], "screened": false
            }}),
        ),
        calls(
            "7",
            "mcp__tracker__find_issue",
            json!({"limit": 3, "query": "crash"}),
        ),
        back("7", "None open", json!([])),
        json!({"type": "attachment", "attachment": typed}),
        json!({"type": "attachment", "attachment": with(told, "prompt", json!("hidden"))}),
        asks(skill),
        calls("8", "Bash", json!({"command": "sleep 9"})),
    ]
}

fn codex(_: &Path) -> Vec<Value> {
    let item = |item: Value| {
        json!({"type": "event_msg", "timestamp": "2026-12-22T10:00:00.000Z",
               "payload": {"type": "item_completed", "item": item}})
    };
    let ran = |script: &str, output: &str, code: i64, parsed: Value| {
        item(
            json!({"type": "CommandExecution", "command": ["/bin/zsh", "-lc", script],
                    "parsed_cmd": [parsed], "aggregated_output": output, "exit_code": code}),
        )
    };
    let read = json!({"type": "read", "cmd": "cat src/parse.rs", "path": "src/parse.rs"});
    let other = json!({"type": "unknown", "cmd": "cargo test"});
    let patch = "@@ -1,2 +1,3 @@\n same\n-old\n+new\n+more\n";
    vec![
        item(json!({"type": "UserMessage", "content": [
            {"type": "text", "text": "<environment_context>hidden</environment_context>"},
            {"type": "text", "text": "Fix the parser"}]})),
        json!({"type": "response_item", "payload": {"type": "message", "role": "user",
               "content": [{"type": "input_text", "text": "hidden"}]}}),
        item(
            json!({"type": "Reasoning", "summary_text": ["Checking the parser"], "raw_content": ["hidden"]}),
        ),
        json!({"type": "event_msg", "payload": {"type": "agent_reasoning", "text": "hidden"}}),
        item(json!({"type": "AgentMessage", "content": [
            {"type": "Text", "text": "I read it first."}]})),
        item(json!({"type": "Plan", "text": "Then I test it."})),
        ran("cat src/parse.rs", "fn parse() {}", 0, read),
        ran("cargo test", "one\ntwo\n", 0, other.clone()),
        ran("false", "", 3, other),
        item(
            json!({"type": "FileChange", "status": "completed", "changes": {
            "/work/app/src/a.rs": {"type": "add", "content": "a\nb\n"},
            "/work/app/src/b.rs": {"type": "delete", "content": "x\n"},
            "/work/app/src/c.rs": {"type": "update", "unified_diff": patch}}}),
        ),
        item(
            json!({"type": "FileChange", "status": "declined", "changes": {
            "/work/app/refused.rs": {"type": "add", "content": "hidden\n"}}}),
        ),
        item(
            json!({"type": "FileChange", "status": "failed", "changes": {
            "/work/app/failed.rs": {"type": "delete", "content": "hidden\n"}}}),
        ),
        item(
            json!({"type": "FileChange", "status": "in_progress", "changes": {
            "/work/app/hidden.rs": {"type": "add", "content": "hidden\n"}}}),
        ),
        item(json!({"type": "ImageView", "path": "file:///work/app/a%20b.png"})),
        item(
            json!({"type": "McpToolCall", "server": "tracker", "tool": "find_issue",
                    "arguments": {"query": "crash"},
                    "result": {"content": [{"type": "text", "text": "None open"}]}}),
        ),
        item(
            json!({"type": "McpToolCall", "server": "tracker", "tool": "close",
                    "arguments": {}, "error": {"message": "No such issue"}}),
        ),
        item(json!({"type": "Extension", "kind": "web.search", "query": "parsers"})),
    ]
}

fn antigravity(_: &Path) -> Vec<Value> {
    let times = "Created At: 2026-12-22T10:00:00Z\nCompleted At: 2026-12-22T10:00:01Z\n";
    let step = |n: u64, kind: &str, status: &str, text: &str, calls: Value| {
        json!({"step_index": n, "type": kind, "status": status, "content": text,
               "created_at": "2026-12-22T10:00:00Z", "thinking": "hidden", "tool_calls": calls})
    };
    let plans = |n, text: &str, calls| step(n, "PLANNER_RESPONSE", "DONE", text, calls);
    let back = |n, status: &str, text: &str| {
        step(n, "GENERIC", status, &format!("{times}{text}"), json!([]))
    };
    let call = |name: &str, args: Value| json!({"name": name, "args": args});
    let edit = |key: &str, value: Value| {
        call(
            "edit_file",
            with(json!({"Path": "/work/app/src/parse.rs"}), key, value),
        )
    };
    let asked = "<USER_REQUEST>\nFix the parser\n</USER_REQUEST>\n<METADATA>hidden</METADATA>";
    let (old, new) = ("same\nold\nend", "same\nnew\nmore\nend");
    let one = with(
        edit("Target", json!(old))["args"].clone(),
        "Replacement",
        json!(new),
    );
    let both = json!([{"Target": "a", "Replacement": "b"}, {"Target": "", "Replacement": "c"}]);
    let write = |over: bool| {
        let args = json!({"Path": "/work/app/new.md", "Content": "a\nb\n", "Overwrite": over});
        call("write_file", args)
    };
    let ran = |script: &str| call("run_command", json!({"CommandLine": script}));
    vec![
        step(0, "USER_INPUT", "DONE", asked, json!([])),
        plans(
            1,
            "I read it first.",
            json!([
                call("read_file", json!({"Path": "/work/app/src/parse.rs"})),
                ran("cargo test")
            ]),
        ),
        back(2, "DONE", "fn parse() {}"),
        back(
            3,
            "DONE",
            "Command exited with code 0.\nCommand output:\none\ntwo\n",
        ),
        plans(4, "", json!([ran("false")])),
        back(
            5,
            "DONE",
            "Command exited with code 3.\nNo output from the command.",
        ),
        plans(6, "", json!([call("edit_file", one), edit("Edits", both)])),
        back(7, "DONE", "Edited."),
        back(8, "CANCELED", "Step was canceled"),
        plans(9, "", json!([write(false), write(true)])),
        back(10, "DONE", "Written."),
        back(11, "DONE", "Written."),
        plans(
            12,
            "",
            json!([call("search_web", json!({"query": "parsers"}))]),
        ),
        back(13, "DONE", "Two results"),
        // Nobody has allowed this one so far.
        plans(14, "", json!([edit("Target", json!("hidden"))])),
        back(15, "RUNNING", ""),
        plans(16, "", json!([write(false)])),
        back(17, "ERROR", ""),
    ]
}

fn rows(client: ProviderKind, home: &Path) -> Vec<Value> {
    match client {
        ProviderKind::Grok => unreachable!("JSONL clients only"),
        ProviderKind::Claude => claude(home),
        ProviderKind::Codex => codex(home),
        ProviderKind::Antigravity => antigravity(home),
    }
}

fn told(client: ProviderKind) -> Vec<String> {
    let mut bench = Bench::new(client);
    bench.add(&lines(&rows(client, &bench.home)));
    bench.read()
}

#[test]
fn claude_code_tells_what_it_did() {
    let expected = [
        "Asked Fix the parser",
        "Said I read it first.",
        "Read src/parse.rs",
        "Ran cargo test\n one\n two\n three",
        "Ran cargo run\n!Exit code 101\n!no luck",
        "Edited src/parse.rs +2 -1\n-old\n+new\n+more",
        "Edited ~/notes.md +2 -0\n+a\n+b",
        "Ran make tables",
        "Edited src/table.rs +2 -1\n-old\n+new\n+more",
        "Used tracker find_issue crash\n None open",
        "Asked And the docs",
        "Asked /review 12",
        "Open Ran sleep 9",
    ];
    assert_eq!(told(ProviderKind::Claude), expected);
}

#[test]
fn claude_waits_for_permission_and_keeps_refusal_instructions_out_of_the_preview() {
    let mut bench = Bench::new(ProviderKind::Claude);
    bench.add(&lines(&[
        calls("1", "Bash", json!({"command": "make report"})),
        calls("2", "PowerShell", json!({"command": "make index"})),
    ]));
    assert_eq!(
        bench.read(),
        ["Open Ran make report", "Open Ran make index"]
    );
    bench.add(&lines(&[
        back("2", "hidden", json!("User rejected tool use")),
        back(
            "1",
            "The user doesn't want to proceed with this tool use. hidden",
            Value::Null,
        ),
    ]));
    assert_eq!(
        bench.read(),
        [
            "Used Command make report\n!refused",
            "Used Command make index\n!refused",
        ]
    );
}

#[test]
fn codex_distinguishes_declined_commands_from_failed_exits() {
    let mut bench = Bench::new(ProviderKind::Codex);
    let command = |status: &str, code: Value| {
        json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {
            "type": "CommandExecution", "status": status, "command": ["sh", "-c", "cat notes"],
            "parsed_cmd": [{"type": "read", "path": "notes"}], "exit_code": code}}})
    };
    bench.add(&lines(&[
        json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {
            "type": "CommandExecution", "status": "declined", "command": ["make", "report"],
            "aggregated_output": "hidden"}}}),
        command("declined", Value::Null),
        command("in_progress", Value::Null),
        command("unknown", Value::Null),
        command("failed", Value::Null),
        command("failed", json!(2)),
        command("completed", json!(0)),
    ]));
    assert_eq!(
        bench.read(),
        [
            "Used Command make report\n!refused",
            "Used Command cat notes\n!refused",
            "Used Command cat notes\n!failed",
            "Ran cat notes\n!Exit code 2",
            "Read notes",
        ]
    );
}

/// In the forms that the client writes. The person refused the first command. The second one ran
/// until the turn was stopped.
#[test]
fn antigravity_tells_a_refused_command_from_a_stopped_one() {
    let call = |cmd: &str| json!({"name": "run_command", "args": {"CommandLine": cmd}});
    let result = |step: u64, status: &str, text: &str| json!({"type": "GENERIC", "step_index": step, "status": status, "content": text});
    let refused = "Created At: 2026-12-22T10:00:00Z\nCompleted At: 2026-12-22T10:00:09Z\n\
        Encountered error in step execution: permission check failed for command \"make report\": \
        user denied permission to run command: make report.";
    let stopped = "Created At: 2026-12-22T10:00:00Z\nCompleted At: 2026-12-22T10:02:21Z\n\
        Step was canceled";
    let mut bench = Bench::new(ProviderKind::Antigravity);
    bench.add(&lines(&[
        json!({"type": "PLANNER_RESPONSE", "step_index": 1, "status": "DONE",
            "tool_calls": [call("make report"), call("make deploy")]}),
        result(2, "WAITING", ""),
    ]));
    assert_eq!(
        bench.read(),
        ["Open Ran make report", "Open Ran make deploy"]
    );
    bench.add(&lines(&[
        result(2, "ERROR", refused),
        result(3, "CANCELED", stopped),
    ]));
    assert_eq!(
        bench.read(),
        [
            "Used Command make report\n!refused",
            "Ran make deploy\n Stopped while it ran",
        ]
    );
}

#[test]
fn antigravity_keeps_only_the_last_error_line_and_hides_refusal_instructions() {
    let edit = json!({"name": "edit_file", "args": {
        "Path": "/work/app/src/parse.rs", "Target": "old", "Replacement": "new"
    }});
    let run = json!({"name": "run_command", "args": {"CommandLine": "make test"}});
    let error = |step: u64, text: &str| {
        json!({"type": "GENERIC", "step_index": step, "status": "ERROR",
               "content": format!("Created At: 2026-12-22T10:00:00Z\n{text}\n")})
    };
    let mut bench = Bench::new(ProviderKind::Antigravity);
    bench.add(&lines(&[
        json!({"type": "PLANNER_RESPONSE", "step_index": 1, "status": "DONE",
               "tool_calls": [edit, run, run, edit]}),
        error(
            2,
            "Encountered error in step execution: target content not found in file",
        ),
        error(
            3,
            "Command output:\nEncountered error in step execution: command timed out",
        ),
        error(
            4,
            "Encountered error in step execution: permission check failed for command \
                  \"make test\": user denied permission to run command:\nmake test\n\
                  Do not attempt to circumvent this denial",
        ),
        error(5, "Encountered error in step execution: "),
    ]));
    assert_eq!(
        bench.read(),
        [
            "Used Edit src/parse.rs\n!target content not found in file",
            "Used Command make test\n!command timed out",
            "Used Command make test\n!refused",
            "Used Edit src/parse.rs\n!failed",
        ]
    );
}

/// Claude Code 2.1.357 begins its answer to a call that was stopped like its answer to a refused
/// one. Only what follows says that the call ran.
#[test]
fn claude_code_never_calls_a_step_refused_that_was_stopped_while_it_ran() {
    let stopped = "The user doesn't want to proceed with this tool use. The tool use was rejected \
        (eg. if it was a file edit, the new_string was NOT written to the file). STOP what you are \
        doing and wait for the user to tell you how to proceed. Correction to the text above: this \
        call was stopped while running, not refused before it ran. It may have run in part or in \
        full, and its changes may have been written. No permission prompt was involved.";
    let ended = "[Tool call not completed: your task was stopped. The call may have run in part or \
        in full. Run it again only if a later message tells you to continue.]";
    let full = json!("User rejected tool use");
    let mut bench = Bench::new(ProviderKind::Claude);
    bench.add(&lines(&[
        calls("1", "Bash", json!({"command": "make deploy"})),
        back("1", stopped, full.clone()),
        calls("2", "Edit", json!({"file_path": "a.rs"})),
        back("2", stopped, full.clone()),
        calls("3", "Bash", json!({"command": "make tables"})),
        back("3", ended, full),
        // A failed command can print the client's own words.
        calls("4", "Bash", json!({"command": "make test"})),
        back(
            "4",
            "Exit code 1\nstopped while running",
            json!("Error: Exit code 1\nstopped while running"),
        ),
    ]));
    assert_eq!(
        bench.read(),
        [
            "Ran make deploy\n Stopped while it ran",
            "Edited a.rs\n Stopped while it ran",
            "Ran make tables\n Stopped while it ran",
            "Ran make test\n!Exit code 1\n!stopped while running",
        ]
    );
}

/// The client kept these from running. One that ran and failed begins with its exit code.
#[test]
fn claude_code_ran_no_command_that_it_blocked() {
    let blocked = [
        "Permission for this action was denied by the Claude Code auto mode classifier",
        "Permission for this command was denied by a built-in Claude Code safety check",
        "<tool_use_error>Blocked: sleep 600</tool_use_error>",
        "[Tool call skipped: the turn paused before this call ran. Nothing refused it and it had \
            no effects; re-run it if still needed.]",
    ];
    let mut bench = Bench::new(ProviderKind::Claude);
    for (id, text) in blocked.iter().enumerate() {
        let id = id.to_string();
        bench.add(&lines(&[
            calls(&id, "Bash", json!({"command": "make deploy"})),
            back(&id, text, json!(format!("Error: {text}"))),
        ]));
    }
    bench.add(&lines(&[
        calls("skip", "Bash", json!({"command": "make deploy"})),
        back("skip", blocked[3], Value::Null),
    ]));
    assert_eq!(bench.read(), ["Used Command make deploy\n!failed"; 5]);

    let timeout = "Command timed out after 1m";
    let mut bench = Bench::new(ProviderKind::Claude);
    bench.add(&lines(&[
        calls("1", "Bash", json!({"command": "make test"})),
        back("1", "Exit code 2", json!("Error: Exit code 2")),
        calls("2", "Bash", json!({"command": "make report"})),
        back("2", timeout, json!(format!("Error: {timeout}"))),
        calls("3", "Bash", json!({"command": "make logs"})),
        back("3", "", json!("Error: Exit code 1")),
    ]));
    assert_eq!(
        bench.read(),
        [
            "Ran make test\n!Exit code 2",
            "Ran make report\n!Command timed out after 1m",
            "Ran make logs\n!Exit code 1",
        ]
    );
}

#[test]
fn claude_waits_for_the_edit_result_and_distinguishes_refusals_from_errors() {
    let mut bench = Bench::new(ProviderKind::Claude);
    bench.add(&lines(&[
        calls("1", "Edit", json!({"file_path": "a.rs"})),
        calls(
            "2",
            "Write",
            json!({"file_path": "b.rs", "content": "hidden"}),
        ),
        calls("3", "NotebookEdit", json!({"notebook_path": "c.ipynb"})),
    ]));
    assert_eq!(
        bench.read(),
        [
            "Open Edited a.rs",
            "Open Edited b.rs",
            "Open Edited c.ipynb"
        ]
    );
    bench.add(&lines(&[
        back("2", "", json!("Error: read only")),
        back("1", "", json!("User rejected tool use")),
        back(
            "3",
            "The user doesn't want to proceed with this tool use. Hidden feedback.",
            Value::Null,
        ),
    ]));
    assert_eq!(
        bench.read(),
        [
            "Used Edit a.rs\n!refused",
            "Used Edit b.rs\n!failed",
            "Used Edit c.ipynb\n!refused",
        ]
    );
}

/// A finished command can have no output, just like one that is still running.
#[test]
fn a_command_is_in_the_record_while_it_runs() {
    let run = json!({"name": "run_command", "args": {"CommandLine": "make deploy"}});
    let asked = [
        (
            ProviderKind::Claude,
            calls("1", "Bash", json!({"command": "make deploy"})),
            back("1", "", json!({"stdout": "", "stderr": ""})),
        ),
        (
            ProviderKind::Antigravity,
            json!({"type": "PLANNER_RESPONSE", "step_index": 1, "status": "DONE",
                "tool_calls": [run]}),
            json!({"type": "GENERIC", "step_index": 2, "status": "DONE",
                "content": "Command exited with code 0.\nNo output from the command."}),
        ),
    ];
    for (client, row, result) in asked {
        let mut bench = Bench::new(client);
        bench.add(&lines(&[row]));
        assert_eq!(bench.read(), ["Open Ran make deploy"], "{client:?}");
        bench.add(&lines(&[result]));
        assert_eq!(bench.read(), ["Ran make deploy"], "{client:?}");
    }
}

#[test]
fn antigravity_shows_the_file_before_it_confirms_the_changes() {
    let mut bench = Bench::new(ProviderKind::Antigravity);
    let edit = json!({"name":"edit_file", "args":{
        "Path":"/work/app/src/parse.rs", "Target":"old", "Replacement":"new"}});
    bench.add(&lines(&[
        json!({"type":"PLANNER_RESPONSE","step_index":1,"status":"DONE","tool_calls":[edit]}),
        json!({"type":"GENERIC","step_index":2,"status":"RUNNING"}),
    ]));
    assert_eq!(bench.read(), ["Open Edited src/parse.rs"]);
    bench.add(&lines(&[
        json!({"type":"GENERIC","step_index":2,"status":"DONE"}),
    ]));
    assert_eq!(bench.read(), ["Edited src/parse.rs +1 -1\n-old\n+new"]);
}

#[test]
fn codex_tells_what_it_did() {
    let expected = [
        "Asked Fix the parser",
        "ReasoningSummary Checking the parser",
        "Said I read it first.",
        "Said Then I test it.",
        "Read src/parse.rs",
        "Ran cargo test\n one\n two",
        "Ran false\n!Exit code 3",
        "Edited src/a.rs +2 -0\n+a\n+b",
        "Edited src/b.rs +0 -1\n-x",
        "Edited src/c.rs +2 -1\n-old\n+new\n+more",
        "Used Edit refused.rs\n!refused",
        "Used Edit failed.rs\n!failed",
        "Read a b.png",
        "Used tracker find_issue crash\n None open",
        "Used tracker close\n!No such issue",
        "Used web.search parsers",
    ];
    assert_eq!(told(ProviderKind::Codex), expected);
}

#[test]
fn antigravity_tells_what_it_did() {
    let expected = [
        "Asked Fix the parser",
        "Said I read it first.",
        "Read src/parse.rs",
        "Ran cargo test\n one\n two",
        "Ran false\n!Exit code 3",
        "Edited src/parse.rs +2 -1\n-old\n+new\n+more",
        "Edited src/parse.rs\n Stopped while it ran",
        "Edited new.md +2 -0\n+a\n+b",
        "Edited new.md\n+a\n+b",
        "Used search_web parsers\n Two results",
        "Open Edited src/parse.rs",
        "Used Edit new.md\n!failed",
    ];
    assert_eq!(told(ProviderKind::Antigravity), expected);
}

#[test]
fn the_first_request_is_the_first_that_the_person_typed() {
    for client in CLIENTS {
        let bench = Bench::new(client);
        assert_eq!(bench.record.first_request(), None);
        assert!(!bench.record.is_used());
        bench.add(&lines(&rows(client, &bench.home)));
        bench.add(&lines(&rows(client, &bench.home)));
        let first = bench.record.first_request();
        assert_eq!(first.as_deref(), Some("Fix the parser"), "{client:?}");
        assert!(bench.record.is_used());
    }
    let bench = Bench::new(ProviderKind::Claude);
    bench.add(b"{half a row\n");
    bench.add(&lines(&[asks("Vapor: The checks passed."), asks("Go on")]));
    assert_eq!(bench.record.first_request().as_deref(), Some("Go on"));
    // Another conversation's words stand at the start of a copy.
    let copied = with(asks("hidden"), "forkedFrom", json!({"sessionId": "one"}));
    let copy = json!({"type": "session_meta", "payload": {"id": ID, "forked_from_id": "one"}});
    for (client, first) in [(ProviderKind::Claude, copied), (ProviderKind::Codex, copy)] {
        let bench = Bench::new(client);
        bench.add(&lines(&[first]));
        bench.add(&lines(&rows(client, &bench.home)));
        assert_eq!(bench.record.first_request(), None, "{client:?}");
        assert!(bench.record.is_used(), "{client:?}");
    }
    // A request with a large picture is too long to read.
    let bench = Bench::new(ProviderKind::Claude);
    bench.add(&lines(&[asks(&"x".repeat(LINE as usize))]));
    assert_eq!(bench.record.first_request(), None);
    assert!(bench.record.is_used());
}

#[test]
fn mission_previews_and_first_requests_begin_with_the_brief_or_task() {
    let chat = "You are the chat of a Vapor mission. The person talks to you here. \
                Vapor starts workers, reads their results, and checks on the mission.";
    let worker = "You are w1, a worker of the Vapor mission \"Parser\". Do the work below \
                  and nothing else. You work in /work/app.\n\n    vapor mission log --result \"TEXT\"";
    let brief = "Check the parser.\n\nThe brief:\n\nKeep the examples.";
    let log = "hidden".repeat(TEXT / 5);
    let restart = "You began this before, and Vapor can't bring that conversation back. \
                   This came after it:";
    let ordinary = "Review this heading.\n\nYour work:\n\nKeep it.";
    for client in CLIENTS {
        let request = |text: &str| match client {
            ProviderKind::Grok => unreachable!("JSONL clients only"),
            ProviderKind::Claude => asks(text),
            ProviderKind::Codex => json!({"type":"event_msg","payload":{
                "type":"item_completed","item":{"type":"UserMessage",
                "content":[{"type":"text","text":text}]}}}),
            ProviderKind::Antigravity => json!({"step_index":0,"type":"USER_INPUT","status":"DONE",
                "content":format!("<USER_REQUEST>\n{text}\n</USER_REQUEST>\n<METADATA>hidden</METADATA>")}),
        };
        for (prompt, expected) in [
            (format!("{chat}\n\nThe brief:\n\n{brief}"), brief),
            (
                format!(
                    "{chat}\n\nThe newest entries of the log:\n\n- w1: {log}\n\nThe brief:\n\n{brief}"
                ),
                brief,
            ),
            (
                format!("{worker}\n\nYour work:\n\nAdd tests."),
                "Add tests.",
            ),
            (
                format!("{worker}\n\nYour work:\n\nAdd tests.\n\n{restart}\n\nRun them."),
                "Add tests.\n\nRun them.",
            ),
            (ordinary.to_owned(), ordinary),
        ] {
            let mut bench = Bench::new(client);
            bench.add(&lines(&[request(&prompt)]));
            assert_eq!(
                bench.record.first_request().as_deref(),
                Some(expected),
                "{client:?}"
            );
            assert_eq!(bench.read(), [format!("Asked {expected}")], "{client:?}");
        }
        // An incomplete opening has no words of the person's own.
        let mut bench = Bench::new(client);
        bench.add(&lines(&[request(chat), request(worker), request("Go on.")]));
        assert_eq!(bench.record.first_request().as_deref(), Some("Go on."));
        assert_eq!(bench.read(), ["Asked Go on."]);
    }
}

#[test]
fn thoughts_and_the_words_of_others_stay_hidden() {
    for client in CLIENTS {
        let text = told(client).join("\n");
        assert!(!text.is_empty() && !text.contains("hidden"), "{text}");
    }
}

#[test]
fn a_moment_has_the_time_of_its_row() {
    let mut bench = Bench::new(ProviderKind::Claude);
    bench.add(&lines(&[asks("Fix the parser")]));
    bench.read();
    let at: Vec<_> = bench.record.moments().iter().map(|it| it.at).collect();
    assert_eq!(at, [1_797_933_600]);
}

#[test]
fn only_the_end_is_read_and_then_only_what_is_new() {
    const HOLE: u64 = 3 << 30;
    let mut bench = Bench::new(ProviderKind::Claude);
    bench.add(&lines(&[asks("The first words")]));
    // A hole takes no room on the disk, and reads as zeros.
    let mut file = OpenOptions::new().write(true).open(&bench.path).unwrap();
    file.set_len(HOLE).unwrap();
    let last = "x".repeat(300);
    let end = lines(&[Value::Null, asks("Old words"), asks(&last)]);
    bench.add(&end);
    let last = format!("Asked {last}");
    assert_eq!(bench.read_far(), ["Asked Old words", &last]);

    // Another look at the old rows would find other words there.
    let old = end.windows(3).position(|part| part == b"Old").unwrap();
    file.seek(SeekFrom::Start(HOLE + old as u64)).unwrap();
    file.write_all(b"New").unwrap();
    bench.add(&lines(&[asks("More words")]));
    assert_eq!(bench.read(), ["Asked Old words", &last, "Asked More words"]);
}

#[test]
fn a_large_append_continues_on_the_next_look_even_if_the_writer_stops() {
    let mut bench = Bench::new(ProviderKind::Claude);
    assert!(bench.read().is_empty());
    bench.add(&lines(&[asks("One")]));
    // A long, malformed line ends just before a valid row that crosses the limit.
    let file = OpenOptions::new().write(true).open(&bench.path).unwrap();
    file.set_len(tail::LIMIT - 10).unwrap();
    bench.add(b"\n");
    bench.add(&lines(&[asks("Two"), asks("Three")]));

    assert_eq!(bench.read(), ["Asked One"]);
    assert_eq!(bench.read(), ["Asked One", "Asked Two", "Asked Three"]);
    assert!(!bench.record.read(true).unwrap());
}

#[test]
fn the_first_looks_go_further_back_until_one_finds_enough() {
    let mut bench = Bench::new(ProviderKind::Claude);
    let long = |size| with(Value::Null, "", json!("x".repeat(size)));
    let old = [asks("One"), long(3 << 20), asks("Two"), long(200 << 10)];
    bench.add(&lines(&old));
    bench.add(&lines(&vec![asks("Three"); ENOUGH - 1]));
    assert_eq!(bench.read().len(), ENOUGH - 1);
    assert!(bench.record.more());
    // The second look finds one more, and that is enough.
    assert_eq!(bench.read()[0], "Asked Two");
    assert!(!bench.record.more() && !bench.record.read(true).unwrap());
}

#[test]
fn a_request_among_tools_does_not_stop_the_search_for_the_previous_answer() {
    let mut bench = Bench::new(ProviderKind::Claude);
    bench.add(&lines(&[
        says(json!({"type":"text", "text":"Both builds passed."})),
        with(Value::Null, "", json!("x".repeat(200 << 10))),
        asks("Check the release."),
    ]));
    let step =
        says(json!({"type":"tool_use","id":"u","name":"Read","input":{"file_path":"lib.rs"}}));
    bench.add(&lines(&vec![step; ENOUGH]));
    assert!(bench.read_far().join(" ").contains("Both builds passed."));
}

#[test]
fn a_look_further_back_is_told_even_when_it_finds_nothing() {
    let mut bench = Bench::new(ProviderKind::Claude);
    let long = with(Value::Null, "", json!("x".repeat(200 << 10)));
    bench.add(&lines(&[long, asks("One")]));
    assert!(bench.record.read(true).unwrap() && bench.record.more());
    assert!(bench.record.read(true).unwrap() && !bench.record.more());
}

#[test]
fn a_look_that_is_not_deep_reads_the_end_and_then_what_is_new() {
    let mut bench = Bench::new(ProviderKind::Claude);
    let long = with(Value::Null, "", json!("x".repeat(200 << 10)));
    bench.add(&lines(&[asks("One"), long, asks("Two")]));
    let look = |bench: &mut Bench| {
        let changed = bench.record.read(false).unwrap();
        (changed, bench.record.moments().len())
    };
    assert_eq!(look(&mut bench), (true, 1));
    assert_eq!(look(&mut bench), (false, 1));
    bench.add(&lines(&[asks("Three")]));
    assert_eq!(look(&mut bench), (true, 2));
    // Somebody opens the preview.
    assert!(bench.record.more());
    assert_eq!(bench.read(), ["Asked One", "Asked Two", "Asked Three"]);
}

/// What the client does, and whether that is over.
fn does(bench: &mut Bench) -> Option<(String, bool)> {
    bench.read();
    let doing = bench.record.doing()?;
    Some((doing.what, doing.ended.is_some()))
}

#[test]
fn what_claude_code_does_is_the_oldest_call_that_runs() {
    let mut bench = Bench::new(ProviderKind::Claude);
    let is = |what: &str, over| Some((what.to_owned(), over));
    bench.add(&lines(&[asks("Fix the parser")]));
    assert_eq!(does(&mut bench), None);
    let read = json!({"file_path": "/work/app/src/parse.rs"});
    bench.add(&lines(&[
        calls("1", "Read", read),
        calls("2", "Bash", json!({"command": "cargo test -p hidden"})),
    ]));
    assert_eq!(does(&mut bench), is("Reading parse.rs", false));
    bench.add(&lines(&[back("1", "", json!({}))]));
    assert_eq!(does(&mut bench), is("cargo test", false));
    // Nobody knows what this one does, so the line stays as it is.
    bench.add(&lines(&[calls("3", "Unknown", json!({"query": "hidden"}))]));
    assert_eq!(does(&mut bench), is("cargo test", false));
    bench.add(&lines(&[back("2", "", json!({}))]));
    assert_eq!(does(&mut bench), is("cargo test", true));
}

#[test]
fn a_call_has_the_times_of_its_rows() {
    let mut bench = Bench::new(ProviderKind::Claude);
    let at = |row, time: &str| with(row, "timestamp", json!(time));
    let call = calls("1", "WebSearch", json!({"query": "hidden"}));
    bench.add(&lines(&[
        at(call, "2026-12-22T10:00:01.900Z"),
        at(back("1", "", json!({})), "2026-12-22T10:00:07.100Z"),
    ]));
    bench.read();
    let doing = Doing {
        what: "Searching the web".into(),
        since: 1_797_933_601,
        ended: Some(1_797_933_607),
    };
    assert_eq!(bench.record.doing(), Some(doing));
}

/// Codex writes an item when it is over, so this is what it did last.
#[test]
fn what_codex_did_last_has_a_name_too() {
    let mut bench = Bench::new(ProviderKind::Codex);
    let mut did = |item: Value| {
        bench.add(&lines(&[
            json!({"type": "event_msg", "timestamp": "2026-12-22T10:00:07.400Z",
                   "payload": {"type": "item_completed", "item": item}}),
        ]));
        bench.read();
        let doing = bench.record.doing();
        doing.map_or_else(String::new, |doing| {
            let ended = doing.ended.expect("it is over");
            format!("{} {}", doing.what, ended - doing.since)
        })
    };
    let ran = |script: &str, parsed: Value| {
        json!({"type": "CommandExecution", "command": ["/bin/zsh", "-lc", script],
               "parsed_cmd": parsed, "status": "completed", "exit_code": 0,
               "duration": {"secs": 6, "nanos": 5}})
    };
    let step = |kind: &str| json!({"type": kind, "cmd": "hidden", "path": "src/parse.rs"});
    assert_eq!(did(json!({"type": "AgentMessage", "content": []})), "");
    // Nobody allowed this one.
    let refused = with(ran("make hidden", json!([])), "status", json!("declined"));
    assert_eq!(did(refused), "");

    let other = json!([step("unknown")]);
    let tests = "cd /work && cargo test -p hidden | tail -n 3";
    assert_eq!(did(ran(tests, other.clone())), "cargo test 6");
    let failed = with(ran("git push hidden", other), "status", json!("failed"));
    assert_eq!(did(with(failed, "exit_code", json!(1))), "git push 6");
    assert_eq!(
        did(ran("cat a b", json!([step("read"), step("read")]))),
        "Reading parse.rs 6"
    );
    let looks = json!([step("search"), step("read"), step("list_files")]);
    assert_eq!(did(ran("rg hidden", looks)), "Searching files 6");
    // Somebody looks at a file and then runs something.
    let both = json!([step("read"), step("unknown")]);
    assert_eq!(did(ran("cat a; make all", both)), "make all 6");

    let patch = |status: &str, changes: Value| json!({"type": "FileChange", "status": status, "changes": changes});
    let (new, old) = (json!({"type": "add"}), json!({"type": "update"}));
    assert_eq!(
        did(patch("completed", json!({"/work/usage.rs": old}))),
        "Editing usage.rs 0"
    );
    assert_eq!(
        did(patch("completed", json!({"/work/new.rs": new}))),
        "Writing new.rs 0"
    );
    let two = json!({"/work/a.rs": new, "/work/b.rs": old});
    assert_eq!(did(patch("completed", two)), "Editing 2 files 0");
    let refused = patch("declined", json!({"/work/hidden.rs": old}));
    assert_eq!(did(refused), "Editing 2 files 0");

    let web = |kind: &str| {
        json!({"type": "Extension", "kind": "web.search",
               "action": {"type": kind, "query": "hidden", "url": "https://hidden.example"}})
    };
    assert_eq!(did(web("search")), "Searching the web 0");
    assert_eq!(did(web("openPage")), "Reading a web page 0");
    let tool = json!({"type": "McpToolCall", "server": "tracker", "tool": "hidden"});
    assert_eq!(did(tool), "Using tracker 0");
    let picture = json!({"type": "ImageView", "path": "file:///work/a%20plan.png"});
    assert_eq!(did(picture), "Reading a plan.png 0");
}

/// The agent's message in Antigravity's record, with what it calls.
fn plans(step: u64, calls: &[(&str, Value)]) -> Value {
    let call = |(name, args): &(&str, Value)| json!({"name": name, "args": args});
    let calls: Vec<_> = calls.iter().map(call).collect();
    json!({"type": "PLANNER_RESPONSE", "step_index": step, "status": "DONE",
           "created_at": "2026-12-22T10:00:00Z", "content": "", "tool_calls": calls})
}

fn came(step: u64, status: &str, text: &str) -> Value {
    json!({"type": "GENERIC", "step_index": step, "status": status, "content": text,
           "created_at": "2026-12-22T10:00:05Z"})
}

#[test]
fn what_antigravity_does_is_in_its_agents_message() {
    let mut bench = Bench::new(ProviderKind::Antigravity);
    let is = |what: &str, over| Some((what.to_owned(), over));
    let read = json!({"Path": "/work/app/src/parse.rs"});
    let run = json!({"CommandLine": "cargo test -p hidden"});
    let both = [("read_file", read), ("run_command", run)];
    bench.add(&lines(&[plans(1, &both)]));
    assert_eq!(does(&mut bench), is("Reading parse.rs", false));
    bench.add(&lines(&[came(2, "DONE", "hidden")]));
    assert_eq!(does(&mut bench), is("cargo test", false));
    // Its row has the time when the command began.
    let times = "Created At: 2026-12-22T10:00:05Z\nCompleted At: 2026-12-22T10:01:00Z\nhidden";
    bench.add(&lines(&[came(3, "DONE", times)]));
    assert_eq!(does(&mut bench), is("cargo test", true));
    let ended = bench.record.doing().unwrap().ended;
    assert_eq!(ended, Some(1_797_933_660));

    let search = [("search_web", json!({"query": "hidden"}))];
    bench.add(&lines(&[plans(4, &search), plans(6, &[])]));
    assert_eq!(does(&mut bench), is("cargo test", true), "the search ended");
    bench.add(&lines(&[plans(
        7,
        &[("write_file", json!({"Path": "a.md"}))],
    )]));
    assert_eq!(does(&mut bench), is("Writing a.md", false));
    // The person stopped it and asks for something else.
    bench.add(&lines(&[
        json!({"type": "USER_INPUT", "step_index": 9, "content": "hidden"}),
    ]));
    assert_eq!(does(&mut bench), is("cargo test", true));
}

/// The client shows the same numbers above its prompt, as `1/4 steps`.
#[test]
fn antigravity_counts_the_steps_of_its_agents_list() {
    let mut bench = Bench::new(ProviderKind::Antigravity);
    let list = |step, states: &[&str]| {
        let one = |state: &&str| json!({"title": "hidden", "status": state});
        let steps: Vec<_> = states.iter().map(one).collect();
        plans(step, &[("update_steps", json!({"steps": steps}))])
    };
    let mut steps = |row: Value| {
        bench.add(&lines(&[row]));
        bench.read();
        bench.record.steps(SystemTime::now())
    };
    let are = |done, of| {
        let name = "Steps".to_owned();
        vec![Live::Steps { name, done, of }]
    };
    let first = ["done", "in_progress", "pending", "skipped"];
    assert_eq!(steps(list(1, &first)), are(1, 4));
    let second = ["done", "done", "in_progress", "skipped"];
    assert_eq!(steps(list(3, &second)), are(2, 4));
    assert_eq!(steps(plans(5, &[])), are(2, 4));
    let last = ["done", "done", "done", "skipped"];
    assert!(steps(list(7, &last)).is_empty());
    // A list that nobody finished was for the request before.
    assert_eq!(steps(list(9, &second)), are(2, 4));
    let asks = json!({"type": "USER_INPUT", "step_index": 11, "content": "hidden"});
    assert!(steps(asks).is_empty());
}

/// A row that says that the call before it goes on in the background.
fn leaves(step: u64, task: u64) -> Value {
    let text = "Tool is running as a background task with task id:";
    came(step, "RUNNING", &format!("{text} {ID}/task-{task}\nhidden"))
}

#[test]
fn antigravity_counts_the_commands_that_it_left_in_the_background() {
    let mut bench = Bench::new(ProviderKind::Antigravity);
    let mut count = |rows: &[Value]| {
        bench.add(&lines(rows));
        bench.read();
        bench.record.beside()
    };
    let says = |sender: &str, text: &str| {
        let head = "The following is a <SYSTEM_MESSAGE> not actually sent by the user.";
        let text = format!("[Message] sender={sender} priority=high content={text}");
        json!({"type": "SYSTEM_MESSAGE", "status": "DONE",
               "content": format!("{head}\n<SYSTEM_MESSAGE>\n{text}\n</SYSTEM_MESSAGE>")})
    };
    let task = |n: u64| format!("{ID}/task-{n}");
    let ends = |n: u64| format!("Task id \"{}\" finished with result: hidden", task(n));
    assert_eq!(count(&[plans(1, &[])]), 0);
    assert_eq!(count(&[leaves(2, 2), leaves(3, 3), leaves(4, 4)]), 3);
    assert_eq!(
        count(&[says(&task(2), "Background command is still running")]),
        3
    );
    // Another agent repeats what it was told.
    assert_eq!(count(&[says("another", &ends(2))]), 3);
    assert_eq!(count(&[says(&task(2), &ends(2))]), 2);
    let kill = json!({"Action": "kill", "TaskId": task(3)});
    assert_eq!(count(&[plans(5, &[("manage_task", kill)])]), 1);
    assert_eq!(count(&[leaves(7, 7)]), 2);
    let all = "[Notice] All your subagents and background tasks have been stopped.";
    assert_eq!(count(&[says("another", all)]), 2);
    assert_eq!(count(&[says("system", all)]), 0);
}

/// A look reads the end of a record, and a command can run since long before.
#[test]
fn a_command_that_began_far_back_is_counted_unless_nobody_can_tell() {
    let mut bench = Bench::new(ProviderKind::Antigravity);
    let words = json!({"type": "PLANNER_RESPONSE", "content": "word ".repeat(100)});
    let long = vec![words; 400];
    bench.add(&lines(&[leaves(2, 2)]));
    bench.add(&lines(&long));
    bench.add(&lines(&[leaves(500, 500)]));
    bench.record.read(false).unwrap();
    assert_eq!(bench.record.beside(), 2);

    // Its beginning is too far back, so any number could be too small.
    let mut bench = Bench::new(ProviderKind::Antigravity);
    let file = OpenOptions::new().write(true).open(&bench.path).unwrap();
    file.set_len(super::tail::LIMIT).unwrap();
    bench.add(&lines(&[json!({}), leaves(2, 2)]));
    bench.record.read(false).unwrap();
    assert_eq!(bench.record.beside(), 0);
}

#[test]
fn agents_that_run_together_are_counted() {
    let mut bench = Bench::new(ProviderKind::Claude);
    let agent = |id: &str| {
        calls(
            id,
            "Agent",
            json!({"description": "hidden", "prompt": "hidden"}),
        )
    };
    bench.add(&lines(&[agent("1"), agent("2"), agent("3")]));
    assert_eq!(does(&mut bench).unwrap().0, "Running 3 agents");
    bench.add(&lines(&[
        back("1", "", json!({})),
        back("3", "", json!({})),
    ]));
    assert_eq!(does(&mut bench).unwrap().0, "Running an agent");
}

/// A client that dies or is stopped writes no result for what it had begun.
#[test]
fn a_call_without_a_result_ends_with_the_next_message_or_request() {
    let message = |id: &str, mut row: Value| {
        row["message"]["id"] = json!(id);
        row
    };
    let call = calls("1", "Bash", json!({"command": "cargo test"}));
    let also = calls("2", "Bash", json!({"command": "cargo fmt"}));
    let text = json!({"type": "text", "text": "I begin again."});
    for (next, runs) in [
        (message("m1", also), true),
        (message("m2", says(text)), false),
        (asks("Go on"), false),
        (asks("[Request interrupted by user for tool use]"), false),
        (with(asks("hidden"), "isSidechain", json!(true)), true),
    ] {
        let mut bench = Bench::new(ProviderKind::Claude);
        bench.add(&lines(&[message("m1", call.clone())]));
        assert_eq!(does(&mut bench).unwrap().0, "cargo test");
        bench.add(&lines(std::slice::from_ref(&next)));
        assert_eq!(does(&mut bench).is_some(), runs, "{next}");
    }
}

#[test]
fn a_half_written_line_waits_for_its_end() {
    let mut bench = Bench::new(ProviderKind::Claude);
    let row = lines(&[asks("Fix the parser")]);
    let (half, rest) = row.split_at(row.len() / 2);
    bench.add(half);
    assert!(!bench.record.read(true).unwrap());
    bench.add(rest);
    assert!(bench.record.read(true).unwrap());
    assert_eq!(bench.read(), ["Asked Fix the parser"]);
    assert!(!bench.record.read(true).unwrap());
}

// [sessions.live] A marker without words completes only a fragment
// from the same message. A tool or an error rules the whole message out.
#[test]
fn only_a_finished_claude_message_supplies_the_reply() {
    let mut bench = Bench::new(ProviderKind::Claude);
    let partial = json!({"type":"assistant","message":{
        "id":"n","stop_reason":null,"content":"First part."}});
    let end = json!({"type":"assistant","message":{
        "id":"n","stop_reason":"end_turn","content":[]}});
    bench.add(&lines(&[asks("Check"), partial.clone()]));
    bench.read();
    assert!(bench.record.last_reply().is_none());
    bench.add(&lines(&[
        with(partial.clone(), "isSidechain", json!(true)),
        end.clone(),
    ]));
    bench.read();
    assert_eq!(bench.record.last_reply().unwrap().text, "First part.");

    let mut different = end.clone();
    different["message"]["id"] = json!("other");
    let mut tool = calls("t", "Read", json!({}));
    tool["message"]["id"] = json!("n");
    let mut more = end.clone();
    more["message"]["content"] = json!("More text");
    for rows in [
        vec![partial.clone(), different],
        vec![partial.clone(), asks("Next"), end],
        vec![tool, more.clone()],
        vec![with(partial, "isApiErrorMessage", json!(true)), more],
        vec![says(json!({"type":"text","text":"Progress"}))],
    ] {
        bench.add(&lines(&[asks("Again")]));
        bench.add(&lines(&rows));
        bench.read();
        assert!(bench.record.last_reply().is_none(), "{rows:?}");
    }
    bench.add(&lines(&[
        json!({"type":"assistant","message":{"id":"old","content":"Finished."}}),
    ]));
    bench.read();
    assert_eq!(bench.record.last_reply().unwrap().text, "Finished.");
}

// [sessions.live] A tile can lose its current answer without gaining a message.
#[test]
fn a_hidden_request_changes_the_preview_without_changing_history() {
    let mut bench = Bench::new(ProviderKind::Claude);
    let answer = json!({"type":"assistant","message":{"id":"one","stop_reason":"end_turn","content":"Sent."}});
    bench.add(&lines(&[asks("Send it"), answer.clone()]));
    let history = bench.read();
    assert!(bench.record.last_reply().is_some());
    assert!(!bench.record.read(true).unwrap());
    bench.add(&lines(&[asks("Vapor: Session messages are waiting.")]));
    assert!(bench.record.read(true).unwrap());
    assert_eq!(bench.read(), history);
    assert!(bench.record.last_reply().is_none());
    assert!(!bench.record.read(true).unwrap());
    bench.add(&lines(&[calls(
        "t",
        "Read",
        json!({"file_path":"Cargo.toml"}),
    )]));
    bench.read();
    assert_eq!(bench.record.recent_turn().start, history.len());
    assert!(!bench.record.recent_turn().answered);
    bench.add(&lines(&[answer]));
    assert!(bench.record.read(true).unwrap());
    assert!(bench.record.last_reply().is_some());
}

// [sessions.live] A long log can retain an earlier answer before the new work.
#[test]
fn a_hidden_request_keeps_its_boundary_through_trimming_and_agent_updates() {
    let mut shelf = Shelf::default();
    shelf.words(MomentKind::Asked, "First");
    shelf.words(MomentKind::Said, "Finished.");
    shelf.agent("a", "First agent", true);
    shelf.now = 123;
    shelf.words(MomentKind::Asked, "Vapor: Session messages are waiting.");
    assert_eq!(shelf.first, 3);
    shelf.agent("a", "First agent", false);
    assert_eq!(shelf.first, 2);
    for _ in 0..2 * MOMENTS {
        shelf.add("", MomentKind::Read, "file");
    }
    shelf.trim();
    assert_eq!(shelf.asked_at, Some(123));
    assert_eq!(shelf.first, 2);
    assert_eq!(shelf.entries[1].moment.kind, MomentKind::Said);
    assert!(
        shelf
            .entries
            .iter()
            .skip(shelf.first)
            .all(|entry| entry.moment.kind != MomentKind::Said)
    );
}

// [sessions.live] A plan belongs to this request but cannot finish the turn.
#[test]
fn a_codex_plan_is_current_without_being_a_final_answer() {
    let mut bench = Bench::new(ProviderKind::Codex);
    let item = |value| json!({"type":"event_msg","payload":{"type":"item_completed","item":value}});
    bench.add(&lines(&[
        item(json!({"type":"UserMessage","content":[{"type":"text","text":"Plan the release"}]})),
        item(json!({"type":"Plan","text":"Run the smoke tests."})),
    ]));
    bench.read();
    assert_eq!(
        bench.record.moments().last().unwrap().text,
        "Run the smoke tests."
    );
    assert!(bench.record.last_reply().is_none());
    assert_eq!(bench.record.recent_turn().start, 0);
    assert!(!bench.record.recent_turn().answered);
}

// [sessions.live] A new request can have no visible item at all.
#[test]
fn codex_turn_boundaries_retire_the_reply_without_showing_hidden_input() {
    let mut bench = Bench::new(ProviderKind::Codex);
    let event = |payload: Value| json!({"type":"event_msg","payload":payload});
    let answer = lines(&[
        event(
            json!({"type":"item_completed","item":{"type":"AgentMessage",
            "phase":"final_answer","content":[{"type":"text","text":"Ready."}]}}),
        ),
        event(json!({"type":"agent_message","message":"Ready."})),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant",
            "phase":"final_answer","content":[{"type":"output_text","text":"Ready."}]}}),
        event(json!({"type":"task_complete","error":null})),
    ]);
    for boundary in [
        event(json!({"type":"task_started"})),
        event(json!({"type":"turn_started"})),
        event(json!({"type":"turn_aborted"})),
        event(json!({"type":"task_aborted"})),
        event(json!({"type":"error"})),
        event(json!({"type":"task_complete","error":"interrupted"})),
        event(json!({"type":"user_message","message":"Hidden"})),
        json!({"type":"response_item","payload":{"type":"message","role":"user",
            "content":[{"type":"input_text","text":"Hidden"}]}}),
    ] {
        bench.add(&answer);
        let visible = bench.read();
        assert_eq!(bench.record.last_reply().unwrap().text, "Ready.");
        bench.add(&lines(std::slice::from_ref(&boundary)));
        assert_eq!(bench.read(), visible);
        assert!(bench.record.last_reply().is_none(), "{boundary}");
    }
}

// [sessions.live] Visible progress and error text can end a record
// without answering the request.
#[test]
fn tool_steps_and_errors_do_not_finish_a_turn_in_the_pane() {
    let mut claude = Bench::new(ProviderKind::Claude);
    let prose = says(json!({"type":"text","text":"Checking the branch."}));
    let mut short = prose.clone();
    short["message"]["stop_reason"] = json!("max_tokens");
    for items in [
        vec![prose.clone(), calls("t1", "Read", json!({}))],
        vec![with(prose, "isApiErrorMessage", json!(true))],
        vec![short],
    ] {
        claude.add(&lines(&items));
        claude.read();
        assert!(claude.record.last_reply().is_none());
    }
    let mut agent = Bench::new(ProviderKind::Antigravity);
    let response = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
        "content":"Checked the branch."});
    for item in [
        with(response.clone(), "function_calls", json!([{"name":"list"}])),
        with(response.clone(), "status", json!("FAILED")),
    ] {
        agent.add(&lines(&[item]));
        agent.read();
        assert!(agent.record.last_reply().is_none());
    }
    agent.add(&lines(&[response]));
    agent.read();
    assert_eq!(
        agent.record.last_reply().unwrap().text,
        "Checked the branch."
    );
}

// [sessions.live]
#[test]
fn unreadable_requests_retire_the_previous_answer() {
    let mut bench = Bench::new(ProviderKind::Claude);
    let mut end = says(json!({"type":"text","text":"Ready."}));
    end["message"]["stop_reason"] = json!("end_turn");
    let answer = lines(&[end]);
    bench.add(&answer);
    bench.read();
    assert_eq!(bench.record.last_reply().unwrap().text, "Ready.");
    bench.add(b"{");
    bench.read();
    assert!(bench.record.last_reply().is_none());
    bench.add(b"bad}\n");
    bench.read();
    assert!(bench.record.last_reply().is_none());
    bench.add(&answer);
    bench.read();
    assert!(bench.record.last_reply().is_some());
    bench.add(&lines(&[asks(&"x".repeat(5 << 20))]));
    bench.read();
    assert!(bench.record.last_reply().is_none());
}

#[test]
fn broken_and_huge_lines_are_passed_over() {
    let mut bench = Bench::new(ProviderKind::Claude);
    bench.add(&lines(&[asks("One")]));
    bench.add(b"{\"type\":\"user\",\"mess\nnull\n[1]\n\xff\xfe\n\n");
    let huge = lines(&[asks(&"x".repeat(5 << 20))]);
    let (most, rest) = huge.split_at(huge.len() - 9);
    bench.add(most);
    assert_eq!(bench.read_far(), ["Asked One"]);
    bench.add(rest);
    bench.add(&lines(&[asks("Two")]));
    assert_eq!(bench.read(), ["Asked One", "Asked Two"]);
}

#[cfg(unix)]
#[test]
fn replacing_a_file_with_the_same_last_bytes_drops_its_old_words() {
    let mut bench = Bench::new(ProviderKind::Claude);
    // The entire boundary mark is identical in the two files.
    let last = asks(&"x".repeat(300));
    bench.add(&lines(&[asks("Old"), last.clone()]));
    assert_eq!(bench.read()[0], "Asked Old");
    let other = bench.path.with_extension("new");
    fs::write(&other, lines(&[asks("New"), last, asks("More")])).unwrap();
    fs::rename(&other, &bench.path).unwrap();
    assert_eq!(bench.read()[0], "Asked New");
}

#[test]
fn a_file_that_was_written_anew_starts_over() {
    let mut bench = Bench::new(ProviderKind::Claude);
    let words = |words: &[&str]| lines(&words.iter().map(|text| asks(text)).collect::<Vec<_>>());
    bench.add(&words(&["One", "Two"]));
    assert_eq!(bench.read(), ["Asked One", "Asked Two"]);
    // Another file takes its place.
    let other = bench.path.with_extension("new");
    fs::write(&other, words(&["Three", "Four", "Five"])).unwrap();
    fs::rename(&other, &bench.path).unwrap();
    assert_eq!(bench.read(), ["Asked Three", "Asked Four", "Asked Five"]);
    fs::write(&bench.path, words(&["Six"])).unwrap();
    assert_eq!(bench.read(), ["Asked Six"]);
    fs::write(&bench.path, words(&["Seven", "Eight"])).unwrap();
    assert_eq!(bench.read(), ["Asked Seven", "Asked Eight"]);
    // What was read stays when the file is gone.
    fs::remove_file(&bench.path).unwrap();
    assert!(bench.record.read(true).is_err());
    assert_eq!(bench.record.moments().len(), 2);
}

#[test]
fn an_output_keeps_its_last_lines_and_an_edit_its_first() {
    let text: Vec<_> = (1..=100).map(|n| format!("line {n}")).collect();
    let text = text.join("\n") + "\n\n";
    let mut shelf = Shelf::default();
    let moment = &mut shelf.add("", MomentKind::Ran, "make").moment;
    printed(moment, &text, 0);
    assert_eq!(moment.lines.len(), OUTPUT);
    assert_eq!(moment.lines[OUTPUT - 1].text, "line 100");
    edited(moment, whole(LineKind::Added, &json!(text)));
    assert_eq!(moment.lines.len(), CHANGED);
    assert_eq!(moment.lines[0].text, "line 1");
    assert_eq!((moment.added, moment.removed), (Some(101), Some(0)));
}

/// What the filter knows is tested in `vapor-core`. This is about the texts that go through it.
#[test]
fn a_screen_gets_no_passwords_and_no_keys() {
    const KEY: &str = "sk-ant-api03-hidden0Hidden1hidden2Hidden3";
    let mut bench = Bench::new(ProviderKind::Claude);
    let command = json!({"command": format!("API_KEY={KEY} cargo test")});
    let asked = asks(&format!("Use {KEY} for the upload"));
    bench.add(&lines(&[asked, calls("a", "Bash", command)]));
    let asked = "Asked Use [redacted] for the upload";
    let ran = "Ran API_KEY=[redacted] cargo test";
    assert_eq!(bench.read(), [asked, &format!("Open {ran}")]);

    // Each row of this key looks like a word when it stands alone.
    let printed = "password=hidden\n-----BEGIN PRIVATE KEY-----\nhidden\nhidden\n\
                   -----END PRIVATE KEY-----\nok";
    let full = json!({"stdout": printed, "stderr": "", "interrupted": false});
    bench.add(&lines(&[back("a", printed, full)]));
    let ran = format!(
        "{ran}\n password=[redacted]\n -----BEGIN PRIVATE KEY-----\n [redacted]\n [redacted]\n \
         -----END PRIVATE KEY-----\n ok"
    );
    assert_eq!(bench.read(), [asked, &ran]);

    // Of a key that the end of a line cuts, too little can be left to know it by.
    let long = format!("{}{KEY}", "x ".repeat(WIDTH / 2 - 5));
    assert!(clean(&long, WIDTH).ends_with("x [redacted]"));
}

#[test]
fn a_busy_turn_keeps_the_answer_public_updates_and_each_agent_once() {
    let mut bench = Bench::new(ProviderKind::Codex);
    let item =
        |item: Value| json!({"type":"event_msg","payload":{"type":"item_completed","item":item}});
    let agent = |kind: &str| {
        item(json!({"type":"SubAgentActivity", "kind":kind,
        "agent_thread_id":"a", "agent_path":"/root/checks"}))
    };
    let rows = [
        item(
            json!({"type":"AgentMessage","phase":"final_answer","content":[{"type":"Text","text":"The build passed."}]}),
        ),
        item(json!({"type":"UserMessage","content":[{"type":"text","text":"Check the release."}]})),
        item(
            json!({"type":"Reasoning","summary_text":["Checking the tag"],"raw_content":["private trace"]}),
        ),
        agent("started"),
        agent("interacted"),
        item(
            json!({"type":"AgentMessage","phase":"commentary","content":[{"type":"Text","text":"Reading the notes."}]}),
        ),
    ];
    bench.add(&lines(&rows));
    let noisy = item(
        json!({"type":"CommandExecution","command":["/bin/sh","-c","whoami"],
        "exit_code":0,"aggregated_output":"x".repeat(4500)}),
    );
    bench.add(&lines(&vec![noisy; 64]));
    let shown = bench.read_far().join("\n");
    assert!(
        shown.contains("The build passed."),
        "lost the previous answer"
    );
    assert!(shown.contains("Reading the notes."));
    assert!(shown.contains("Checking the tag") && !shown.contains("private trace"));
    assert_eq!(shown.matches("checks").count(), 1);
    bench.add(&lines(&[agent("completed"), agent("interacted")]));
    let shown = bench.read().join("\n");
    assert!(shown.contains("Agent checks") && !shown.contains("Open Agent checks"));
    assert_eq!(shown.matches("checks").count(), 1);
}

#[test]
fn background_agent_uses_the_task_notice_without_repeating_its_output() {
    let mut bench = Bench::new(ProviderKind::Claude);
    bench.add(&lines(&[
        json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"u","name":"Agent",
            "input":{"description":"Read fixtures","prompt":"private task"}}]}}),
        json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u",
            "content":"private output"}]},"toolUseResult":{"agentId":"ab12","status":"async_launched"}}),
    ]));
    assert_eq!(bench.read(), ["Open Agent Read fixtures"]);
    let note = "<task-notification>\n<task-id>ab12</task-id>\n<status>completed</status>\n<result>private result</result>\n</task-notification>";
    bench.add(&lines(&[json!({"type":"user","message":{"content":note}})]));
    assert_eq!(bench.read(), ["Agent Read fixtures"]);
    bench.add(&lines(&[
        json!({"type":"user","toolUseResult":{"resumedAgentId":"ab12"}}),
    ]));
    assert_eq!(bench.read(), ["Open Agent Read fixtures"]);
}

#[test]
fn agent_messages_stay_private_when_ids_are_missing_or_results_repeat() {
    let mut bench = Bench::new(ProviderKind::Claude);
    bench.add(&lines(&[
        json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","name":"Agent","input":{"prompt":"private task"}},
            {"type":"tool_use","id":"","name":"Task","input":{"prompt":"private task"}},
            {"type":"tool_use","id":"u","name":"Task","input":{"name":"Tests","prompt":"private task"}}]}}),
        json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"u","is_error":true,"content":"private error"},
            {"type":"tool_result","tool_use_id":"u","content":"private output"}]}}),
    ]));
    assert_eq!(bench.read(), ["Agent Tests\n!failed"]);
}

#[test]
fn a_conversation_keeps_its_newest_words() {
    let mut shelf = Shelf::default();
    (1..=60).for_each(|n| shelf.words(MomentKind::Said, &n.to_string()));
    shelf.trim();
    assert_eq!(shelf.entries.len(), MOMENTS);
    assert_eq!(shelf.entries[MOMENTS - 1].moment.text, "60");
    // The largest ones that there are.
    for _ in 0..9 {
        let moment = &mut shelf
            .add("", MomentKind::Edited, &"漢".repeat(9_000))
            .moment;
        edited(moment, [(LineKind::Added, "漢".repeat(900).as_str()); 90]);
    }
    shelf.trim();
    let size = |moment: &Moment| shown(moment).len();
    let kept: Vec<_> = shelf.entries.iter().map(|it| size(&it.moment)).collect();
    assert!(!kept.is_empty() && kept.iter().sum::<usize>() < WORDS + 1_000);
}

#[test]
fn a_text_reads_as_it_would_on_a_terminal() {
    let cases = [
        ("\u{1b}[31mred\u{1b}[0m \u{1b}]0;title\u{7}end", "red end"),
        ("10%\r50%\r100%\r\ndone\r\n", "100%\ndone"),
        ("\n\n  a\tb\u{7}\u{8}  \n\n", "  a    b"),
        ("abc\u{202e}def\u{200f}\u{2066}", "abcdef"),
        ("one two three four", "one two th…"),
        (
            "\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\n",
            "\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}",
        ),
    ];
    for (text, expected) in cases {
        assert_eq!(clean(text, 10), expected);
    }
}

/// Puts another value at one place in a row.
fn put(row: &mut Value, at: &mut usize, value: &Value) {
    if *at == 0 {
        *row = value.clone();
    }
    *at = at.wrapping_sub(1);
    match row {
        Value::Array(all) => all.iter_mut().for_each(|it| put(it, at, value)),
        Value::Object(all) => all.values_mut().for_each(|it| put(it, at, value)),
        _ => {}
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    // [queue.unsure] A public text block can follow tool or internal blocks.
    // Only the reader keeps its indentation. Other consumers keep their
    // usual normalized words.
    #[test]
    fn notification_context_preserves_each_public_block(
        pad in 0usize..10,
        content in "[a-z]{1,48}",
    ) {
        let words = format!("{}{content}", " ".repeat(pad));
        let blocks = json!([
            {"type":"text","text":"First line "},
            {"type":"thinking","text":"hidden"},
            {"type":"tool_use","text":"hidden"},
            null,
            {"type":"text","text":words}
        ]);
        let row = json!({"type":"assistant","message":{"content":blocks}});
        let read = format!("First line\n{words}");
        let normalized = format!("First line\n{content}");
        prop_assert_eq!(crate::claude::recent_turn(&row).unwrap().text, read.as_str());
        prop_assert_eq!(crate::codex::recent_answer(&blocks).unwrap(), read.as_str());
        prop_assert_eq!(crate::claude::parse_claude_turn(&row).unwrap().text, normalized.as_str());
        prop_assert_eq!(crate::codex::extract_text_content(&blocks, false).unwrap(), normalized);
    }

    #[test]
    fn no_text_can_act_on_the_screen(
        text in "[\\x00-\\x20\\x7f-\\x9f\\[\\];m7a-c\u{e9}\u{6f22}\u{202e}\u{2028}\u{200f}]{0,200}",
        most in 0usize..60,
    ) {
        let text = clean(&text, most);
        prop_assert!(text.chars().count() <= most + 1);
        prop_assert!(!text.chars().any(|c| c != '\n' && acts(c)), "{:?}", text);
    }

    #[test]
    fn a_growing_file_reads_like_a_finished_one(
        client in 0..CLIENTS.len(),
        cuts in proptest::collection::vec(any::<Index>(), 0..6),
    ) {
        let mut bench = Bench::new(CLIENTS[client]);
        let all = lines(&rows(CLIENTS[client], &bench.home));
        let mut cuts: Vec<_> = cuts.iter().map(|cut| cut.index(all.len())).collect();
        cuts.sort_unstable();
        let mut from = 0;
        for cut in cuts.into_iter().chain([all.len()]) {
            bench.add(&all[from..cut]);
            bench.read();
            from = cut;
        }
        prop_assert_eq!(bench.read(), told(CLIENTS[client]));
    }

    #[test]
    fn a_row_of_another_form_breaks_nothing(
        client in 0..CLIENTS.len(),
        at in any::<Index>(),
        value in prop_oneof![
            Just(Value::Null), Just(json!(true)), Just(json!([])), Just(json!({})),
            Just(json!([{"type": "text", "text": "@@\n+"}])),
            any::<i64>().prop_map(|number| json!(number)),
            "[-+@<>/\u{e9}\\na-c ]{0,12}".prop_map(|text| json!(text)),
        ],
    ) {
        let mut bench = Bench::new(CLIENTS[client]);
        let mut rows = json!(rows(CLIENTS[client], &bench.home));
        let places = {
            let mut far = usize::MAX;
            put(&mut rows, &mut far, &Value::Null);
            usize::MAX - far
        };
        put(&mut rows, &mut (at.index(places - 1) + 1), &value);
        bench.add(&lines(rows.as_array().unwrap()));
        prop_assert!(bench.read().len() <= MOMENTS);
    }
}

// [sessions.live] [screen.fast]
#[test]
fn only_recent_output_from_this_conversation_counts() {
    let stamp = "2026-01-01T00:00:00Z";
    let start = 1_767_225_600;
    let usage = json!({"input_tokens": 10_000, "output_tokens": 40});
    let rows = [
        json!({"timestamp": stamp, "type": "assistant", "message": {"id": "first", "usage": usage}}),
        json!({"timestamp": stamp, "type": "token_usage_record", "payload": {"thread_id": ID, "response_id": "first", "usage": usage}}),
        json!({"created_at": stamp, "type": "PLANNER_RESPONSE", "step_index": 41, "output_tokens": 40}),
    ];
    for (client, row) in CLIENTS.into_iter().zip(rows) {
        let mut bench = Bench::new(client);
        bench.add(b"{bad}\n");
        let bytes = lines(&[row.clone(), row]);
        let (piece, rest) = bytes.split_at(13);
        bench.add(piece);
        bench.read();
        assert_eq!(bench.record.output(start), 0);
        bench.add(rest);
        bench.read_far();
        assert_eq!(bench.record.output(start - 1), 0);
        assert_eq!(bench.record.output(start + 9), 40, "{client:?}");
        assert_eq!(bench.record.output(start + 10), 0);
        fs::write(&bench.path, b"{}\n").unwrap();
        bench.read();
        assert_eq!(bench.record.output(start), 0);
    }
}

#[test]
fn totals_foreign_answers_and_the_previous_turn_do_not_light_up_a_session() {
    let mut bench = Bench::new(ProviderKind::Codex);
    let stamp = "2026-01-01T00:00:00Z";
    let row = |id| {
        json!({"type": "token_usage_record", "timestamp": stamp,
        "payload": {"thread_id":id, "response_id":"a", "usage":{"output_tokens":81}}})
    };
    let total = json!({"type":"event_msg","timestamp":stamp,"payload":{"type":"token_count",
        "info":{"last_token_usage":{"output_tokens": 88}}}});
    bench.add(&lines(&[row("other"), total]));
    bench.read();
    assert_eq!(bench.record.output(1_767_225_600), 0);
    bench.add(&lines(&[row(ID)]));
    bench.read();
    assert_eq!(bench.record.output(1_767_225_600), 81);
    bench.add(&lines(&[json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage","content":[{"type":"text","text":"Next"}]}}})]));
    bench.read();
    assert_eq!(bench.record.output(1_767_225_600), 0);
}

// [queue.unsure] [sessions.open]
#[test]
fn notification_context_reads_the_last_update_past_the_preview_and_word_budgets() {
    let update = format!(
        "{}Which release should I check?",
        "A test passed.\n".repeat(4096)
    );
    let mut row = says(json!({"type":"text","text":update}));
    row["message"]["stop_reason"] = "tool_use".into();
    let log = lines(&[
        asks("Run the tests"),
        row,
        calls("run", "Bash", json!({"command":"make test"})),
    ]);
    let mut bench = Bench::new(ProviderKind::Claude);
    bench.record = bench.record.for_detail();
    bench.add(b"{bad}\n");
    let (head, tail) = log.split_at(log.len() / 2);
    bench.add(head);
    bench.read_far();
    assert_eq!(bench.record.moments().len(), 1);
    bench.add(tail);
    bench.read_far();
    let moments = bench.record.moments();
    assert_eq!(moments[1].kind, MomentKind::Update);
    assert_eq!(moments[1].text.len(), update.len());
    assert_eq!(moments[1].text, update);
    assert_eq!(moments[2].kind, MomentKind::Ran);
}

// [sessions.open] Keep the complete answer when reading a selected conversation.
#[test]
fn session_detail_keeps_the_end_of_a_long_reply() {
    let message = format!("{}Final instruction", "an earlier line\n".repeat(4096));
    let log = lines(&[
        asks("What next?"),
        says(json!({"type":"text","text":message})),
    ]);
    let mut preview = Bench::new(ProviderKind::Claude);
    preview.add(&log);
    assert!(preview.read_far().last().unwrap().ends_with('…'));
    let mut bench = Bench::new(ProviderKind::Claude);
    bench.record = bench.record.for_detail();
    bench.add(&log);
    bench.read_far();
    let read = bench.record.moments();
    assert_eq!(read.first().unwrap().text, "What next?");
    assert_eq!(read.last().unwrap().text, message);
}
