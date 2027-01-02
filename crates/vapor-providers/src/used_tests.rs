// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The rows here have the shape of what Claude Code 2.1.357, Codex 0.180.0, and Antigravity
//! 1.6.3 write. Everything in them is made up.

use super::*;
use proptest::prelude::*;
use serde_json::{Value, json};
use std::io::Write as _;

const OWN: &str = "019b0000-0000-7000-8000-000000000001";
const NOON: &str = "2026-12-20T12:00:00.250Z";

fn read(writer: Writer, rows: &[Value]) -> Vec<Answer> {
    let mut memory = Memory::default();
    let lines = rows.iter().map(Value::to_string);
    lines
        .flat_map(|line| writer.read(line.as_bytes(), OWN, &mut memory))
        .collect()
}

/// One of the calls that an answer took.
fn call_of(kind: &str, model: Option<&str>, read: u64, output: u64) -> Value {
    json!({
        "type": kind, "model": model, "input_tokens": 3, "output_tokens": output,
        "cache_read_input_tokens": read, "cache_creation_input_tokens": 1000,
        "cache_creation": {
            "ephemeral_1h_input_tokens": 900, "ephemeral_5m_input_tokens": 100
        }
    })
}

fn claude_row(request: &str, block: &str) -> Value {
    json!({
        "parentUuid": "u-0", "isSidechain": false, "type": "assistant", "uuid": block,
        "timestamp": NOON, "sessionId": OWN, "version": "2.1.357", "requestId": request,
        "message": {
            "id": format!("msg-{request}"), "type": "message", "role": "assistant",
            "model": "claude-opus-5-6", "content": [{"type": "text", "text": block}],
            "usage": {
                "input_tokens": 3, "cache_creation_input_tokens": 1000,
                "cache_read_input_tokens": 50_000, "output_tokens": 700,
                "server_tool_use": {"web_search_requests": 0, "web_fetch_requests": 0},
                "service_tier": "standard", "speed": "standard",
                "cache_creation": {
                    "ephemeral_1h_input_tokens": 900, "ephemeral_5m_input_tokens": 100
                },
                "iterations": [call_of("message", None, 50_000, 700)]
            }
        }
    })
}

#[test]
fn every_line_of_an_answer_has_the_same_id_and_the_same_numbers() {
    let rows = [
        claude_row("req-1", "a"),
        json!({"type": "user", "timestamp": NOON, "message": {"role": "user", "content": "\"usage\""}}),
        claude_row("req-1", "b"),
        claude_row("req-2", "c"),
    ];
    let answers = read(Writer::Claude, &rows);
    assert_eq!(answers.len(), 3);
    assert_eq!(answers[0], answers[1]);
    assert_ne!(answers[0].id, answers[2].id);
    let tokens = Tokens {
        input: 3,
        cache_read: 50_000,
        cache_write: 100,
        cache_write_hour: 900,
        output: 700,
    };
    assert_eq!(answers[0].tokens, Some(tokens));
    assert_eq!(answers[0].model, "claude-opus-5-6");
    assert_eq!(answers[0].at, 1_797_768_000);
}

#[test]
fn every_call_that_an_answer_took_counts_for_the_model_that_took_it() {
    let took = |calls: Value| {
        let mut row = claude_row("req-1", "a");
        row["message"]["usage"]["iterations"] = calls;
        read(Writer::Claude, &[row])
    };
    let usual = read(Writer::Claude, &[claude_row("req-1", "a")]);
    // An older Claude Code writes no list, and a newer one may write another.
    assert_eq!(took(json!([])), usual);
    assert_eq!(took(json!({"message": 1})), usual);

    // The conversation got shorter on the way to the answer.
    let answers = took(json!([
        call_of("compaction", None, 190_000, 3_500),
        call_of("message", None, 50_000, 700),
    ]));
    let tokens = Tokens {
        input: 6,
        cache_read: 240_000,
        cache_write: 200,
        cache_write_hour: 1_800,
        output: 4_200,
    };
    assert_eq!((answers.len(), answers[0].id), (1, usual[0].id));
    assert_eq!(answers[0].tokens, Some(tokens));

    // Another model declined, and wrote a little before it did.
    let answers = took(json!([
        call_of("message", Some("claude-fable-5-2"), 40_000, 90),
        call_of("fallback_message", Some("claude-opus-5-6"), 50_000, 700),
    ]));
    assert_eq!((answers.len(), &answers[0]), (2, &usual[0]));
    let other = &answers[1];
    assert_eq!(other.model, "claude-fable-5-2");
    let tokens = other.tokens.unwrap();
    assert_eq!((tokens.cache_read, tokens.output), (40_000, 90));
    assert_ne!(other.id, usual[0].id);
}

#[test]
fn an_answer_with_only_zeros_beside_its_calls_used_what_they_did() {
    let mut row = claude_row("req-1", "a");
    let usage = &mut row["message"]["usage"];
    for key in [
        "input_tokens",
        "output_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
    ] {
        usage[key] = json!(0);
    }
    let usual = read(Writer::Claude, &[claude_row("req-1", "a")]);
    assert_eq!(read(Writer::Claude, &[row]), usual);
}

#[test]
fn what_claude_code_wrote_itself_used_nothing() {
    let mut own_error = claude_row("req-1", "a");
    own_error["message"]["model"] = json!("<synthetic>");
    assert_eq!(read(Writer::Claude, &[own_error]), []);
}

#[test]
fn a_fork_has_the_same_answers_as_the_conversation_before_it() {
    let row = claude_row("req-1", "a");
    let mut copied = row.clone();
    copied["forkedFrom"] = json!({"sessionId": "other", "messageUuid": "a"});
    copied["sessionId"] = json!("another");
    assert_eq!(
        read(Writer::Claude, &[copied]),
        read(Writer::Claude, &[row])
    );
}

#[test]
fn a_shortened_conversation_or_an_answer_without_numbers_says_that_something_is_missing() {
    let boundary = json!({
        "type": "system", "subtype": "compact_boundary", "uuid": "c-1", "timestamp": NOON,
        "compactMetadata": {"trigger": "auto", "preTokens": 190_000, "postTokens": 9_000}
    });
    let silent = |usage: Option<Value>| {
        let mut row = claude_row("req-1", "a");
        let message = row["message"].as_object_mut().unwrap();
        message.remove("usage");
        message.extend(usage.map(|usage| ("usage".into(), usage)));
        row
    };
    let zeros = json!({"input_tokens": 0, "output_tokens": 0, "iterations": null});
    let rows = [
        boundary,
        silent(None),
        silent(Some(Value::Null)),
        silent(Some(zeros)),
    ];
    let answers = read(Writer::Claude, &rows);
    assert_eq!(answers.len(), 4);
    assert!(answers.iter().all(|answer| answer.tokens.is_none()));
    let zeros = read(Writer::Codex, &[codex_record(OWN, "resp-1", 0, 0, 0)]);
    assert_eq!((zeros.len(), zeros[0].tokens), (1, None));
}

#[test]
fn a_fast_answer_costs_more_than_its_tokens_say() {
    let usual = claude_row("req-1", "a");
    let mut fast = usual.clone();
    fast["message"]["usage"]["speed"] = json!("fast");
    let answers = read(Writer::Claude, &[fast.clone(), fast]);
    let [first, more, again @ ..] = &answers[..] else {
        panic!("{answers:?}");
    };
    assert_eq!(first, &read(Writer::Claude, &[usual])[0]);
    assert_eq!((more.tokens, &more.model), (None, &first.model));
    assert_eq!(again, [first.clone(), more.clone()]);

    // Codex says once how fast it is from then on. A helper starts with a copy of its parent.
    let from_here = |thread: &str, tier: &str| {
        json!({"timestamp": NOON, "type": "event_msg", "payload": {
            "type": "thread_settings_applied", "thread_id": thread,
            "thread_settings": {"model": "gpt-6.3-astra", "service_tier": tier}
        }})
    };
    let answer = |response: &str| codex_record(OWN, response, 1_000, 900, 40);
    let rows = [
        from_here(OWN, "default"),
        answer("resp-1"),
        from_here(OWN, "priority"),
        from_here("another", "default"),
        answer("resp-2"),
        from_here(OWN, "flex"),
        answer("resp-3"),
    ];
    let answers = read(Writer::Codex, &rows);
    let missing: Vec<_> = answers.iter().map(|a| a.tokens.is_none()).collect();
    assert_eq!(missing, [false, false, true, false]);
    let ids: std::collections::BTreeSet<_> = answers.iter().map(|a| a.id).collect();
    assert_eq!(ids.len(), 4);
}

/// One call that shortens a conversation: the model, what it was asked, and what came.
fn call(name: &str, came: Value) -> [Value; 3] {
    let row = |uuid: String, parent: String, attachment: Value| json!({"uuid": uuid, "parentUuid": parent, "timestamp": NOON, "attachment": attachment});
    let call =
        |key: &str, what: Value| json!({"type": "model_call", "source": "compact", key: what});
    let asked = json!({
        "type": "user", "uuid": format!("{name}-2"), "parentUuid": format!("{name}-1"),
        "timestamp": NOON, "message": {"role": "user", "content": "made up"}
    });
    [
        row(
            format!("{name}-1"),
            "x".into(),
            call("sent", json!({"model": "claude-opus-5-6"})),
        ),
        asked,
        row(format!("{name}-3"), format!("{name}-2"), call("came", came)),
    ]
}

#[test]
fn a_call_that_shortens_a_conversation_has_the_model_it_was_sent_to() {
    let usage = json!({
        "input_tokens": 20, "cache_read_input_tokens": 150_000,
        "cache_creation_input_tokens": 0, "output_tokens": 9_000
    });
    let [a1, a2, a3] = call(
        "a",
        json!({"requestId": "req-9", "isAnswered": true, "usage": usage}),
    );
    let [b1, b2, b3] = call("b", json!({"isSent": true}));
    // It was stopped, and what it had written by then still cost.
    let [c1, c2, c3] = call(
        "c",
        json!({"requestId": "req-8", "isAborted": true, "usage": usage}),
    );
    // Calls run at the same time, so their rows are mixed.
    let answers = read(Writer::ClaudeCalls, &[a1, b1, c1, c2, a2, b2, a3, b3, c3]);
    assert_eq!(answers.len(), 2);
    for answer in &answers {
        assert_eq!(answer.model, "claude-opus-5-6");
        assert_eq!(answer.tokens.unwrap().cache_read, 150_000);
        assert_eq!(answer.tokens.unwrap().output, 9_000);
    }
    // If Claude Code ever writes such a call into the conversation too, it is the same answer.
    let there = read(Writer::Claude, &[claude_row("req-9", "a")]);
    assert_eq!(there[0].id, answers[0].id);
}

#[test]
fn a_call_that_was_stopped_before_its_numbers_came_says_that_something_is_missing() {
    let stopped = json!({"requestId": "req-7", "isAnswered": false, "isAborted": true});
    let mut refused = stopped.clone();
    refused["isAborted"] = json!(false);
    refused["status"] = json!(529);
    let rows = [call("a", stopped), call("b", refused)].concat();
    let answers = read(Writer::ClaudeCalls, &rows);
    assert_eq!((answers.len(), answers[0].tokens), (1, None));
    assert_eq!(answers[0].model, "claude-opus-5-6");
}

#[test]
fn a_call_that_names_no_row_has_no_model() {
    let [_, _, came] = call(
        "a",
        json!({"requestId": "req-9", "usage": {"output_tokens": 5}}),
    );
    let answers = read(Writer::ClaudeCalls, &[came]);
    assert_eq!(answers[0].model, "");
}

fn codex_record(thread: &str, response: &str, input: u64, cached: u64, output: u64) -> Value {
    let usage = |times: u64| {
        json!({
            "input_tokens": input * times, "cached_input_tokens": cached * times,
            "cache_write_input_tokens": 0, "output_tokens": output * times,
            "reasoning_output_tokens": 10, "total_tokens": (input + output) * times
        })
    };
    json!({"ordinal": 7, "timestamp": NOON, "type": "token_usage_record", "payload": {
        "thread_id": thread, "turn_id": "t-1", "session_id": OWN, "root_turn_id": "t-1",
        "response_id": response, "model": "gpt-6.3-astra", "usage": usage(1),
        "turn_token_usage": usage(2), "thread_token_usage": usage(3)
    }})
}

fn codex_total(input: u64) -> Value {
    let usage = json!({
        "input_tokens": input, "cached_input_tokens": 0, "output_tokens": 50,
        "reasoning_output_tokens": 0, "total_tokens": input + 50
    });
    json!({"ordinal": 8, "timestamp": NOON, "type": "event_msg", "payload": {
        "type": "token_count", "rate_limits": null,
        "info": {"total_token_usage": usage, "last_token_usage": usage, "model_context_window": 272_000}
    }})
}

fn codex_meta(id: &str, parent: Option<&str>) -> Value {
    json!({"ordinal": 1, "timestamp": NOON, "type": "session_meta", "payload": {
        "id": id, "session_id": OWN, "parent_thread_id": parent, "forked_from_id": parent,
        "thread_source": if parent.is_some() { "subagent" } else { "user" },
        "cwd": "/w/app", "cli_version": "0.180.0"
    }})
}

#[test]
fn a_forked_rollout_counts_its_own_answers_and_no_running_total() {
    let rows = [
        codex_meta(OWN, Some("parent")),
        codex_meta("parent", None),
        codex_record("parent", "resp-0", 9_000, 0, 900),
        codex_record(OWN, "resp-1", 1_000, 800, 40),
        codex_total(10_000),
        codex_record(OWN, "resp-2", 1_100, 1_000, 60),
        codex_total(11_100),
    ];
    let answers = read(Writer::Codex, &rows);
    let tokens = |input, cache_read, output| {
        Some(Tokens {
            input,
            cache_read,
            output,
            ..Tokens::default()
        })
    };
    let found: Vec<_> = answers.iter().map(|answer| answer.tokens).collect();
    assert_eq!(found, [tokens(200, 800, 40), tokens(100, 1_000, 60)]);
    assert_eq!(answers[0].model, "gpt-6.3-astra");
}

// [usage.line] The two facts carried by the cursor must survive a restart
// at any boundary, including before a split or malformed record.
#[test]
fn a_foreign_or_broken_row_cannot_change_the_price_or_tier_after_reopening() {
    let tier = |thread: &str, speed: &str| {
        json!({
            "type": "event_msg", "timestamp": NOON, "payload": {
                "type": "thread_settings_applied", "thread_id": thread,
                "thread_settings": {"service_tier": speed}
            }
        })
    };
    let mut late = codex_record(OWN, "late", 6, 3, 2);
    late["timestamp"] = json!("not a timestamp");
    let mut bad = codex_record(OWN, "broken", 9, 9, 3);
    bad["payload"]["usage"]["cache_write_input_tokens"] = json!(u64::MAX);
    let rows = [
        codex_meta(OWN, Some("parent")),
        codex_total(400),
        tier(OWN, "priority"),
        tier("parent", "standard"),
        codex_record("parent", "foreign", 50, 2, 1),
        codex_record(OWN, "", 8, 1, 2),
        late,
        codex_record(OWN, "first", 10, 7, 8),
        tier(OWN, "standard"),
        bad,
        codex_total(900),
    ];
    let expected = read(Writer::Codex, &rows);
    assert_eq!(expected.len(), 3);
    assert_eq!(
        expected[0].tokens,
        Some(Tokens {
            input: 3,
            cache_read: 7,
            output: 8,
            ..Tokens::default()
        })
    );
    assert_eq!(expected[1].tokens, None);
    assert_ne!(expected[1].id, expected[0].id);
    assert_eq!(expected[2].id, id("codex", "broken"));
    assert_eq!(expected[2].tokens, None);
    for split in 0..=rows.len() {
        let mut memory = Memory::default();
        let mut answers = Vec::new();
        for part in [&rows[..split], &rows[split..]] {
            for row in part {
                answers.extend(Writer::Codex.read(row.to_string().as_bytes(), OWN, &mut memory));
            }
            let before = memory.clone();
            assert!(
                Writer::Codex
                    .read(br#"{"type":"token_usage_record""#, OWN, &mut memory)
                    .is_empty()
            );
            assert_eq!(memory, before);
            memory = serde_json::from_slice(&serde_json::to_vec(&memory).unwrap()).unwrap();
        }
        assert_eq!(answers, expected, "reopened after {split} lines");
    }
}

#[test]
fn a_codex_that_only_writes_totals_leaves_one_gap() {
    let answers = read(
        Writer::Codex,
        &[codex_meta(OWN, None), codex_total(500), codex_total(900)],
    );
    assert_eq!(answers.len(), 2);
    assert_eq!(answers[0].id, answers[1].id);
    assert_eq!(answers[0].tokens, None);
    // A helper starts with the total of its parent, whose own file says what that was.
    let helper = [
        codex_meta(OWN, Some("parent")),
        codex_total(500),
        codex_record(OWN, "resp-1", 100, 0, 5),
    ];
    assert_eq!(read(Writer::Codex, &helper).len(), 1);
    // Before its first answer, Codex tells about the limits alone.
    let mut empty = codex_total(0);
    empty["payload"]["info"].take();
    assert_eq!(read(Writer::Codex, &[empty]), []);
}

fn step(index: u64, kind: &str, more: Value) -> Value {
    let mut row = json!({
        "step_index": index, "source": "MODEL", "type": kind, "status": "DONE",
        "created_at": NOON, "content": "made up"
    });
    let all = row.as_object_mut().unwrap();
    all.extend(more.as_object().unwrap().clone());
    row
}

#[test]
fn antigravity_numbers_each_step_of_a_conversation() {
    let used = json!({"input_tokens": 400, "cache_read_tokens": 9_000, "output_tokens": 30});
    let mut planned = used.clone();
    planned["model"] = json!("gemini-4-neon-xhigh");
    let rows = [
        // No model answers in such a step, whatever it says.
        step(1, "USER_INPUT", json!({"content": "PLANNER_RESPONSE"})),
        step(2, "PLANNER_RESPONSE", planned),
        // The client shortened the conversation and doesn't say with which model.
        step(3, "CHECKPOINT", used),
        // A model answered, and nobody wrote down how much it used.
        step(
            4,
            "PLANNER_RESPONSE",
            json!({"model": "gemini-4-neon-xhigh"}),
        ),
    ];
    let answers = read(Writer::Antigravity, &rows);
    let models: Vec<_> = answers.iter().map(|answer| answer.model.as_str()).collect();
    assert_eq!(models, ["gemini-4-neon-xhigh", "", "gemini-4-neon-xhigh"]);
    assert_eq!(answers[2].tokens, None);
    let tokens = Tokens {
        input: 400,
        cache_read: 9_000,
        output: 30,
        ..Tokens::default()
    };
    assert_eq!(answers[0].tokens, Some(tokens));
    let mut memory = Memory::default();
    let line = rows[1].to_string();
    let other = Writer::Antigravity.read(line.as_bytes(), "another", &mut memory);
    assert_ne!(other[0].id, answers[0].id);
}

/// Reads a file to its end, in parts of about `limit` bytes.
fn rest(place: &mut Place, file: &std::path::Path, limit: u64) -> Vec<Answer> {
    let mut answers = Vec::new();
    loop {
        let mut file = File::open(file).unwrap();
        let (found, more) = place.read(&mut file, Writer::Claude, OWN, limit).unwrap();
        answers.extend(found);
        if !more {
            return answers;
        }
    }
}

fn ids(answers: &[Answer]) -> Vec<u64> {
    answers.iter().map(|answer| answer.id).collect()
}

fn names(names: &[&str]) -> Vec<u64> {
    names.iter().map(|name| id("claude", name)).collect()
}

#[test]
fn a_line_counts_when_its_end_is_there_and_never_again() {
    let dir = crate::claude_usage::test_dir();
    let path = dir.join("chat.jsonl");
    let line = |request: &str| format!("{}\n", claude_row(request, "a"));
    let (first, second) = (line("req-1"), line("req-2"));
    let (start, end) = second.split_at(100);
    let mut place = Place::default();
    std::fs::write(&path, format!("{first}{start}")).unwrap();
    assert_eq!(ids(&rest(&mut place, &path, 1)), names(&["req-1"]));
    // The daemon starts again and knows its place.
    let saved = serde_json::to_string(&place).unwrap();
    let mut place: Place = serde_json::from_str(&saved).unwrap();
    assert_eq!(rest(&mut place, &path, 1), []);
    let mut file = File::options().append(true).open(&path).unwrap();
    file.write_all(end.as_bytes()).unwrap();
    assert_eq!(ids(&rest(&mut place, &path, 1)), names(&["req-2"]));
}

#[test]
fn a_file_that_got_shorter_or_was_written_anew_is_read_from_its_beginning() {
    let dir = crate::claude_usage::test_dir();
    let path = dir.join("chat.jsonl");
    let write = |requests: &[&str]| {
        let lines = requests
            .iter()
            .map(|request| format!("{}\n", claude_row(request, "a")));
        std::fs::write(&path, lines.collect::<String>()).unwrap();
    };
    let mut place = Place::default();
    write(&["req-1", "req-2"]);
    assert_eq!(rest(&mut place, &path, 1).len(), 2);
    write(&["req-1"]);
    assert_eq!(ids(&rest(&mut place, &path, 1)), names(&["req-1"]));
    // As long as before and longer, but with other words.
    write(&["req-3", "req-4"]);
    assert_eq!(ids(&rest(&mut place, &path, 1)), names(&["req-3", "req-4"]));
}

#[test]
fn a_line_that_is_too_long_is_passed_over() {
    let dir = crate::claude_usage::test_dir();
    let path = dir.join("chat.jsonl");
    let picture = "x".repeat(LINE as usize * 2 + 7);
    let rows = [
        format!("{}\n", claude_row("req-1", &picture)),
        format!("{}\n", claude_row("req-2", "a")),
    ];
    std::fs::write(&path, rows.concat()).unwrap();
    assert_eq!(
        ids(&rest(&mut Place::default(), &path, 1)),
        names(&["req-2"])
    );
}

#[cfg(unix)]
#[test]
fn a_rollout_replaced_by_a_directory_keeps_its_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout.jsonl");
    let link = dir.path().join("link.jsonl");
    let first = codex_record(OWN, "first", 100, 20, 10);
    std::fs::write(&path, format!("{first}\n")).unwrap();
    std::os::unix::fs::symlink(&path, &link).unwrap();
    let mut reader = Reader::new(Writer::Codex, OWN);
    assert_eq!(reader.read(&link, u64::MAX).unwrap().0.len(), 1);
    let before = reader.clone();
    std::fs::rename(&path, dir.path().join("original")).unwrap();
    std::fs::create_dir(&path).unwrap();
    let error = reader.read(&link, u64::MAX).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(reader, before);
}

const WRITERS: [Writer; 4] = [
    Writer::Claude,
    Writer::ClaudeCalls,
    Writer::Codex,
    Writer::Antigravity,
];

fn any_value() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        any::<i64>().prop_map(Value::from),
        any::<u64>().prop_map(Value::from),
        any::<f64>().prop_map(Value::from),
        "[a-z\"\\\\é]{0,8}".prop_map(Value::from),
    ];
    leaf.prop_recursive(2, 8, 4, |inner| {
        prop::collection::vec(inner, 0..4).prop_map(Value::from)
    })
}

proptest! {
    // [sessions.live] [usage.line] Scanning bytes before validating a
    // candidate line must preserve matches at every offset.
    #[test]
    fn the_line_filter_matches_the_same_words(
        left in ".{0,120}", right in ".{0,120}", i in 0..=CODEX.words.len(),
    ) {
        let word = CODEX.words.get(i).copied().unwrap_or("unused");
        let text = format!("{left}{word}{right}");
        prop_assert_eq!(CODEX.matches(text.as_bytes()), CODEX.words.iter().any(|w| text.contains(w)));
    }

    #[test]
    fn any_bytes_are_read_without_a_panic(line in prop::collection::vec(any::<u8>(), 0..200)) {
        for writer in WRITERS {
            writer.read(&line, OWN, &mut Memory::default());
            agents::Tracker::default().observe(writer, OWN, &line);
        }
    }

    #[test]
    fn an_unfamiliar_agent_record_never_breaks_the_cursor(
        at in any::<prop::sample::Index>(), value in any_value(),
    ) {
        let mut row = json!({"timestamp":NOON,"type":"event_msg","payload":{"type":"item_completed",
            "item":{"type":"CollabAgentToolCall","agents_states":{"child":{"status":"running"}}}}});
        let mut paths = Vec::new();
        fields(&row, String::new(), &mut paths);
        *row.pointer_mut(at.get(&paths)).unwrap() = value;
        let mut tracker = agents::Tracker::default();
        tracker.observe(Writer::Codex, OWN, row.to_string().as_bytes());
        prop_assert!(tracker.latest.len() <= CALLS);
    }

    /// Wherever a client writes something else than today, the rest of the file still counts.
    #[test]
    fn a_field_of_another_type_is_no_panic(
        row in 0..5usize, at in any::<prop::sample::Index>(), value in any_value(),
    ) {
        let [sent, _, came] = call("a", json!({"requestId": "r", "usage": {"output_tokens": 5}}));
        let row = [claude_row("r", "a"), codex_record(OWN, "r", 9, 8, 7), codex_total(9), sent, came][row].clone();
        let mut paths = Vec::new();
        fields(&row, String::new(), &mut paths);
        let mut changed = row.clone();
        *changed.pointer_mut(at.get(&paths)).unwrap() = value;
        for writer in WRITERS {
            for row in [&changed, &row] {
                writer.read(row.to_string().as_bytes(), OWN, &mut Memory::default());
            }
        }
    }

    /// Numbers of another form are missing numbers, and no zero that nobody notices.
    #[test]
    fn an_answer_whose_numbers_changed_their_form_still_counts(
        row in 0..4usize, at in any::<prop::sample::Index>(), value in any_value(),
    ) {
        let used = json!({"input_tokens": 9, "output_tokens": 5});
        let [_, _, came] = call("a", json!({"requestId": "r", "usage": used}));
        let (writer, mut row, numbers) = [
            (Writer::Claude, claude_row("r", "a"), "/message/usage"),
            (Writer::ClaudeCalls, came, "/attachment/came/usage"),
            (Writer::Codex, codex_record(OWN, "r", 9, 8, 7), "/payload/usage"),
            (Writer::Antigravity, step(1, "PLANNER_RESPONSE", used), "/input_tokens"),
        ][row].clone();
        let mut paths = vec![numbers.to_owned()];
        fields(row.pointer(numbers).unwrap(), numbers.into(), &mut paths);
        *row.pointer_mut(at.get(&paths)).unwrap() = value;
        prop_assert!(!read(writer, &[row]).is_empty());
    }
}

fn fields(value: &Value, at: String, found: &mut Vec<String>) {
    let Some(object) = value.as_object() else {
        return;
    };
    for (name, value) in object {
        let at = format!("{at}/{name}");
        fields(value, at.clone(), found);
        found.push(at);
    }
}

// [missions.fuel]
#[test]
fn a_claude_manager_can_report_totals_without_a_breakdown() {
    let run = |models: Value, usage: Value| {
        of_run(
            ProviderKind::Claude,
            "asked",
            &json!({"modelUsage": models, "usage": usage}),
        )
    };
    let total = json!({"input_tokens": 120, "output_tokens": 27});
    let tokens = Tokens {
        input: 120,
        output: 27,
        ..Tokens::default()
    };
    assert_eq!(
        run(json!({}), total.clone()),
        Some(vec![("asked".into(), tokens)])
    );
    assert_eq!(
        run(json!({"answered": {}}), total.clone()),
        Some(vec![("answered".into(), tokens)])
    );
    assert_eq!(
        run(
            json!({"answered": {"inputTokens": 0, "outputTokens": 0}}),
            total.clone()
        ),
        Some(vec![("answered".into(), tokens)])
    );
    assert_eq!(
        run(json!({"answered": {}, "second": {}}), total),
        Some(vec![(String::new(), tokens)])
    );
    assert_eq!(run(json!({}), json!({})), None);
    assert_eq!(run(json!({"answered": {}}), Value::Null), None);
    assert_eq!(
        run(json!({"answered": {}, "second": {}}), Value::Null),
        None
    );
}

// [missions.fuel]
#[test]
fn an_incomplete_model_breakdown_keeps_the_unpriced_remainder() {
    let run = |models: Value, usage: Value| {
        of_run(
            ProviderKind::Claude,
            "asked",
            &json!({"modelUsage":models,"usage":usage}),
        )
        .unwrap()
    };
    let partial = run(
        json!({"first":{"inputTokens":20},"second":{}}),
        json!({"input_tokens":120,"output_tokens":27}),
    );
    assert_eq!(
        partial,
        [
            (
                "first".into(),
                Tokens {
                    input: 20,
                    ..Default::default()
                }
            ),
            (
                String::new(),
                Tokens {
                    input: 100,
                    output: 27,
                    ..Default::default()
                }
            ),
        ]
    );
    let unknown_time = run(
        json!({"first":{"inputTokens":20,"cacheCreationInputTokens":5}}),
        json!({"input_tokens":20,"cache_creation_input_tokens":5,"cache_creation":{"ephemeral_1h_input_tokens":6}}),
    );
    assert_eq!(
        unknown_time[0],
        (
            "first".into(),
            Tokens {
                input: 20,
                ..Default::default()
            }
        )
    );
    assert_eq!(unknown_time[1].0, "");
    assert_eq!(unknown_time[1].1.cache_write, 5);
}

// [missions.fuel] A cache read and a write cannot spend the same input.
#[test]
fn impossible_cache_counts_leave_a_gap_instead_of_a_price() {
    let mut record = codex_record(OWN, "one", 100, 80, 10);
    let usage = &mut record["payload"]["usage"];
    usage["cache_write_input_tokens"] = json!(40);
    assert_eq!(
        of_run(ProviderKind::Codex, "asked", &json!({"usage": usage})),
        None
    );
    assert_eq!(read(Writer::Codex, &[record])[0].tokens, None);
    let agy = json!({"result":{"usage":{"input_tokens":1, "cache_read_tokens":2}}});
    assert_eq!(of_run(ProviderKind::Antigravity, "asked", &agy), None);
    let bad = json!({"input_tokens": 3, "cache_creation_input_tokens": 5,
        "cache_creation": {"ephemeral_1h_input_tokens": 6}});
    let mut row = claude_row("req-1", "a");
    row["message"]["usage"] = bad.clone();
    assert_eq!(read(Writer::Claude, &[row])[0].tokens, None);
    let mut mixed = claude_row("req-2", "a");
    mixed["message"]["usage"]["iterations"] = json!([bad, call_of("message", None, 60, 50)]);
    let answers = read(Writer::Claude, &[mixed]);
    assert_eq!(answers[0].tokens.unwrap().output, 50);
    assert_eq!(answers[1].tokens, None);
    assert_ne!(answers[0].id, answers[1].id);
    assert_eq!(
        of_run(ProviderKind::Claude, "asked", &json!({"usage": bad})),
        None
    );
}

// [missions.fuel]
proptest! {
    #[test]
    fn cache_buckets_must_fit_the_input(input in any::<u64>(), read in any::<u64>(), write in any::<u64>()) {
        let usage = json!({
            "input_tokens": input, "cached_input_tokens": read,
            "cache_write_input_tokens": write, "output_tokens": 1,
        });
        let result = of_run(ProviderKind::Codex, "asked", &json!({"usage": usage}));
        let fits = u128::from(read) + u128::from(write) <= u128::from(input);
        prop_assert_eq!(result.is_some(), fits);
        if let Some(models) = result {
            let tokens = models[0].1;
            prop_assert_eq!(tokens.input + tokens.cache_read + tokens.cache_write, input);
        }
    }
}

#[test]
fn a_run_without_a_conversation_says_what_each_model_used() {
    let run = |client, frame: Value| of_run(client, "asked", &frame);
    let claude = json!({
        "type": "result", "subtype": "success", "num_turns": 2, "result": "made up",
        "usage": {
            "input_tokens": 12, "cache_read_input_tokens": 900,
            "cache_creation_input_tokens": 300, "output_tokens": 40,
            "cache_creation": {"ephemeral_1h_input_tokens": 300, "ephemeral_5m_input_tokens": 0}
        },
        "modelUsage": {
            "claude-haiku-5-5": {"inputTokens": 7, "outputTokens": 1, "cacheReadInputTokens": 0,
                "cacheCreationInputTokens": 0, "webSearchRequests": 0, "costUSD": 0.1},
            "claude-opus-5-6": {"inputTokens": 12, "outputTokens": 40, "cacheReadInputTokens": 900,
                "cacheCreationInputTokens": 300, "webSearchRequests": 0, "costUSD": 0.1}
        }
    });
    let little = Tokens {
        input: 7,
        output: 1,
        ..Tokens::default()
    };
    let all = Tokens {
        input: 12,
        cache_read: 900,
        cache_write_hour: 300,
        output: 40,
        ..Tokens::default()
    };
    let both = [
        ("claude-haiku-5-5".into(), little),
        ("claude-opus-5-6".into(), all),
    ];
    assert_eq!(run(ProviderKind::Claude, claude), Some(both.into()));

    let codex = json!({"type": "turn.completed", "usage": {
        "input_tokens": 1_000, "cached_input_tokens": 900, "output_tokens": 40,
        "reasoning_output_tokens": 30
    }});
    let antigravity = json!({"event": "result", "result": {"status": "SUCCESS", "usage": {
        "input_tokens": 1_000, "cache_read_tokens": 900, "output_tokens": 40,
        "thinking_tokens": 30, "total_tokens": 1_040
    }}});
    let one = Tokens {
        input: 100,
        cache_read: 900,
        output: 40,
        ..Tokens::default()
    };
    let one = Some(vec![("asked".to_owned(), one)]);
    assert_eq!(run(ProviderKind::Codex, codex), one);
    assert_eq!(run(ProviderKind::Antigravity, antigravity), one);
    let silent = [
        (ProviderKind::Claude, json!({"type": "result"})),
        (
            ProviderKind::Codex,
            json!({"type": "turn.completed", "usage": {}}),
        ),
        (
            ProviderKind::Antigravity,
            json!({"event": "result", "result": {}}),
        ),
    ];
    for (client, frame) in silent {
        assert_eq!(run(client, frame), None, "nobody knows");
    }
}

// [sessions.live] [usage.login] The session reader needs each helper's usage.
// Only the background meter needs to track which helpers are running.
#[test]
fn a_chart_follows_the_same_answers_without_tracking_agents() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("log.jsonl");
    let mut file = File::create(&path).unwrap();
    let mut meter = Reader::new(Writer::Codex, OWN);
    let mut chart = Reader::new(Writer::Codex, OWN);
    let header = codex_meta(OWN, Some("parent"));
    let parent = codex_record("parent", "copy", 900, 0, 1);
    let answer = codex_record(OWN, "first", 1_000, 800, 40);
    write!(file, "{header}\n{parent}\n{answer}").unwrap();
    for expected in [0, 1] {
        let mut found = 0;
        loop {
            let (rows, more) = meter.read(&path, 1).unwrap();
            found += rows.len();
            assert_eq!(chart.read_usage(&path, 1).unwrap(), (rows, more));
            assert_eq!(chart.at(), meter.at());
            if !more {
                break;
            }
        }
        assert_eq!(found, expected);
        writeln!(file).unwrap();
    }
    assert_eq!(meter.agents().count(), 1);
    assert_eq!(chart.agents().count(), 0);
}

// [usage.login] Agent counts use the same cursor as token totals. A command,
// side message, and malformed or partly written record start no agent.
#[test]
fn working_agents_follow_starts_finishes_and_the_saved_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("log.jsonl");
    let mut file = File::create(&path).unwrap();
    let mut reader = Reader::new(Writer::Codex, OWN);
    let seen = |r: &mut Reader| {
        r.read(&path, u64::MAX).unwrap();
        r.agents().filter(|a| a.running).count()
    };
    let item = |item| json!({"timestamp":NOON,"type":"event_msg","payload":{"type":"item_completed","item":item}});
    let status = |kind| {
        item(json!({"type":"SubAgentActivity","kind":kind,"agent_thread_id":"a","id":"call"}))
    };
    let began = status("started");
    write!(file, "{began}").unwrap();
    assert_eq!(seen(&mut reader), 0);
    writeln!(file, "\n{began}\nmalformed SubAgentActivity").unwrap();
    assert_eq!(seen(&mut reader), 1);
    let saved = serde_json::to_string(&reader).unwrap();
    let mut reader: Reader = serde_json::from_str(&saved).unwrap();
    let change = item(
        json!({"type":"CollabAgentToolCall","agents_states":{"a":{"status":"running"},"b":{"status":"running"}}}),
    );
    writeln!(file, "{change}").unwrap();
    assert_eq!(seen(&mut reader), 2);
    writeln!(file, "{}\n{}", status("completed"), status("interacted")).unwrap();
    assert_eq!(seen(&mut reader), 1);
    let wake = json!({"timestamp":NOON,"type":"response_item","payload":{"type":"function_call","name":"followup_task","call_id":"call"}});
    writeln!(file, "{wake}\n{}", status("interacted")).unwrap();
    assert_eq!(seen(&mut reader), 2);
    file.set_len(0).unwrap();
    assert_eq!(seen(&mut reader), 0);
}

#[test]
fn working_agents_exclude_background_commands_and_track_completions() {
    let claude = json!({"timestamp":NOON,"type":"user","toolUseResult":{"status":"async_launched","agentId":"helper"}});
    let shell =
        json!({"timestamp":NOON,"type":"user","toolUseResult":{"backgroundTaskId":"shell"}});
    let done = json!({"timestamp":NOON,"type":"attachment","attachment":{"taskId":"helper","status":"completed"}});
    let step = |kind, status, content| json!({"created_at":NOON,"type":kind,"status":status,"content":content});
    let agy = step(
        "GENERIC",
        "DONE",
        "Created the following subagent:\n{\"conversationId\": \"helper\"\n}",
    );
    let background = step(
        "GENERIC",
        "RUNNING",
        "Tool is running as a background task with task id: shell",
    );
    let news = step(
        "SYSTEM_MESSAGE",
        "DONE",
        "[Message] timestamp=now sender=helper priority=high content=done",
    );
    for (writer, start, other, finish) in [
        (Writer::Claude, claude, shell, done),
        (Writer::Antigravity, agy, background, news),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.jsonl");
        let mut file = File::create(&path).unwrap();
        let mut reader = Reader::new(writer, OWN);
        writeln!(file, "{start}\n{other}").unwrap();
        reader.read(&path, u64::MAX).unwrap();
        assert_eq!(reader.agents().filter(|a| a.running).count(), 1);
        writeln!(file, "{finish}").unwrap();
        reader.read(&path, u64::MAX).unwrap();
        assert_eq!(reader.agents().filter(|a| a.running).count(), 0);
    }
}

// [usage.login] A child has a copy of its parent's earlier turns. Only its
// own activity can refresh the start that its parent reported.
#[test]
fn working_agents_follow_the_child_without_inheriting_its_parent() {
    let mut child = agents::Tracker::default();
    let name = "child";
    let observe = |tracker: &mut agents::Tracker, row: &Value| {
        tracker.observe(Writer::Codex, name, row.to_string().as_bytes());
    };
    let mut meta = codex_meta(name, Some(OWN));
    observe(&mut child, &meta);
    observe(&mut child, &codex_record(OWN, "parent", 100, 20, 10));
    assert!(child.latest.is_empty());
    let start = json!({"type":"event_msg","timestamp":NOON,"payload":{"type":"task_started"}});
    observe(&mut child, &start);
    let usage = codex_record(name, "child", 100, 20, 10);
    observe(&mut child, &usage);
    assert_eq!(child.latest.len(), 1);
    assert!(child.latest[0].running);
    assert_eq!(child.latest[0].id, id("codex", name));
    let stop = json!({"type":"event_msg","timestamp":NOON,"payload":{"type":"task_complete"}});
    observe(&mut child, &stop);
    assert!(!child.latest[0].running);
    let mut side = agents::Tracker::default();
    meta["payload"]["thread_source"] = json!("tui_side_chat");
    observe(&mut side, &meta);
    observe(&mut side, &start);
    observe(&mut side, &usage);
    assert!(side.latest.is_empty());
}

// [usage.login] A delayed result can arrive after the helper accepted a follow-up.
#[test]
fn a_late_codex_result_cannot_end_another_turn() {
    for kind in [
        "task_complete",
        "turn_complete",
        "task_aborted",
        "turn_aborted",
    ] {
        let mut child = agents::Tracker::default();
        let name = "child";
        child.observe(
            Writer::Codex,
            name,
            codex_meta(name, Some(OWN)).to_string().as_bytes(),
        );
        let note = |child: &mut agents::Tracker, kind: &str, turn: &str| {
            let row =
                json!({"type":"event_msg","timestamp":NOON,"payload":{"type":kind,"turn_id":turn}});
            child.observe(Writer::Codex, name, row.to_string().as_bytes());
        };
        note(&mut child, "task_started", "first");
        note(&mut child, "turn_started", "second");
        let saved = serde_json::to_string(&child).unwrap();
        assert!(!saved.contains("second"));
        let mut child: agents::Tracker = serde_json::from_str(&saved).unwrap();
        note(&mut child, kind, "first");
        assert!(child.latest[0].running, "{kind}");
        note(&mut child, kind, "second");
        assert!(!child.latest[0].running, "{kind}");
    }
}

// [usage.login] Older cursors counted answers but saved no helper state.
#[test]
fn working_agents_recover_only_the_child_header_from_an_older_cursor() {
    let name = "child";
    let child = codex_meta(name, Some(OWN));
    let mut side = child.clone();
    side["payload"]["thread_source"] = json!("tui_side_chat");
    let event = |kind, at| json!({"type":"event_msg","timestamp":at,"payload":{"type":kind}});
    for (header, is_child) in [
        (child, true),
        (side, false),
        (codex_meta(name, None), false),
        (codex_meta("other", Some(OWN)), false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.jsonl");
        let mut file = File::create(&path).unwrap();
        let mut reader = Reader::new(Writer::Codex, name);
        let old = codex_record(name, "old", 100, 20, 10);
        writeln!(file, "{header}\n{old}").unwrap();
        assert_eq!(reader.read(&path, u64::MAX).unwrap().0.len(), 1);
        let mut saved = serde_json::to_value(&reader).unwrap();
        saved["place"].as_object_mut().unwrap().remove("agents");
        let mut reader: Reader = serde_json::from_value(saved).unwrap();

        let earlier = event("task_started", "2026-12-20T11:59:59Z");
        let parent = codex_record(OWN, "parent", 100, 20, 10);
        writeln!(file, "{earlier}\n{parent}").unwrap();
        assert_eq!(reader.read(&path, u64::MAX).unwrap(), (vec![], false));
        assert_eq!(reader.agents().count(), 0);

        writeln!(file, "{}", event("task_started", NOON)).unwrap();
        reader.read(&path, u64::MAX).unwrap();
        let running = |r: &Reader| {
            r.agents()
                .filter(|a| a.running)
                .map(|a| a.id)
                .collect::<Vec<_>>()
        };
        let expected = if is_child {
            vec![id("codex", name)]
        } else {
            vec![]
        };
        assert_eq!(running(&reader), expected);

        let mut reader: Reader =
            serde_json::from_value(serde_json::to_value(&reader).unwrap()).unwrap();
        let mut usage = codex_record(name, "new", 200, 40, 20);
        usage["timestamp"] = json!("2026-12-20T12:20:00Z");
        writeln!(file, "{usage}").unwrap();
        let (answers, _) = reader.read(&path, u64::MAX).unwrap();
        assert_eq!(ids(&answers), [id("codex", "new")]);
        assert_eq!(running(&reader), expected);
        if is_child {
            assert_eq!(reader.agents().next().unwrap().at_ms, answers[0].at * 1_000);
        }
        writeln!(file, "{}", event("task_complete", "2026-12-20T12:21:00Z")).unwrap();
        reader.read(&path, u64::MAX).unwrap();
        assert!(running(&reader).is_empty());
    }
}

#[test]
fn a_rollout_says_in_its_first_line_whom_it_helps() {
    let dir = tempfile::tempdir().unwrap();
    let day = dir.path().join("2026/12/20");
    std::fs::create_dir_all(&day).unwrap();
    let write = |name: &str, rows: &[Value]| {
        let rows = rows.iter().map(|row| format!("{row}\n"));
        std::fs::write(day.join(name), rows.collect::<String>()).unwrap();
    };
    let mut side = codex_meta("side", None);
    side["payload"]["session_id"] = json!("side");
    side["payload"]["thread_source"] = json!("tui_side_chat");
    side["payload"]["forked_from_id"] = json!(OWN);
    let mut other = codex_meta("other", None);
    other["payload"]["session_id"] = json!("other");
    other["payload"]["forked_from_id"] = json!(OWN);
    // A helper's helper names the conversation where all of it began, too.
    write("a.jsonl", &[codex_meta("helper", Some(OWN))]);
    write("f.jsonl", &[codex_meta("its helper", Some("helper"))]);
    write("b.jsonl", &[side]);
    write("c.jsonl", &[other]);
    write("d.jsonl.zst", &[]);
    write("e.jsonl", &[]);
    // A folder that is as old as this isn't listed again without a reason.
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    File::open(&day).unwrap().set_modified(past).unwrap();
    let mut helpers = Helpers::default();
    let reader = Reader::new(Writer::Codex, OWN);
    let mut look = || {
        helpers.rollouts(dir.path(), 1_797_768_000, 1_797_768_000);
        let its = helpers.of(&day.join("own.jsonl"), &reader);
        let its = its.into_iter().map(|(_, reader)| reader.own);
        its.collect::<std::collections::BTreeSet<_>>()
    };
    let all = ["helper", "its helper", "side"];
    assert_eq!(look(), all.map(String::from).into());
    assert_eq!(look(), [].into(), "they are known");
    // Codex was still at its first line.
    write("e.jsonl", &[codex_meta("late", Some(OWN))]);
    assert_eq!(look(), ["late".to_owned()].into());
}

// [usage.login] After a switch, both logins can have the same conversation.
#[test]
fn a_codex_helper_belongs_to_the_login_where_it_started() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first/sessions");
    let next = dir.path().join("next/sessions");
    let day = "2026/12/20";
    let root = |sessions: &std::path::Path| sessions.join(day).join("own.jsonl");
    for sessions in [&first, &next] {
        std::fs::create_dir_all(sessions.join(day)).unwrap();
        std::fs::write(root(sessions), codex_meta(OWN, None).to_string()).unwrap();
    }
    let helper = next.join(day).join("helper.jsonl");
    std::fs::write(&helper, codex_meta("helper", Some(OWN)).to_string()).unwrap();
    let mut helpers = Helpers::default();
    let reader = Reader::new(Writer::Codex, OWN);
    for sessions in [&first, &next] {
        helpers.rollouts(sessions, 1_797_768_000, 1_797_768_000);
    }
    assert_eq!(
        helpers.of(&root(&first), &reader),
        [(root(&first), reader.clone())]
    );
    let found = helpers.of(&root(&next), &reader);
    assert_eq!(found.len(), 2);
    assert!(found.contains(&(root(&next), reader.clone())));
    assert!(found.contains(&(helper, Reader::new(Writer::Codex, "helper"))));
    assert!(helpers.of(&root(&next), &reader).is_empty());
}
