// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Identify consecutive tool starts in one active Codex turn. Record order
//! distinguishes simultaneous calls. Only an allowlisted kind and count leave
//! this adapter. The caller supplies independently verified conversation IDs.

use crate::trail::uuid;
use serde::Deserialize;
use std::num::NonZeroU8;
use vapor_core::activity::{Client, ToolKind, kind_of};

const MAX_CALLS: usize = 64;

#[derive(Deserialize)]
struct Row<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(borrow)]
    payload: Metadata<'a>,
    thread_id: Option<&'a str>,
    turn_id: Option<&'a str>,
    thread_source: Option<&'a str>,
    parent_thread_id: Option<serde::de::IgnoredAny>,
    source: Option<&'a str>,
}

#[derive(Deserialize)]
struct Metadata<'a> {
    #[serde(rename = "type")]
    kind: Option<&'a str>,
    id: Option<&'a str>,
    thread_id: Option<&'a str>,
    turn_id: Option<&'a str>,
    call_id: Option<&'a str>,
    name: Option<&'a str>,
    phase: Option<&'a str>,
    thread_source: Option<&'a str>,
    parent_thread_id: Option<serde::de::IgnoredAny>,
    forked_from_id: Option<serde::de::IgnoredAny>,
    agent_path: Option<serde::de::IgnoredAny>,
    source: Option<&'a str>,
    originator: Option<&'a str>,
    cwd: Option<&'a str>,
    model_provider: Option<&'a str>,
    error: Option<serde::de::IgnoredAny>,
}

struct Start<'a> {
    id: &'a str,
    name: &'a str,
    custom: bool,
    returned: bool,
}

/// Opaque turn reference shared with the local steering offer.
#[must_use]
pub fn turn_token(thread: &str, turn: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("{thread}:{turn}"));
    format!("{digest:x}")[..32].to_owned()
}

/// A complete bounded snapshot of the current primary rollout is required.
/// The thread and turn must come from a live, unblocked client. Re-check that
/// binding before showing the result. Never infer either ID from file names.
///
/// A clipped or ambiguous turn cannot support a count. A return closes just
/// that call. Unknown tools break a group without supplying any display text.
// spec[impl session.activity.tools-summarized] spec[impl session.activity.no-arguments]
#[must_use]
pub fn active_tool_run(
    rollout: &[u8],
    thread: &str,
    token: &str,
    cwd: &str,
) -> Option<(ToolKind, NonZeroU8)> {
    if !uuid(thread)
        || !vapor_proto::selection_effects::request_id(token)
        || cwd.is_empty()
        || rollout.len() > crate::interrupted::DEFAULT_TAIL_BYTES
    {
        return None;
    }
    let mut open = None;
    let mut starts = Vec::<Start<'_>>::new();
    let mut since_response = 0;
    for (i, line) in rollout
        .strip_suffix(b"\n")?
        .split(|&b| b == b'\n')
        .enumerate()
    {
        let row = serde_json::from_slice::<Row<'_>>(line).ok()?;
        let p = row.payload;
        if row.thread_id.is_some_and(|id| id != thread)
            || p.thread_id.is_some_and(|id| id != thread)
            || row.parent_thread_id.is_some()
            || p.parent_thread_id.is_some()
            || p.forked_from_id.is_some()
            || p.agent_path.is_some()
            || [row.thread_source, p.thread_source]
                .into_iter()
                .flatten()
                .any(|s| s != "user")
            || [row.source, p.source]
                .into_iter()
                .flatten()
                .any(|s| s == "subagent")
        {
            return None;
        }
        if i == 0 {
            if row.kind != "session_meta"
                || p.id? != thread
                || p.source? != "cli"
                || p.originator? != "codex-tui"
                || p.cwd? != cwd
                || p.model_provider? != "openai"
            {
                return None;
            }
            continue;
        }
        if row.kind == "session_meta" {
            return None;
        }
        let start =
            row.kind == "event_msg" && matches!(p.kind, Some("task_started" | "turn_started"));
        if start {
            if open.is_some() {
                return None;
            }
            let turn = p.turn_id.filter(|id| uuid(id))?;
            if turn_token(thread, turn) == token {
                open = Some(turn);
            }
        }
        let Some(turn) = open else { continue };
        if row.turn_id.is_some_and(|id| id != turn)
            || p.turn_id.is_some_and(|id| id != turn)
            || p.error.is_some()
            || p.phase == Some("final_answer")
        {
            return None;
        }
        let kind = match (row.kind, p.kind) {
            (
                "event_msg",
                Some(
                    "task_complete" | "turn_complete" | "turn_aborted" | "task_aborted" | "error"
                    | "turn_failed" | "task_failed",
                ),
            ) => return None,
            (
                "response_item",
                Some(
                    kind @ ("function_call"
                    | "custom_tool_call"
                    | "function_call_output"
                    | "custom_tool_call_output"),
                ),
            ) => kind,
            ("response_item", Some("message"))
            | ("event_msg", Some("agent_message" | "user_message")) => {
                // Keep earlier identities for late results and redelivery. A
                // response starts a new group even when the next tool matches.
                since_response = starts.len();
                continue;
            }
            ("response_item", Some("reasoning")) | ("event_msg", Some(_)) | ("turn_context", _) => {
                continue;
            }
            _ => return None,
        };
        let id = p.call_id.filter(|s| crate::codex_timing::identifier(s))?;
        let custom = kind.starts_with("custom_");
        let result = kind.ends_with("_output");
        if let Some(previous) = starts.iter_mut().find(|call| call.id == id) {
            if previous.custom != custom || (!result && previous.name != p.name?) {
                return None;
            }
            previous.returned |= result;
        } else {
            if result || starts.len() == MAX_CALLS {
                return None;
            }
            starts.push(Start {
                id,
                name: p
                    .name
                    .filter(|name| !name.is_empty() && name.len() <= 128)?,
                custom,
                returned: false,
            });
        }
    }
    let starts = &starts[since_response..];
    let latest = starts.last()?;
    if latest.returned {
        return None;
    }
    let kind = kind_of(Client::Codex, latest.name)?;
    let count = starts
        .iter()
        .rev()
        .take_while(|s| kind_of(Client::Codex, s.name) == Some(kind))
        .count();
    Some((kind, NonZeroU8::new(u8::try_from(count).ok()?)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::{Value, json};

    const THREAD: &str = "11111111-2222-4333-8444-555555555555";
    const TURN: &str = "77777777-2222-4333-8444-555555555555";

    fn record(kind: &str, payload: Value) -> String {
        format!(
            "{}\n",
            json!({"type":kind, "timestamp":"2026-12-01T00:00:01.123Z", "payload":payload})
        )
    }

    fn header() -> String {
        record(
            "session_meta",
            json!({"id":THREAD,"source":"cli","thread_source":"user","originator":"codex-tui","cwd":"/work","model_provider":"openai"}),
        ) + &record("event_msg", json!({"type":"task_started","turn_id":TURN}))
            + &record(
                "event_msg",
                json!({"type":"user_message","message":"PRIVATE PROMPT"}),
            )
    }

    fn call(id: &str, name: &str) -> String {
        record(
            "response_item",
            json!({"type":"function_call","call_id":id,"name":name,
            "arguments":{"path":"PRIVATE ARGUMENT","type":"function_call","call_id":"fake","name":"exec_command"}}),
        )
    }

    fn result(id: &str) -> String {
        record(
            "response_item",
            json!({"type":"function_call_output","call_id":id,
            "output":{"type":"function_call","call_id":"fake","name":"exec_command","text":"PRIVATE OUTPUT"}}),
        )
    }

    fn run(text: &str) -> Option<(ToolKind, u8)> {
        active_tool_run(text.as_bytes(), THREAD, &turn_token(THREAD, TURN), "/work")
            .map(|(kind, n)| (kind, n.get()))
    }

    // spec[verify session.activity.tools-summarized] spec[verify session.activity.no-arguments]
    #[test]
    fn simultaneous_calls_keep_native_order_and_repeated_frames_add_nothing() {
        // These IDs sort in reverse order under Trail's hash. The native
        // sequence ends with two commands regardless of the timestamp tie.
        let tied = header()
            + &call("first", "read_file")
            + &call("third", "exec_command")
            + &call("second", "exec_command");
        assert_eq!(run(&tied), Some((ToolKind::Execute, 2)));
        let first = call("two", "read_file");
        let mut text = header() + &first + &result("two") + &call("one", "read_file");
        for _ in 0..5 {
            assert_eq!(run(&text), Some((ToolKind::Read, 2)));
        }
        text += &first;
        text += &result("two");
        assert_eq!(run(&text), Some((ToolKind::Read, 2)));
        text += &call("third", "grep_files");
        assert_eq!(run(&text), Some((ToolKind::Search, 1)));
        text += &call("m", "mcp__PRIVATE__tool");
        assert_eq!(run(&text), None);
        text += &call("four", "read_file");
        assert_eq!(run(&text), Some((ToolKind::Read, 1)));
        text += &result("four");
        text += &call("four", "read_file");
        assert_eq!(run(&text), None);
    }

    // spec[verify session.activity.tools-summarized]
    #[test]
    fn a_reply_resets_the_group_but_not_the_record_of_previous_calls() {
        for response in [
            record(
                "response_item",
                json!({"type":"message","role":"assistant"}),
            ),
            record("event_msg", json!({"type":"agent_message"})),
            record("event_msg", json!({"type":"user_message"})),
        ] {
            let before = call("first", "exec_command");
            let mut text = header() + &before + &response + &before;
            assert_eq!(run(&text), None);
            text += &call("second", "exec_command");
            text += &result("first");
            assert_eq!(run(&text), Some((ToolKind::Execute, 1)));
            text += &call("third", "exec_command");
            assert_eq!(run(&text), Some((ToolKind::Execute, 2)));
        }
    }

    #[test]
    fn an_incomplete_foreign_or_ambiguous_turn_has_no_count() {
        let ok = header() + &call("first", "exec_command");
        assert_eq!(run(&ok), Some((ToolKind::Execute, 1)));
        let token = turn_token(THREAD, TURN);
        assert!(active_tool_run(ok.as_bytes(), TURN, &token, "/work").is_none());
        assert!(active_tool_run(ok.as_bytes(), THREAD, &token, "/other").is_none());
        assert!(
            active_tool_run(ok.as_bytes(), THREAD, &turn_token(THREAD, THREAD), "/work").is_none()
        );
        assert!(active_tool_run(ok.as_bytes(), THREAD, THREAD, "/work").is_none());
        assert_eq!(run(ok.trim_end()), None);
        assert_eq!(run(&ok.replace("user\"", "subagent\"")), None);
        assert_eq!(run(&ok.replace("codex-tui", "background")), None);
        assert_eq!(run(&ok.replace("first", "invalid id")), None);
        for suffix in [
            call("first", "read_file"),
            result("missing"),
            header(),
            "{\n".to_owned(),
            record("event_msg", json!({"type":"task_started","turn_id":TURN})),
            record("event_msg", json!({"type":"turn_aborted"})),
            record("event_msg", json!({"type":"error"})),
            record("event_msg", json!({"type":"task_complete"})),
            record(
                "response_item",
                json!({"type":"message","phase":"final_answer"}),
            ),
            record(
                "response_item",
                json!({"type":"function_call","name":"","call_id":"third"}),
            ),
            record("turn_context", json!({"turn_id":THREAD})),
            record(
                "response_item",
                json!({"type":"function_call","name":"read_file"}),
            ),
            record(
                "response_item",
                json!({"type":"function_call","call_id":"x","thread_id":TURN,"name":"read_file"}),
            ),
            record("response_item", json!({"type":"web_search_call"})),
            record(
                "response_item",
                json!({"type":"custom_tool_call_output","call_id":"first"}),
            ),
            record(
                "response_item",
                json!({"type":"reasoning","content":"x".repeat(crate::interrupted::DEFAULT_TAIL_BYTES)}),
            ),
        ] {
            assert!(run(&(ok.clone() + &suffix)).is_none());
        }
        let mut many = header();
        for i in 0..MAX_CALLS {
            many += &call(&i.to_string(), "read_file");
        }
        assert_eq!(run(&many), Some((ToolKind::Read, 64)));
        assert_eq!(run(&(many + &call("overflow", "read_file"))), None);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]
        #[test]
        fn redelivery_and_returns_never_count_as_starts(
            sequence in prop::collection::vec((any::<bool>(), 0u8..4), 1..28)
        ) {
            let mut text = header();
            let mut expected = None;
            let mut count = 0;
            for (i, (read, repeats)) in sequence.into_iter().enumerate() {
                let (name, kind) = if read {
                    ("read_file", ToolKind::Read)
                } else {
                    ("apply_patch", ToolKind::Edit)
                };
                count = if expected == Some(kind) {count + 1} else {1};
                expected = Some(kind);
                let id = i.to_string();
                text += &call(&id, name).repeat(usize::from(repeats) + 1);
                if i > 0 {
                    text += &result(&(i - 1).to_string());
                }
            }
            prop_assert_eq!(run(&text), Some((expected.unwrap(), count)));
        }
    }
}
