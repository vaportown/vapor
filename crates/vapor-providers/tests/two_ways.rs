// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A measurement for one run on GitHub, never merged: what one made-up mission used, counted
//! from its files here, and by Trail's `mission-receipt`. It fetches Trail, so it isn't a test.

use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;
use vapor_providers::used::{Place, Tokens, Writer};

const CHAT: &str = "0b5e7c1d-8f4a-4c2e-9a71-3d6f2b8e4c10";
const ROLLOUT: &str = "019b3000-0000-7000-8000-000000000001";
const HELPER: &str = "019b3000-0000-7000-8000-000000000002";
const REVIEW: &str = "019b3000-0000-7000-8000-000000000003";
const BRAIN: &str = "7f1c2a9e-3b4d-4e6f-8a0b-1c2d3e4f5a6b";
/// 2026-12-20 12:00:00 UTC, when the mission's sessions began.
const START: u64 = 1_797_768_000;

fn at(second: i64) -> String {
    let second = 12 * 3600 + second;
    format!(
        "2026-12-20T{:02}:{:02}:{:02}.000Z",
        second / 3600,
        second / 60 % 60,
        second % 60
    )
}

fn write(path: &Path, rows: &[Value]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = std::io::BufWriter::new(File::create(path).unwrap());
    for row in rows {
        writeln!(file, "{row}").unwrap();
    }
}

fn claude(kind: &str, second: i64, message: Value, agent: Option<&str>) -> Value {
    let mut row = json!({
        "parentUuid": null, "isSidechain": agent.is_some(), "type": kind, "message": message,
        "uuid": format!("{}-{second}", agent.unwrap_or("main")), "timestamp": at(second),
        "sessionId": CHAT, "version": "2.1.357", "cwd": "/w/app", "userType": "external"
    });
    if let Some(agent) = agent {
        row["agentId"] = json!(agent);
    }
    row
}

fn prompt(second: i64, agent: Option<&str>) -> Value {
    claude(
        "user",
        second,
        json!({"role": "user", "content": "Fix the stale links"}),
        agent,
    )
}

/// One answer on as many lines as it has blocks.
fn answer(
    second: i64,
    name: &str,
    blocks: &[Value],
    stop: &str,
    usage: &[u64; 5],
    agent: Option<&str>,
) -> Vec<Value> {
    let [input, read, write, hour, output] = *usage;
    let usage = json!({
        "input_tokens": input, "cache_read_input_tokens": read,
        "cache_creation_input_tokens": write + hour, "output_tokens": output,
        "cache_creation": {"ephemeral_5m_input_tokens": write, "ephemeral_1h_input_tokens": hour},
        "service_tier": "standard"
    });
    let line = |(i, block): (usize, &Value)| {
        let mut row = claude(
            "assistant",
            second,
            json!({
                "id": format!("msg_{name}"), "type": "message", "role": "assistant",
                "model": "claude-opus-5-5", "content": [block], "usage": usage, "stop_reason": stop
            }),
            agent,
        );
        row["uuid"] = json!(format!("{name}-{i}"));
        row["requestId"] = json!(format!("req_{name}"));
        row
    };
    blocks.iter().enumerate().map(line).collect()
}

fn text() -> Value {
    json!({"type": "text", "text": "Done."})
}

fn tool(id: &str, name: &str) -> Value {
    json!({"type": "tool_use", "id": id, "name": name, "input": {}})
}

fn result(second: i64, id: &str) -> Value {
    claude(
        "user",
        second,
        json!({"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": id, "content": "ok", "is_error": false}
        ]}),
        None,
    )
}

fn codex(kind: &str, second: i64, payload: Value) -> Value {
    json!({"timestamp": at(second), "type": kind, "payload": payload})
}

/// The head of a rollout: of the root, of a helper it started, or of a review of its commands.
fn meta(second: i64, id: &str) -> Value {
    let mut head = json!({
        "id": id, "session_id": ROLLOUT, "parent_thread_id": null, "forked_from_id": null,
        "cwd": "/w/app", "cli_version": "0.180.0", "originator": "codex_cli", "source": "cli",
        "thread_source": "user"
    });
    let more = match id {
        HELPER => json!({
            "parent_thread_id": ROLLOUT, "forked_from_id": ROLLOUT, "thread_source": "subagent",
            "agent_path": "/root/links", "agent_nickname": "Links",
            "source": {"subagent": {"thread_spawn": {"parent_thread_id": ROLLOUT, "depth": 1,
                "agent_path": "/root/links", "agent_nickname": "Links", "agent_role": null}}}
        }),
        REVIEW => json!({
            "parent_thread_id": ROLLOUT, "thread_source": "guardian_review",
            "source": {"subagent": {"other": "guardian"}}
        }),
        _ => json!({}),
    };
    head.as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    codex("session_meta", second, head)
}

fn settings(second: i64, id: &str) -> Value {
    codex(
        "event_msg",
        second,
        json!({"type": "thread_settings_applied", "thread_id": id}),
    )
}

fn turn(second: i64, id: &str, model: &str) -> Vec<Value> {
    vec![
        codex(
            "event_msg",
            second,
            json!({"type": "task_started", "turn_id": id}),
        ),
        codex(
            "turn_context",
            second,
            json!({"turn_id": id, "model": model, "cwd": "/w/app"}),
        ),
        codex(
            "event_msg",
            second,
            json!({"type": "user_message", "message": "Test the links"}),
        ),
    ]
}

/// An answer of Codex: the record, and the running total beside it, which starts at `before`.
fn response(
    second: i64,
    thread: &str,
    id: &str,
    model: &str,
    usage: [u64; 3],
    before: u64,
) -> Vec<Value> {
    let [input, read, output] = usage;
    let tokens = |more: u64| {
        json!({
            "input_tokens": input + more, "cached_input_tokens": read, "cache_write_input_tokens": 0,
            "output_tokens": output, "reasoning_output_tokens": 5, "total_tokens": input + output + more
        })
    };
    vec![
        codex(
            "token_usage_record",
            second,
            json!({
                "thread_id": thread, "turn_id": format!("{thread}-t"), "session_id": ROLLOUT,
                "root_turn_id": format!("{ROLLOUT}-t"), "response_id": id, "model": model,
                "usage": tokens(0), "turn_token_usage": tokens(0), "thread_token_usage": tokens(0)
            }),
        ),
        codex(
            "event_msg",
            second,
            json!({"type": "token_count", "rate_limits": null, "info": {
                "total_token_usage": tokens(before), "last_token_usage": tokens(0), "model_context_window": 272_000
            }}),
        ),
    ]
}

fn complete(second: i64, turn: &str) -> Value {
    codex(
        "event_msg",
        second,
        json!({"type": "task_complete", "turn_id": turn, "last_agent_message": "Done."}),
    )
}

struct Mission {
    home: PathBuf,
    /// What Trail is told: harness, ID, and file.
    sources: Vec<(&'static str, &'static str, PathBuf)>,
    /// What the reader here is told: every file, who wrote it, and the ID inside.
    files: Vec<(Writer, String, PathBuf)>,
    /// Counted by hand: provider, model, and input, read, write, write for an hour, output.
    truth: BTreeMap<(&'static str, &'static str), [u64; 5]>,
}

impl Mission {
    fn used(&mut self, provider: &'static str, model: &'static str, tokens: [u64; 5]) {
        let sum = self.truth.entry((provider, model)).or_default();
        sum.iter_mut()
            .zip(tokens)
            .for_each(|(sum, more)| *sum += more);
    }
    fn chat(&self) -> PathBuf {
        self.home
            .join(format!("claude/projects/-w-app/{CHAT}.jsonl"))
    }
    fn beside(&self, name: &str) -> PathBuf {
        self.chat().with_extension("").join("subagents").join(name)
    }
    fn rollout(&self, id: &str) -> PathBuf {
        self.home.join(format!(
            "codex/sessions/2026/12/20/rollout-2026-12-20T12-00-00-{id}.jsonl"
        ))
    }
    fn file(&mut self, writer: Writer, own: &str, path: PathBuf, rows: &[Value]) {
        write(&path, rows);
        if !self.files.iter().any(|file| file.2 == path) {
            self.files.push((writer, own.into(), path));
        }
    }

    /// Everything is finished and has a price: no trap but the repeated lines and the totals.
    fn plain(home: &Path) -> Self {
        let mut it = Self {
            home: home.into(),
            sources: vec![],
            files: vec![],
            truth: BTreeMap::new(),
        };
        let (first, last) = ([4, 20_000, 0, 3_000, 900], [2, 23_000, 0, 800, 300]);
        let mut rows = vec![prompt(1, None)];
        let thinking = json!({"type": "thinking", "thinking": "", "signature": "x"});
        rows.extend(answer(
            2,
            "a1",
            &[thinking, text(), tool("d1", "Agent")],
            "tool_use",
            &first,
            None,
        ));
        rows.push(result(9, "d1"));
        rows.extend(answer(10, "a2", &[text()], "end_turn", &last, None));
        it.file(Writer::Claude, CHAT, it.chat(), &rows);
        it.used("anthropic", "claude-opus-5-5", first);
        it.used("anthropic", "claude-opus-5-5", last);
        for (name, agent, tokens) in [
            ("agent-s1.jsonl", "s1", [3, 8_000, 2_000, 0, 500]),
            (
                "workflows/wf_1/agent-w1.jsonl",
                "w1",
                [3, 9_000, 1_000, 0, 400],
            ),
        ] {
            let mut rows = vec![prompt(3, Some(agent))];
            rows.extend(answer(
                4,
                agent,
                &[text(), text()],
                "end_turn",
                &tokens,
                Some(agent),
            ));
            it.file(Writer::Claude, CHAT, it.beside(name), &rows);
            it.used("anthropic", "claude-opus-5-5", tokens);
        }
        it.sources.push(("claude", CHAT, it.chat()));

        let model = "gpt-6.3-astra";
        let own = format!("{ROLLOUT}-t");
        let mut rows = vec![meta(20, ROLLOUT)];
        rows.extend(turn(20, &own, model));
        rows.extend(response(
            22,
            ROLLOUT,
            "resp_1",
            model,
            [12_000, 10_000, 700],
            0,
        ));
        rows.push(codex("response_item", 23, json!({"type": "function_call", "name": "spawn_agent", "call_id": "c1", "arguments": "{}"})));
        rows.extend(response(
            29,
            ROLLOUT,
            "resp_2",
            model,
            [14_000, 12_000, 200],
            12_000,
        ));
        rows.push(complete(30, &own));
        it.file(Writer::Codex, ROLLOUT, it.rollout(ROLLOUT), &rows);
        it.used("openai", model, [4_000, 22_000, 0, 0, 900]);
        // The helper starts with its parent's head, and its total with the parent's total.
        let own = format!("{HELPER}-t");
        let mut rows = vec![meta(24, HELPER), meta(20, ROLLOUT), settings(24, HELPER)];
        rows.extend(turn(24, &own, model));
        rows.extend(response(
            26,
            HELPER,
            "resp_3",
            model,
            [13_000, 12_000, 600],
            12_000,
        ));
        rows.push(complete(27, &own));
        it.file(Writer::Codex, HELPER, it.rollout(HELPER), &rows);
        it.used("openai", model, [1_000, 12_000, 0, 0, 600]);
        it.sources.push(("codex", ROLLOUT, it.rollout(ROLLOUT)));

        let logs = it.home.join(format!(
            "agy/brain/{BRAIN}/.system_generated/logs/transcript.jsonl"
        ));
        it.file(Writer::Antigravity, BRAIN, logs.clone(), &steps(false));
        it.used("google", "gemini-4-neon-xhigh", [1_500, 9_000, 0, 0, 130]);
        it.sources.push(("antigravity", BRAIN, logs));
        it
    }

    /// The bytes that each way has to read, and what it says.
    fn here(&self, trail: &Trail) -> String {
        let (mut seen, mut sums, mut gaps, mut bytes) = (HashSet::new(), BTreeMap::new(), 0, 0);
        let start = Instant::now();
        for (writer, own, path) in &self.files {
            bytes += path.metadata().unwrap().len();
            let mut place = Place::default();
            loop {
                let mut file = File::open(path).unwrap();
                let (answers, more) = place.read(&mut file, *writer, own, 16 << 20).unwrap();
                for answer in answers {
                    if answer.at < START || !seen.insert(answer.id) {
                        continue;
                    }
                    let Some(t) = answer.tokens else {
                        gaps += 1;
                        continue;
                    };
                    let sum: &mut [u64; 5] =
                        sums.entry((provider(*writer), answer.model)).or_default();
                    let Tokens {
                        input,
                        cache_read,
                        cache_write,
                        cache_write_hour,
                        output,
                    } = t;
                    sum.iter_mut()
                        .zip([input, cache_read, cache_write, cache_write_hour, output])
                        .for_each(|(sum, more)| *sum += more);
                }
                if !more {
                    break;
                }
            }
        }
        let took = start.elapsed();
        let sums: Vec<_> = sums
            .iter()
            .map(|((p, m), t)| (*p, m.as_str(), *t))
            .collect();
        let (amount, unknown) = trail.price(&sums);
        format!(
            "{amount} microfuel, {gaps} answers without numbers, no price for {unknown:?}, {} answers, {bytes} bytes in {took:?}",
            seen.len()
        )
    }

    fn truth(&self, trail: &Trail) -> String {
        let sums: Vec<_> = self.truth.iter().map(|((p, m), t)| (*p, *m, *t)).collect();
        let (amount, unknown) = trail.price(&sums);
        let mut out = format!("{amount} microfuel, no price for {unknown:?}");
        for provider in ["anthropic", "openai", "google"] {
            let part: Vec<_> = sums.iter().filter(|s| s.0 == provider).copied().collect();
            out += &format!("; {provider} {}", trail.price(&part).0);
        }
        out
    }

    fn there(&self, trail: &Trail) -> String {
        let sources: Vec<_> = self
            .sources
            .iter()
            .map(|(harness, id, path)| json!({"harness": harness, "id": id, "path": path}))
            .collect();
        let mut out = String::new();
        let mut ask = |what: &str, args: &[&str], sources: &[Value]| {
            let start = Instant::now();
            let said = trail.ask(args, &json!({"sources": sources, "started_at_secs": START}));
            out += &format!("\n        {what}: {} in {:?}", said.trim(), start.elapsed());
        };
        ask("all, first time", &["mission-receipt"], &sources);
        ask("all, again", &["mission-receipt"], &sources);
        ask("all, live", &["mission-receipt", "--live"], &sources);
        for (source, (harness, ..)) in sources.iter().zip(&self.sources) {
            let source = std::slice::from_ref(source);
            ask(harness, &["mission-receipt"], source);
            ask(harness, &["mission-receipt", "--live"], source);
        }
        out
    }
}

fn provider(writer: Writer) -> &'static str {
    match writer {
        Writer::Claude | Writer::ClaudeCalls => "anthropic",
        Writer::Codex => "openai",
        Writer::Antigravity => "google",
    }
}

fn steps(shortened: bool) -> Vec<Value> {
    let step = |index: u64, kind: &str, more: Value| {
        let mut row = json!({"step_index": index, "type": kind, "source": "MODEL", "status": "DONE",
            "created_at": at(40 + index as i64), "content": "Done."});
        row.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        row
    };
    let used = |input: u64, read: u64, output: u64| {
        json!({
            "model": "gemini-4-neon-xhigh", "input_tokens": input, "cache_read_tokens": read, "output_tokens": output
        })
    };
    let mut rows = vec![
        step(
            0,
            "USER_INPUT",
            json!({"source": "USER_EXPLICIT", "content": "<USER_REQUEST>Read the docs</USER_REQUEST>"}),
        ),
        step(1, "PLANNER_RESPONSE", used(1_000, 4_000, 60)),
        step(2, "PLANNER_RESPONSE", used(500, 5_000, 70)),
    ];
    if shortened {
        let mut row = step(3, "CHECKPOINT", used(300, 6_000, 900));
        row["source"] = json!("SYSTEM");
        row.as_object_mut().unwrap().remove("model");
        rows.push(row);
    }
    rows
}

struct Trail {
    program: PathBuf,
    home: PathBuf,
}

impl Trail {
    fn ask(&self, args: &[&str], body: &Value) -> String {
        let mut child = Command::new(&self.program)
            .args(args)
            .env_clear()
            .env("HOME", &self.home)
            .env("TRAIL_DB", self.home.join("trail.sqlite3"))
            .env("VAPOR_TRAIL_OFFLINE", "1")
            .env("VAPOR_TRAIL_NO_CACHE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(body.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned()
    }

    fn rate(&self, provider: &str, model: &str, tokens: [u64; 5]) -> Option<u64> {
        let [input, read, write, hour, output] = tokens;
        let body = json!({"provider": provider, "model": model, "input": input, "cache_read": read,
            "cache_write": write + hour, "cache_write_1h": (hour > 0).then_some(hour), "output": output});
        let said: Value =
            serde_json::from_str(&self.ask(&["helper-receipt"], &body)).unwrap_or_default();
        said["microfuel"].as_u64()
    }

    /// Each kind of token by its own price, and the models that have none.
    fn price(&self, sums: &[(&str, &str, [u64; 5])]) -> (u128, Vec<String>) {
        let (mut amount, mut unknown) = (0, Vec::new());
        for (provider, model, tokens) in sums {
            for kind in 0..5 {
                let mut probe = [0; 5];
                probe[kind] = 100_000;
                match self.rate(provider, model, probe) {
                    _ if tokens[kind] == 0 => {}
                    Some(rate) => amount += u128::from(rate) * u128::from(tokens[kind]),
                    None => unknown.push(format!("{model}, kind {kind}")),
                }
            }
        }
        (amount.div_ceil(100_000), unknown)
    }
}

#[test]
fn both_ways() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts");
    let bin = root.join("bin");
    let staged = Command::new("sh")
        .arg(scripts.join("stage-trail.sh"))
        .arg(&bin)
        .status()
        .unwrap();
    assert!(staged.success());
    let program = std::fs::read_dir(&bin)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut report = String::new();
    type Change = fn(&mut Mission);
    let cases: [(&str, Change); 9] = [
        ("plain", |_| {}),
        ("the last turn is open", |it| {
            let mut rows = vec![prompt(1, None)];
            rows.extend(answer(
                2,
                "a1",
                &[text(), tool("d1", "Agent")],
                "tool_use",
                &[4, 20_000, 0, 3_000, 900],
                None,
            ));
            it.file(Writer::Claude, CHAT, it.chat(), &rows);
            it.truth.insert(
                ("anthropic", "claude-opus-5-5"),
                [10, 37_000, 3_000, 3_000, 1_800],
            );
        }),
        ("a subagent file copied from an older conversation", |it| {
            let mut rows = vec![prompt(-500, Some("c1"))];
            rows.extend(answer(
                -499,
                "c1",
                &[text()],
                "end_turn",
                &[5, 90_000, 4_000, 0, 2_000],
                Some("c1"),
            ));
            it.file(Writer::Claude, CHAT, it.beside("agent-c1.jsonl"), &rows);
        }),
        ("a subagent file that stands there twice", |it| {
            let mut rows = vec![prompt(3, Some("s1"))];
            rows.extend(answer(
                4,
                "s1",
                &[text(), text()],
                "end_turn",
                &[3, 8_000, 2_000, 0, 500],
                Some("s1"),
            ));
            it.file(Writer::Claude, CHAT, it.beside("agent-s1b.jsonl"), &rows);
        }),
        ("moved to another login", |it| {
            // The whole conversation stands in the new home, and one more turn.
            let copy = it
                .home
                .join(format!("claude-2/projects/-w-app/{CHAT}.jsonl"));
            std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
            let mut rows: Vec<Value> = std::fs::read_to_string(it.chat())
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            rows.push(prompt(60, None));
            let tokens = [2, 24_000, 0, 500, 250];
            rows.extend(answer(61, "a3", &[text()], "end_turn", &tokens, None));
            it.file(Writer::Claude, CHAT, copy.clone(), &rows);
            it.used("anthropic", "claude-opus-5-5", tokens);
            it.sources.push(("claude", CHAT, copy));
        }),
        ("compaction, once used and once made ahead", |it| {
            let row = |id: &str, parent: &str, attachment: Value| {
                json!({
                    "type": "attachment", "uuid": id, "parentUuid": parent, "timestamp": at(11), "sessionId": CHAT, "attachment": attachment
                })
            };
            let mut rows = vec![];
            for name in ["k1", "k2"] {
                let part = |key: &str, what: Value| json!({"type": "model_call", "source": "compact", key: what});
                rows.push(row(
                    &format!("{name}-1"),
                    "x",
                    part("sent", json!({"model": "claude-opus-5-5"})),
                ));
                rows.push(json!({"type": "user", "uuid": format!("{name}-2"), "parentUuid": format!("{name}-1"), "timestamp": at(11), "message": {"role": "user", "content": "x"}}));
                rows.push(row(&format!("{name}-3"), &format!("{name}-2"), part("came", json!({"requestId": format!("req_{name}"), "isAnswered": true, "stop_reason": "end_turn",
                    "usage": {"input_tokens": 10, "cache_read_input_tokens": 90_000, "cache_creation_input_tokens": 0, "output_tokens": 8_000}}))));
                it.used("anthropic", "claude-opus-5-5", [10, 90_000, 0, 0, 8_000]);
            }
            it.file(
                Writer::ClaudeCalls,
                CHAT,
                it.beside("model-calls/calls.jsonl.record"),
                &rows,
            );
        }),
        ("a review by a model without a price", |it| {
            let own = format!("{REVIEW}-t");
            let mut rows = vec![meta(25, REVIEW), settings(25, REVIEW)];
            rows.extend(turn(25, &own, "codex-auto-review"));
            rows.extend(response(
                26,
                REVIEW,
                "resp_9",
                "codex-auto-review",
                [5_000, 4_000, 100],
                0,
            ));
            rows.push(complete(27, &own));
            it.file(Writer::Codex, REVIEW, it.rollout(REVIEW), &rows);
            it.used("openai", "codex-auto-review", [1_000, 4_000, 0, 0, 100]);
        }),
        ("Antigravity shortened a conversation", |it| {
            let path = it.sources[2].2.clone();
            it.file(Writer::Antigravity, BRAIN, path, &steps(true));
        }),
        (
            "30 MB of chat and 2,000 other rollouts of these days",
            |it| {
                let mut rows = vec![prompt(1, None)];
                let output = "x".repeat(6_000);
                let tokens = [3, 50_000, 0, 1_000, 300];
                for i in 0..3_000 {
                    rows.extend(answer(
                        2 + i,
                        &format!("b{i}"),
                        &[text(), tool(&format!("t{i}"), "Bash")],
                        "tool_use",
                        &tokens,
                        None,
                    ));
                    let mut row = result(2 + i, &format!("t{i}"));
                    row["message"]["content"][0]["content"] = json!(output);
                    row["uuid"] = json!(format!("r{i}"));
                    rows.push(row);
                    it.used("anthropic", "claude-opus-5-5", tokens);
                }
                rows.extend(answer(3_100, "end", &[text()], "end_turn", &tokens, None));
                it.used("anthropic", "claude-opus-5-5", tokens);
                it.truth
                    .entry(("anthropic", "claude-opus-5-5"))
                    .and_modify(|sum| {
                        // The plain chat gave way to this one.
                        sum.iter_mut()
                            .zip([6, 43_000, 0, 3_800, 1_200])
                            .for_each(|(sum, less)| *sum -= less);
                    });
                it.file(Writer::Claude, CHAT, it.chat(), &rows);
                for i in 0..2_000 {
                    let id = format!("019b3000-0000-7000-9000-{i:012}");
                    let mut head = meta(1, &id);
                    head["payload"]["base_instructions"] = json!("x".repeat(20_000));
                    write(&it.rollout(&id), &[head]);
                }
            },
        ),
    ];
    for (i, (name, change)) in cases.iter().enumerate() {
        let home = root.join(format!("{i}"));
        let trail = Trail {
            program: program.clone(),
            home: home.clone(),
        };
        let mut mission = Mission::plain(&home);
        change(&mut mission);
        report += &format!(
            "{name}\n    truth {}\n    here  {}\n    trail {}\n",
            mission.truth(&trail),
            mission.here(&trail),
            mission.there(&trail)
        );
    }
    let trail = Trail {
        program,
        home: root.join("0"),
    };
    for (provider, model, tokens) in [
        ("anthropic", "claude-haiku-5-5", [100_000, 0, 0, 0, 0]),
        ("anthropic", "claude-haiku-5-5", [100_001, 0, 0, 0, 0]),
        ("anthropic", "claude-opus-5-5", [900_000, 0, 0, 0, 0]),
        ("anthropic", "claude-opus-5-5-medium", [100_000, 0, 0, 0, 0]),
        ("anthropic", "claude-opus-5-5[1m]", [100_000, 0, 0, 0, 0]),
        ("google", "claude-opus-5-5-medium", [100_000, 0, 0, 0, 0]),
        ("google", "gemini-4-neon-xhigh", [0, 0, 100_000, 0, 0]),
        ("openai", "gpt-6.3-astra", [272_001, 0, 0, 0, 0]),
    ] {
        let start = Instant::now();
        let rate = trail.rate(provider, model, tokens);
        report += &format!(
            "{provider} {model} {tokens:?}: {rate:?} in {:?}\n",
            start.elapsed()
        );
    }
    panic!("no failure, only the numbers:\n{report}");
}
