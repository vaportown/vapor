// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Prints how long looks at a made-up conversation of 100 MB take.

use serde_json::{Value, json};
use std::fs::OpenOptions;
use std::io::{BufWriter, ErrorKind, Write};
use std::path::Path;
use std::time::{Duration, Instant};
use vapor_proto::{AccountId, AccountReadiness, AccountRecord, ProviderKind, SessionId};
use vapor_providers::completed_turn::{poll_completed_turn, read_limit_tail};
use vapor_providers::stage::{HandoffAction, HandoffSource};
use vapor_providers::{antigravity, claude, codex};

const AT: &str = "2026-12-23T09:00:00.000Z";
const LINE: &str = "    let value = map.get(\"key\").unwrap_or_default(); // the next one\n";

enum What<'a> {
    Request,
    Call,
    Result(&'a str),
    Refused,
}

/// The rows that a client writes for one step of a turn.
fn rows(provider: ProviderKind, number: usize, what: &What<'_>) -> Vec<Value> {
    let claude = |mut row: Value| {
        for (key, value) in [
            ("timestamp", AT),
            ("sessionId", "one"),
            ("cwd", "/work/app"),
        ] {
            row[key] = value.into();
        }
        row["uuid"] = format!("row-{number}").into();
        vec![row]
    };
    let codex =
        |kind: &str, payload: Value| json!({"timestamp":AT, "type":kind, "payload":payload});
    let step = |kind: &str, source: &str| json!({"type":kind, "source":source, "status":"DONE", "step_index":number, "created_at":AT});
    let call = format!("call-{number}");
    match (provider, what) {
        (ProviderKind::Claude, What::Request) => {
            claude(json!({"type":"user", "message":{"role":"user", "content":"Build it."}}))
        }
        (ProviderKind::Claude, What::Call) => claude(
            json!({"type":"assistant", "message":{"id":call, "role":"assistant",
                "stop_reason":"tool_use", "content":[{"type":"tool_use", "id":call,
                "name":"Bash", "input":{"command":"cargo test"}}]}}),
        ),
        (ProviderKind::Claude, What::Result(output)) => {
            claude(json!({"type":"user", "message":{"role":"user", "content":[
                {"type":"tool_result", "tool_use_id":call, "content":output}]},
                "toolUseResult":{"stdout":output}}))
        }
        (ProviderKind::Claude, What::Refused) => claude(
            json!({"type":"assistant", "isApiErrorMessage":true, "error":"rate_limit",
                "apiErrorStatus":429, "message":{"id":call, "role":"assistant", "content":[
                {"type":"text", "text":"You've hit your limit"}]}}),
        ),
        (ProviderKind::Codex, What::Request) => vec![
            codex("event_msg", json!({"type":"task_started", "turn_id":"one"})),
            codex(
                "event_msg",
                json!({"type":"user_message", "message":"Build it."}),
            ),
        ],
        (ProviderKind::Codex, What::Call) => vec![codex(
            "response_item",
            json!({"type":"function_call", "call_id":call, "name":"shell",
                "arguments":"{\"command\":\"cargo test\"}"}),
        )],
        (ProviderKind::Codex, What::Result(output)) => vec![codex(
            "response_item",
            json!({"type":"function_call_output", "call_id":call, "output":output}),
        )],
        (ProviderKind::Codex, What::Refused) => vec![codex(
            "event_msg",
            json!({"type":"task_complete", "turn_id":"one", "last_agent_message":null,
                "error":{"message":"Limit", "codex_error_info":"usage_limit_exceeded"}}),
        )],
        (ProviderKind::Antigravity, What::Request) => {
            let mut row = step("USER_INPUT", "USER_EXPLICIT");
            row["content"] = "Build it.".into();
            vec![row]
        }
        (ProviderKind::Antigravity, What::Call) => {
            let mut row = step("PLANNER_RESPONSE", "MODEL");
            row["tool_calls"] = json!([{"name":"run", "arguments":{"command":"cargo test"}}]);
            vec![row]
        }
        (ProviderKind::Antigravity, What::Result(output)) => {
            let mut row = step("GENERIC", "MODEL");
            row["content"] = (*output).into();
            vec![row]
        }
        (ProviderKind::Antigravity, What::Refused) => {
            let mut row = step("ERROR_MESSAGE", "SYSTEM");
            row["error"] = "RESOURCE_EXHAUSTED (code 429): quota exceeded".into();
            vec![row]
        }
    }
}

fn account(provider: ProviderKind, id: &str, folder: &Path) -> AccountRecord {
    AccountRecord {
        id: AccountId(id.into()),
        label: id.into(),
        provider,
        config_dir: Some(folder.to_string_lossy().into_owned()),
        readiness: AccountReadiness::Ready,
        facets: Default::default(),
        host_id: None,
        pinned_host: None,
        usage: None,
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: true,
    }
}

fn say(provider: ProviderKind, name: &str, time: Duration) {
    let provider = provider.as_str();
    println!(
        "PERF_METRIC long_{provider}_{name}_ms={:.3}",
        time.as_secs_f64() * 1e3
    );
}

fn spread(provider: ProviderKind, name: &str, mut times: Vec<Duration>) {
    times.sort_unstable();
    say(provider, &format!("{name}_p50"), times[times.len() / 2]);
    say(
        provider,
        &format!("{name}_p95"),
        times[times.len() * 95 / 100],
    );
    say(provider, &format!("{name}_max"), times[times.len() - 1]);
}

/// The most memory that this program has used so far.
fn peak() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find(|line| line.starts_with("VmHWM"));
    line.unwrap_or("VmHWM unknown")
        .replace(char::is_whitespace, "")
}

#[test]
#[ignore = "prints times"]
fn a_conversation_of_a_hundred_megabytes() {
    let outputs = [500, 2_000, 8_000, 30_000, 120_000].map(|size| LINE.repeat(size / LINE.len()));
    for provider in [
        ProviderKind::Antigravity,
        ProviderKind::Claude,
        ProviderKind::Codex,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript.jsonl");
        let open = || {
            BufWriter::new(
                OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(&path)
                    .unwrap(),
            )
        };
        let add = |file: &mut BufWriter<std::fs::File>, number: usize, what: What<'_>| {
            let mut size = 0;
            for row in rows(provider, number, &what) {
                let row = format!("{row}\n");
                size += row.len();
                file.write_all(row.as_bytes()).unwrap();
            }
            size
        };
        let mut file = open();
        let mut size = add(&mut file, 0, What::Request);
        let mut number = 1;
        size += add(
            &mut file,
            number,
            What::Result(&LINE.repeat(3_000_000 / LINE.len())),
        );
        while size < 100_000_000 {
            number += 1;
            size += add(&mut file, number, What::Call);
            size += add(
                &mut file,
                number,
                What::Result(&outputs[number % outputs.len()]),
            );
        }
        file.flush().unwrap();
        drop(file);
        println!("PERF_METRIC long_{}_bytes={size}", provider.as_str());
        println!("PERF_METRIC long_{}_steps={number}", provider.as_str());
        println!(
            "PERF_METRIC long_{}_peak_before={}",
            provider.as_str(),
            peak()
        );

        // What the terminal waits for at its first look, and at each one while the thread reads.
        let began = Instant::now();
        let first = poll_completed_turn(provider, &path);
        say(provider, "first_look", began.elapsed());
        let mut result = first;
        let mut looks = Vec::new();
        while result
            .as_ref()
            .is_err_and(|error| error.kind() == ErrorKind::WouldBlock)
        {
            std::thread::sleep(Duration::from_millis(1));
            let look = Instant::now();
            result = poll_completed_turn(provider, &path);
            looks.push(look.elapsed());
        }
        say(provider, "first_answer_after", began.elapsed());
        if !looks.is_empty() {
            spread(provider, "look_while_reading", looks);
        }
        assert_eq!(result.unwrap(), None);
        println!(
            "PERF_METRIC long_{}_peak_after={}",
            provider.as_str(),
            peak()
        );

        // Later looks, each after another step of 8 KB, and one more without a change.
        let (mut grown, mut same) = (Vec::new(), Vec::new());
        for _ in 0..if provider == ProviderKind::Codex {
            5
        } else {
            200
        } {
            number += 1;
            let mut file = open();
            add(&mut file, number, What::Call);
            add(&mut file, number, What::Result(&outputs[2]));
            file.flush().unwrap();
            let look = Instant::now();
            let _ = poll_completed_turn(provider, &path);
            grown.push(look.elapsed());
            let look = Instant::now();
            let _ = poll_completed_turn(provider, &path);
            same.push(look.elapsed());
        }
        spread(provider, "later_look", grown);
        spread(provider, "same_look", same);

        // A limit, and what the terminal reads then.
        let mut file = open();
        add(&mut file, number + 1, What::Refused);
        file.flush().unwrap();
        let look = Instant::now();
        let tail = read_limit_tail(provider, &path).unwrap();
        let known = tail
            .for_automation()
            .is_some_and(|rows| rows.contains("Build it."));
        let asks = tail.asks_person();
        say(provider, "limit_look", look.elapsed());
        assert!(known && !asks, "{provider:?}");
        let kept = tail.records().len();
        println!("PERF_METRIC long_{}_kept_bytes={kept}", provider.as_str());

        let build = match provider {
            ProviderKind::Codex => codex::build_session_handoff,
            ProviderKind::Claude => claude::ClaudeAdapter::build_session_handoff,
            ProviderKind::Antigravity => antigravity::AntigravityAdapter::build_session_handoff,
        };
        let look = Instant::now();
        let bundle = build(
            &SessionId("fixture".into()),
            "/work/app",
            &account(provider, "one", dir.path()),
            &account(provider, "two", dir.path()),
            "Limit reached",
            dir.path(),
            HandoffSource {
                path: Some(&path),
                action: HandoffAction::Resume,
                previous: None,
            },
        );
        say(provider, "handoff", look.elapsed());
        let request = bundle.map(|bundle| bundle.active_prompt);
        println!(
            "PERF_METRIC long_{}_handoff_request={request:?}",
            provider.as_str()
        );
        println!("PERF_METRIC long_{}_peak_end={}", provider.as_str(), peak());
    }
}
