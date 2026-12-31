// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use proptest::prelude::*;
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

// [sessions.reopen] A header, a worker, or an incomplete last line
// cannot take the place of the previous conversation.
#[test]
fn only_a_saved_main_turn_confirms_the_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let id = "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab";
    let path = profile.join("transcript.jsonl");
    let saved = |provider| has_saved_turn(provider, fs::File::open(&path).unwrap(), id);
    use vapor_proto::ProviderKind::{Antigravity, Claude, Codex};
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let request = r#"{"type":"user","message":{"role":"user","content":"Finish the export."}}"#;
    let header = r#"{"type":"session-owner"}
{"type":"progress"}
{"type":"user","sessionId":"other","message":{"content":"Another turn."}}
{"type":"user","isSidechain":true,"message":{"content":"Worker."}}
"#;
    for partial in ["", request, "{\"type\":\"user\""] {
        fs::write(&path, format!("{header}{partial}")).unwrap();
        assert!(!saved(Claude));
    }
    for size in [5, 300_000] {
        let snapshot = serde_json::json!({"type":"file-history-snapshot","data":"x".repeat(size)});
        fs::write(&path, format!("{header}{snapshot}\n{request}\n")).unwrap();
        assert!(saved(Claude));
    }
    let codex = json!({"type":"session_meta","payload":{"id":id,"source":"cli"}}).to_string();
    let asked =
        r#"{"type":"event_msg","payload":{"type":"user_message","message":"Finish the export."}}"#;
    for boot in [
        json!({"type":"session_meta","payload":{"id":"other"}}),
        json!({"type":"session_meta","payload":{"id":id,"source":"subagent"}}),
    ] {
        fs::write(&path, format!("{boot}\n{asked}\n")).unwrap();
        assert!(!saved(Codex));
    }
    for (provider, boot, request) in [
        (Codex, codex.as_str(), asked),
        (
            Antigravity,
            r#"{"type":"CHECKPOINT"}"#,
            r#"{"type":"USER_INPUT","status":"DONE","source":"USER","created_at":"2026-01-02T10:00:00Z","content":"Finish the export."}"#,
        ),
    ] {
        fs::write(&path, format!("{boot}\n")).unwrap();
        assert!(!saved(provider));
        fs::write(&path, format!("{boot}\n{request}\n")).unwrap();
        assert!(saved(provider), "{provider:?}");
    }
}

/// 2027-01-15T00:00:00Z.
const DAY_MS: u64 = 1_799_971_200_000;
/// Noon that day. Every fixture row is stamped within the day.
const NOW_MS: u64 = DAY_MS + 12 * 3_600_000;

fn stamp(at_ms: u64) -> String {
    let of_day = at_ms - DAY_MS;
    assert!(of_day < 86_400_000);
    format!(
        "2027-01-15T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3_600_000,
        of_day / 60_000 % 60,
        of_day / 1000 % 60,
        of_day % 1000
    )
}

fn lines(rows: &[Value]) -> String {
    use crate::completed_turn::antigravity_rows::framed;
    (rows.iter())
        .map(|row| format!("{}\n", framed(row)))
        .collect()
}

/// Codex 0.180 passes on this answer in two forms, over HTTP and over its socket, for a turn and
/// for the request before it that shortens a long conversation.
#[test]
fn a_conversation_that_the_service_cannot_read_is_no_limit_and_no_unknown_error() {
    let answer = |code: &str| {
        json!({"message":"The encrypted content could not be verified. Reason: Encrypted content \
                          could not be decrypted or parsed.",
               "type":"invalid_request_error","param":null,"code":code})
    };
    let row = |message: String| {
        let mut row = failed(1_000, json!("other"));
        row["payload"]["error"]["message"] = json!(message);
        row
    };
    let read = |rows: &[Value]| codex_turn_failure(&lines(rows));
    let code = "invalid_encrypted_content";
    for body in [
        json!({"error":answer(code)}),
        json!({"type":"error","status":400,"error":answer(code)}),
    ] {
        let pretty = serde_json::to_string_pretty(&body).unwrap();
        for message in [
            body.to_string(),
            format!("Error running remote compact task: {pretty}"),
            pretty,
        ] {
            let row = row(message);
            let failure = read(std::slice::from_ref(&row)).unwrap();
            well_formed(&failure);
            assert_eq!(failure.kind, FailureKind::ConversationRefused);
            assert!(failure.kind.can_move() && !failure.kind.login_blocked());
            assert!(matches!(
                decide(&failure, &[], None, NOW_MS),
                LeaveToPerson(_)
            ));
            assert_eq!(read(&[row, started(0)]), None);
        }
    }
    for message in [
        json!({"error":answer("unsupported_value")}).to_string(),
        format!("The tool said {code}"),
        format!("{{\"note\":\"{code}\"}}"),
    ] {
        assert_eq!(read(&[row(message)]), None);
    }
}

#[test]
fn a_failure_while_codex_shortens_a_conversation_is_read_like_any_other() {
    let signed_out = "Your access token could not be refreshed. Please log out and sign in again.";
    for (why, kind) in [
        (
            "stream disconnected before completion: reset",
            FailureKind::Transient,
        ),
        ("Your account has been suspended.", FailureKind::AccountHeld),
        (signed_out, FailureKind::SignInExpired),
    ] {
        let mut row = failed(1_000, json!("other"));
        let words = format!("Error running remote compact task: {why}");
        row["payload"]["error"]["message"] = json!(words);
        let failure = codex_turn_failure(&lines(&[row]));
        assert_eq!(failure.map(|failure| failure.kind), Some(kind), "{why}");
    }
}

#[test]
fn unfamiliar_failures_only_report_the_clients_redacted_words_until_work_resumes() {
    use vapor_proto::ProviderKind::{Antigravity, Claude, Codex};

    let words = format!(
        "Request\n refused\tpassword=sample-value \u{1b}{}",
        "界".repeat(150)
    );
    let error = worded(
        api_error(1_000, "invalid_request", Value::Null, json!(400)),
        &words,
    );
    let mut end = failed(1_000, json!("other"));
    end["payload"]["error"]["message"] = json!(words);
    let step_error = agy_failed(1, T, &words);
    for (provider, row, next) in [
        (Claude, error.clone(), prompt(0)),
        (Codex, end, started(0)),
        (
            Antigravity,
            step_error,
            step(2, T + 1, "PLANNER_RESPONSE", "MODEL"),
        ),
    ] {
        let read = |tail: &str| session_failure(provider, tail, Some(SESSION));
        let tail = lines(std::slice::from_ref(&row));
        let failure = read(&tail).unwrap();
        assert_eq!(failure.kind, FailureKind::Unrecognized);
        assert!(!failure.kind.can_move());
        assert!(matches!(
            decide(&failure, &[], None, NOW_MS),
            LeaveToPerson(_)
        ));
        assert!(
            failure
                .summary
                .starts_with("Request refused password=[redacted] ")
        );
        assert_eq!(failure.summary.chars().count(), 120);
        assert!(!failure.summary.chars().any(char::is_control));
        assert_eq!(read(tail.trim_end()), None);
        assert_eq!(read(&lines(&[row, next])), None);
    }
    assert_eq!(
        session_failure(Claude, &lines(std::slice::from_ref(&error)), Some("other")),
        None
    );
    let mut tool = error;
    tool["message"]["content"][0]["type"] = json!("tool_result");
    assert_eq!(
        session_failure(Claude, &lines(&[tool]), Some(SESSION)),
        None
    );
    let canceled = agy_failed(1, T, "Canceled by user");
    assert_eq!(
        session_failure(Antigravity, &lines(&[canceled]), None),
        None
    );
    // A cut before redaction would lose the host and expose the password.
    let prefix = format!("{} https://", "界".repeat(101));
    let url = format!("{prefix}a:example-value@example.invalid/");
    assert_eq!(unrecognized(&url).unwrap(), format!("{prefix}[redacted]"));
}

#[test]
fn only_a_fresh_terminal_error_can_corroborate_the_final_screen_on_exit() {
    let record = |message| {
        json!({
            "timestamp":stamp(NOW_MS),"type":"event_msg",
            "payload":{"type":"task_complete","last_agent_message":null,
                       "error":{"message":message}}
        })
    };
    let matches = |s: &str| codex_exit_matches_notice(s, NOW_MS - 1);
    for text in [
        "You've hit your usage limit.",
        "You’ve hit your usage limit.",
        "You hit your usage limit.",
    ] {
        let row = record(text);
        let tail = lines(std::slice::from_ref(&row));
        assert!(matches(&tail));
        assert!(codex_turn_failure(&tail).is_none());
        assert!(!codex_exit_matches_notice(&tail, NOW_MS));
        assert!(!matches(tail.trim_end()));
        assert!(!matches(&format!("{tail}{{")));
        assert!(!matches(&format!("{tail}{{}}\n")));
        let mut different = row.clone();
        different["payload"]["error"]["codex_error_info"] = json!("server_overloaded");
        assert!(!matches(&lines(&[different])));
        let mut answered = row.clone();
        answered["payload"]["last_agent_message"] = json!("Done");
        assert!(!matches(&lines(&[answered])));
        let mut quoted = row;
        quoted["type"] = json!("response_item");
        assert!(!matches(&lines(&[quoted])));
    }
    for text in [
        "usage limit",
        "You've hit your usage limit. Do something else.",
        "You hit your limit.",
    ] {
        assert!(!matches(&lines(&[record(text)])));
    }
}

#[test]
fn late_records_from_a_closed_turn_cannot_erase_an_active_refusal() {
    let event =
        |payload: Value| json!({"timestamp":stamp(NOW_MS),"type":"event_msg","payload":payload});
    let prefix = [
        event(
            json!({"type":"task_complete","turn_id":"old","last_agent_message":"First build passed."}),
        ),
        event(json!({"type":"task_started","turn_id":"new"})),
        event(json!({"type":"user_message","turn_id":"new","message":"Check the budget."})),
        event(json!({"type":"error","turn_id":"new","codex_error_info":"usage_limit_exceeded"})),
    ];
    let raw = lines(&prefix);
    let refusal = codex_turn_failure(&raw).unwrap();
    for echo in [
        event(json!({"type":"turn_aborted","turn_id":"old"})),
        event(json!({"type":"user_message","turn_id":"old","message":"Use the previous build."})),
        json!({"type":"response_item","payload":{"type":"message","role":"user","turn_id":"old","content":"Use the previous build."}}),
    ] {
        let tail = raw.clone() + &lines(std::slice::from_ref(&echo));
        assert_eq!(codex_turn_failure(&tail).as_ref(), Some(&refusal));
        assert!(codex_limit_still_current(&tail, NOW_MS - 1, None));
        for (error, message_only) in [
            (json!({"codex_error_info":"usage_limit_exceeded"}), false),
            (json!({"message":"You've hit your usage limit."}), true),
        ] {
            let end = event(json!({"type":"task_complete","turn_id":"new","error":error}));
            let completed = lines(&prefix[..3]) + &lines(&[end, echo.clone()]);
            assert_eq!(codex_turn_failure(&completed).is_some(), !message_only);
            assert_eq!(
                codex_exit_matches_notice(&completed, NOW_MS - 1),
                message_only
            );
        }
        for id in ["new", "other", ""] {
            let mut active = echo.clone();
            active["payload"]["turn_id"] = json!(id);
            let current = raw.clone() + &lines(&[active]);
            assert!(codex_turn_failure(&current).is_none());
            assert!(!codex_limit_still_current(&current, NOW_MS - 1, None));
        }
    }
    let work = event(json!({"type":"agent_message","message":"Work resumed."}));
    let echo = event(json!({"type":"turn_aborted","turn_id":"old"}));
    assert!(codex_turn_failure(&(raw + &lines(&[work, echo]))).is_none());
}

#[test]
fn a_refusal_cannot_reopen_an_aborted_or_different_codex_turn() {
    let event =
        |payload: Value| json!({"timestamp":stamp(NOW_MS),"type":"event_msg","payload":payload});
    let start = event(json!({"type":"task_started","turn_id":"current"}));
    let user = event(json!({"type":"user_message","message":"verify release budgets"}));
    let cancel = event(json!({"type":"turn_aborted","turn_id":"current"}));
    let error = json!({"message":"You've hit your usage limit."});
    for (name, mut rows, id, allowed) in [
        ("unlabelled", vec![user.clone()], None, true),
        (
            "matching",
            vec![start.clone(), user.clone()],
            Some("current"),
            true,
        ),
        (
            "a delayed cancellation of a closed turn",
            vec![
                event(json!({"type":"task_complete","turn_id":"old","last_agent_message":"Done."})),
                start.clone(),
                user.clone(),
                event(json!({"type":"turn_aborted","turn_id":"old"})),
            ],
            Some("current"),
            true,
        ),
        (
            "a delayed user record of a closed turn",
            vec![
                event(json!({"type":"task_complete","turn_id":"old","last_agent_message":"Done."})),
                start.clone(),
                user.clone(),
                event(
                    json!({"type":"user_message","turn_id":"old","message":"A previous request."}),
                ),
            ],
            Some("current"),
            true,
        ),
        (
            "wrong id",
            vec![start.clone(), user.clone()],
            Some("old"),
            false,
        ),
        (
            "delayed",
            vec![start.clone(), user.clone(), cancel.clone()],
            Some("old"),
            false,
        ),
        (
            "same id after abort",
            vec![start.clone(), user.clone(), cancel.clone()],
            Some("current"),
            false,
        ),
        (
            "unlabelled after abort",
            vec![start.clone(), user.clone(), cancel.clone()],
            None,
            false,
        ),
        (
            "repeated start",
            vec![start.clone(), user.clone(), cancel.clone(), start.clone()],
            Some("current"),
            false,
        ),
        (
            "new turn",
            vec![
                start.clone(),
                user.clone(),
                cancel.clone(),
                event(json!({"type":"turn_started","turn_id":"next"})),
                user.clone(),
            ],
            Some("next"),
            true,
        ),
        (
            "new tagged request after abort",
            vec![
                start.clone(),
                user.clone(),
                cancel.clone(),
                event(
                    json!({"type":"user_message","message":"Use the latest build.","turn_id":"next"}),
                ),
            ],
            Some("next"),
            true,
        ),
        (
            "same request explicitly resubmitted in another turn",
            vec![
                start.clone(),
                user.clone(),
                cancel.clone(),
                event(
                    json!({"type":"user_message","message":"verify release budgets","turn_id":"next"}),
                ),
            ],
            Some("next"),
            true,
        ),
        (
            "new request",
            vec![
                start.clone(),
                user.clone(),
                cancel.clone(),
                event(json!({"type":"user_message","message":"check the latest changes"})),
            ],
            None,
            true,
        ),
    ] {
        let mut end = event(json!({"type":"task_complete","error":error}));
        if let Some(id) = id {
            end["payload"]["turn_id"] = json!(id);
        }
        rows.push(end.clone());
        let tail = lines(&rows);
        assert_eq!(
            codex_exit_matches_notice(&tail, NOW_MS - 1),
            allowed,
            "{name}"
        );
        assert_eq!(
            codex_limit_still_current(&tail, NOW_MS, None),
            allowed,
            "{name}"
        );
        assert_eq!(codex_turn_failure(&tail), None, "{name}");
        rows.pop();
        end["payload"]["error"]["codex_error_info"] = json!("usage_limit_exceeded");
        let mut bare = event(end["payload"]["error"].clone());
        bare["payload"]["type"] = json!("error");
        bare["payload"]["turn_id"] = end["payload"]["turn_id"].clone();
        for refusal in [end, bare] {
            rows.push(refusal);
            let tail = lines(&rows);
            assert_eq!(
                kind(codex_turn_failure(&tail)),
                allowed.then_some(FailureKind::UsageLimit),
                "{name}"
            );
            assert_eq!(
                codex_limit_still_current(&tail, NOW_MS, None),
                allowed,
                "{name}"
            );
            rows.pop();
        }
    }
}

#[test]
fn a_late_error_stays_rejected_through_empty_completions_and_request_echoes() {
    let context = json!({"type":"turn_context","payload":{"turn_id":"current"}});
    let start = codex(7, json!({"type":"turn_started","turn_id":"current"}));
    let user = codex(
        6,
        json!({"type":"user_message","message":"Finish the tests."}),
    );
    let abort = codex(5, json!({"type":"task_aborted","turn_id":"current"}));
    let echo = json!({"type":"response_item","payload":{"type":"message","role":"user",
        "content":[{"type":"input_text","text":"Finish the tests."}]}});
    let error = json!({"codex_error_info":"usage_limit_exceeded"});
    let mut nested = error.clone();
    nested["turn_id"] = json!("old");
    let failed = codex(
        2,
        json!({"type":"task_complete","turn_id":"old","error":error}),
    );
    let unnamed = codex(2, json!({"type":"task_complete","error":error}));
    let bare = codex(
        2,
        json!({"type":"error","turn_id":"old","codex_error_info":"usage_limit_exceeded"}),
    );
    let check = |rows: &[Value], expected: bool| {
        let tail = lines(rows);
        assert_eq!(
            kind(codex_turn_failure(&tail)),
            expected.then_some(FailureKind::UsageLimit),
            "{tail}"
        );
        assert_eq!(
            codex_limit_still_current(&tail, NOW_MS, None),
            expected,
            "{tail}"
        );
    };
    for id in [json!("current"), Value::Null] {
        let end = codex(1, json!({"type":"turn_complete","turn_id":id}));
        check(
            &[start.clone(), user.clone(), bare.clone(), end.clone()],
            false,
        );
        let mut current = bare.clone();
        current["payload"]["turn_id"] = json!("current");
        check(&[start.clone(), user.clone(), current, end], true);
    }
    check(
        &[
            start.clone(),
            user.clone(),
            abort.clone(),
            echo.clone(),
            unnamed.clone(),
        ],
        false,
    );
    check(&[context.clone(), user.clone(), failed.clone()], false);
    check(&[user.clone(), context.clone(), failed.clone()], false);
    check(&[context.clone(), user.clone(), unnamed.clone()], true);
    check(
        &[
            start.clone(),
            user.clone(),
            codex(
                1,
                json!({"type":"turn_complete","turn_id":"current","error":nested}),
            ),
        ],
        false,
    );
    let next = codex(4, json!({"type":"task_started","turn_id":"next"}));
    check(&[start, user, abort, next, echo, unnamed], true);
}

#[test]
fn the_native_abort_message_and_conflicting_error_ids_block_refusal_replay() {
    let request = codex(
        5,
        json!({"type":"user_message","message":"Finish the tests."}),
    );
    let bare = codex(
        3,
        json!({"type":"error","turn_id":"old","codex_error_info":"usage_limit_exceeded"}),
    );
    let end = |id| codex(2, json!({"type":"turn_complete","turn_id":id}));
    let check = |rows: &[Value], allowed: bool| {
        let tail = lines(rows);
        assert_eq!(
            kind(codex_turn_failure(&tail)),
            allowed.then_some(FailureKind::UsageLimit),
            "{tail}"
        );
        assert_eq!(
            codex_limit_still_current(&tail, NOW_MS, None),
            allowed,
            "{tail}"
        );
    };
    check(&[request.clone(), bare.clone(), end("current")], false);
    check(&[request.clone(), bare.clone(), end("old")], true);
    let marker = "<turn_aborted>\nThe person interrupted this turn.\n</turn_aborted>";
    for (role, content, allowed) in [
        ("user", json!(marker), false),
        ("user", json!([{"type":"input_text","text":marker}]), false),
        ("assistant", json!(marker), true),
        ("user", json!(format!("Explain this line: {marker}")), true),
    ] {
        let message = json!({"type":"response_item","payload":{"type":"message","role":role,"content":content}});
        check(&[request.clone(), message, bare.clone()], allowed);
    }
}

#[test]
fn a_disputed_answer_allows_a_visible_limit_to_recap_without_resuming() {
    let end = |message| {
        codex(
            1,
            json!({"type":"task_complete","turn_id":"t","last_agent_message":message}),
        )
    };
    let tail = lines(&[end("First result."), end("Contradictory result.")]);
    assert!(crate::codex::turn_status(&tail).waiting());
    assert!(codex_limit_still_current(&tail, NOW_MS, None));
    assert_eq!(codex_turn_failure(&tail), None);
    assert!(!codex_exit_matches_notice(&tail, NOW_MS - 5));
    let abort = lines(&[codex(1, json!({"type":"task_aborted"}))]);
    assert!(!codex_limit_still_current(&abort, NOW_MS, None));
}

/// The count of a transient failure, and nothing for any other outcome.
fn transient(failure: Option<TurnFailure>) -> Option<u32> {
    failure
        .filter(|failure| failure.kind == FailureKind::Transient)
        .map(|failure| failure.recent)
}

fn kind(failure: Option<TurnFailure>) -> Option<FailureKind> {
    failure.map(|failure| failure.kind)
}

fn well_formed(failure: &TurnFailure) {
    assert_eq!(failure.id.len(), 64);
    assert!(failure.id.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(
        failure.summary.chars().count() <= 120,
        "{}",
        failure.summary
    );
    assert!(!failure.summary.is_empty());
    assert!(!failure.summary.contains(['\n', '\r']));
    assert!(failure.recent >= 1);
}

#[test]
fn record_times_are_read_to_the_millisecond() {
    let ms = |stamp: &str| record_ms(&json!(stamp));
    assert_eq!(ms("2001-09-09T01:46:40Z"), Some(1_000_000_000_000));
    assert_eq!(ms("2033-05-18T03:33:20.123Z"), Some(2_000_000_000_123));
    assert_eq!(ms("2033-05-18T03:33:20.123456Z"), Some(2_000_000_000_123));
    assert_eq!(ms("2033-05-18T05:33:20.5+02:00"), Some(2_000_000_000_500));
    assert_eq!(ms("2033-05-17T22:33:20-05:00"), Some(2_000_000_000_000));
    assert_eq!(ms(&stamp(NOW_MS)), Some(NOW_MS));
    assert_eq!(ms(&stamp(NOW_MS - 5_007)), Some(NOW_MS - 5_007));
    for unreadable in ["", "yesterday", "2033-05-18", "2033-05-18T03:33:20"] {
        assert_eq!(ms(unreadable), None, "{unreadable}");
    }
    // Twenty bytes whose seconds are one wide character.
    assert_eq!(ms("2026-01-01T00:00:\u{20ac}"), None);
    assert_eq!(record_ms(&json!(1_800_000_000)), None);
    assert_eq!(record_ms(&Value::Null), None);
}

// ---------------------------------------------------------------------------------------
// Codex
// ---------------------------------------------------------------------------------------

fn codex(ago_ms: u64, payload: Value) -> Value {
    json!({"type":"event_msg","timestamp":stamp(NOW_MS - ago_ms),"payload":payload})
}

fn started(ago_ms: u64) -> Value {
    codex(ago_ms, json!({"type":"task_started"}))
}

fn failed(ago_ms: u64, info: Value) -> Value {
    codex(
        ago_ms,
        json!({"type":"task_complete","last_agent_message":null,
               "error":{"message":"stream disconnected before completion: error sending request","codex_error_info":info}}),
    )
}

fn codex_recent(rows: &[Value]) -> Option<u32> {
    transient(codex_turn_failure(&lines(rows)))
}

fn codex_quota_end() -> Value {
    let mut end = failed(2_000, json!("usage_limit_exceeded"));
    end["payload"]["turn_id"] = json!("build");
    end
}

fn prior_command_exit(ago_ms: u64, process: u32) -> Value {
    codex(
        ago_ms,
        json!({
            "type":"item_completed","turn_id":"build",
            "started_at_ms":NOW_MS - 4_000,"completed_at_ms":NOW_MS - ago_ms,
            "item":{"type":"CommandExecution","source":"unified_exec_startup",
                    "id":format!("command-{process}"), "process_id":process.to_string(),
                    "status":"completed"}
        }),
    )
}

#[test]
fn late_codex_command_exits_keep_the_same_turns_usage_limit() {
    let mut rows = vec![
        codex(5_000, json!({"type":"task_started","turn_id":"build"})),
        codex_quota_end(),
    ];
    let refusal = codex_turn_failure(&lines(&rows)).unwrap();
    assert_eq!(refusal.kind, FailureKind::UsageLimit);
    for process in 1..=4 {
        rows.push(prior_command_exit(1_500 - 250 * process as u64, process));
        let tail = lines(&rows);
        assert_eq!(codex_turn_failure(&tail).as_ref(), Some(&refusal));
        assert!(codex_failure_candidate(&tail));
        assert!(codex_limit_still_current(&tail, refusal.at_ms, None));
        assert!(codex_turn_failure(tail.trim_end()).is_none());
        assert!(!codex_limit_still_current(
            tail.trim_end(),
            refusal.at_ms,
            None
        ));
    }
}

#[test]
// [limit.switch] The next message can reach Codex before the previous commands exit.
fn late_codex_exits_across_two_refusals_preserve_only_the_latest_failure() {
    let first = codex_quota_end();
    let next = codex(1_800, json!({"type":"task_started","turn_id":"notice"}));
    let mut refused = failed(1_500, json!("usage_limit_exceeded"));
    refused["payload"]["turn_id"] = json!("notice");
    let mut rows = vec![
        codex(5_000, json!({"type":"task_started","turn_id":"build"})),
        first,
        codex(1_900, json!({"type":"thread_settings_applied"})),
        next,
        codex(
            1_700,
            json!({"type":"item_completed","turn_id":"notice",
            "item":{"type":"UserMessage","content":[{"type":"text","text":"Vapor: A pull request merged."}]}}),
        ),
        codex(1_600, json!({"type":"token_count"})),
        refused,
    ];
    let latest = codex_turn_failure(&lines(&rows)).unwrap();
    assert_eq!(latest.at_ms, NOW_MS - 1_500);
    for i in 1..=3 {
        rows.push(prior_command_exit(1_500 - 400 * i as u64, i));
        let log = lines(&rows);
        assert!(codex_limit_still_current(&log, NOW_MS - 1_000, None));
        assert_eq!(codex_turn_failure(&log).as_ref(), Some(&latest));
        assert!(codex_failure_candidate(&log));
    }

    // [limit.safe] Do not infer ownership from timestamps or the screen alone.
    let blocked = |rows: &[Value]| {
        let log = lines(rows);
        assert!(!codex_limit_still_current(&log, NOW_MS - 1_000, None));
        assert!(codex_turn_failure(&log).is_none());
    };
    blocked(&rows[2..]);
    // A network lookup failure cannot connect two turns for a switch.
    for index in [1, 6] {
        let mut mixed = rows.clone();
        mixed[index]["payload"]["error"] = codex_routing_error();
        blocked(&mixed);
    }
    // A queued turn can open in the same millisecond as the previous refusal.
    let mut adjacent = rows.clone();
    adjacent.remove(2);
    adjacent[2]["timestamp"] = adjacent[1]["timestamp"].clone();
    let tied = lines(&adjacent);
    assert_eq!(codex_turn_failure(&tied).as_ref(), Some(&latest));
    assert!(codex_limit_still_current(&tied, latest.at_ms, None));
    for index in [1, 2] {
        let mut coarse = adjacent.clone();
        coarse[index]["timestamp"] = json!(stamp(NOW_MS - 2_000).replace(".000Z", "Z"));
        blocked(&coarse);
    }
    adjacent[2]["timestamp"] = json!(stamp(NOW_MS - 2_001));
    blocked(&adjacent);
    let mut disputed = rows.clone();
    disputed[1]["payload"]["error"]["turn_id"] = json!("other");
    blocked(&disputed);
    let partial = lines(&rows);
    assert!(codex_turn_failure(partial.trim_end()).is_none());
    assert!(!codex_limit_still_current(
        partial.trim_end(),
        latest.at_ms,
        None
    ));
    for (row, path, value) in [
        (1, "/payload/turn_id", json!("unrelated")),
        (1, "/payload/last_agent_message", json!("Finished")),
        (1, "/payload/error/codex_error_info", json!("other")),
        (3, "/payload/turn_id", json!("build")),
        (7, "/payload/started_at_ms", json!(NOW_MS - 1_900)),
        (8, "/payload/turn_id", json!("unrelated")),
        (9, "/payload/item/status", json!("inProgress")),
    ] {
        let mut bad = rows.clone();
        *bad[row].pointer_mut(path).unwrap() = value;
        blocked(&bad);
    }
    for activity in [
        started(200),
        codex(200, json!({"type":"turn_aborted","turn_id":"notice"})),
        codex(200, json!({"type":"user_message","message":"Stop"})),
        codex(200, json!({"type":"agent_message","message":"Continuing"})),
    ] {
        let mut more = rows.clone();
        more.push(activity);
        more.push(prior_command_exit(100, 9));
        blocked(&more);
    }
}

#[test]
fn late_codex_command_exits_allow_rollout_write_skew_and_failed_exit_status() {
    let mut skewed = prior_command_exit(500, 7);
    // Process exited 8 ms before the rollout writer stamped the JSON line.
    skewed["payload"]["completed_at_ms"] = json!(NOW_MS - 508);
    let mut failed_cmd = prior_command_exit(250, 8);
    failed_cmd["payload"]["completed_at_ms"] = json!(NOW_MS - 254);
    failed_cmd["payload"]["item"]["status"] = json!("failed");

    let rows = vec![
        codex(5_000, json!({"type":"task_started","turn_id":"build"})),
        codex_quota_end(),
        skewed,
        failed_cmd,
    ];
    let refusal = codex_turn_failure(&lines(&rows[..2])).unwrap();
    let tail = lines(&rows);
    assert_eq!(codex_turn_failure(&tail).as_ref(), Some(&refusal));
    assert!(codex_failure_candidate(&tail));
    assert!(codex_limit_still_current(&tail, refusal.at_ms, None));

    // A completion timestamp earlier than the command's own start is still rejected.
    let mut inverted = prior_command_exit(500, 9);
    inverted["payload"]["completed_at_ms"] = json!(NOW_MS - 4_001);
    let bad_tail = lines(&[codex_quota_end(), inverted]);
    assert!(codex_turn_failure(&bad_tail).is_none());
}

#[test]
fn late_codex_command_exits_require_a_matching_complete_refusal_and_prior_start() {
    let end = codex_quota_end();
    let exit = prior_command_exit(500, 2);
    let blocked = |rows: &[Value]| {
        let tail = lines(rows);
        assert!(codex_turn_failure(&tail).is_none(), "{tail}");
        assert!(
            !codex_limit_still_current(&tail, NOW_MS - 2_000, None),
            "{tail}"
        );
    };
    for (path, value) in [
        ("/payload/turn_id", json!("newer")),
        ("/payload/turn_id", Value::Null),
        ("/payload/started_at_ms", json!(NOW_MS - 2_000)),
        ("/payload/started_at_ms", json!(NOW_MS - 1_900)),
        ("/payload/started_at_ms", Value::Null),
        ("/payload/completed_at_ms", json!(NOW_MS - 2_001)),
        ("/payload/completed_at_ms", json!(NOW_MS - 499)),
        ("/payload/item/type", json!("McpToolCall")),
        ("/payload/item/source", json!("unified_exec_interaction")),
        ("/payload/item/status", json!("inProgress")),
        ("/payload/item/id", json!("")),
        ("/payload/item/process_id", Value::Null),
        ("/payload/type", json!("item_started")),
    ] {
        let mut bad = exit.clone();
        *bad.pointer_mut(path).unwrap() = value;
        blocked(&[end.clone(), bad, prior_command_exit(200, 3)]);
    }
    for (path, value) in [
        ("/payload/turn_id", json!("different")),
        (
            "/payload/error/codex_error_info",
            json!("server_overloaded"),
        ),
        ("/payload/last_agent_message", json!("Done")),
        ("/timestamp", Value::Null),
    ] {
        let mut other = end.clone();
        *other.pointer_mut(path).unwrap() = value;
        blocked(&[other, exit.clone()]);
    }
    for later in [
        started(900),
        codex(900, json!({"type":"agent_message","message":"More work"})),
        codex(900, json!({"type":"turn_aborted","turn_id":"build"})),
        codex(900, json!({"type":"user_message","message":"Stop"})),
    ] {
        blocked(&[end.clone(), later.clone(), exit.clone()]);
        blocked(&[end.clone(), exit.clone(), later]);
    }
}

#[test]
fn a_visible_refusal_yields_to_more_recent_codex_work() {
    let current = |tail: &str| codex_limit_still_current(tail, NOW_MS - 2_000, None);
    let error = failed(3_000, json!("usage_limit_exceeded"));
    let metadata = codex(100, json!({"type":"token_count"}));
    for activity in [
        started(1_000),
        codex(1_000, json!({"type":"agent_message"})),
        codex(1_000, json!({"type":"exec_command_begin"})),
        codex(
            1_000,
            json!({"type":"item_started","item":{"type":"McpToolCall"}}),
        ),
        codex(
            1_000,
            json!({"type":"item_completed","item":{"type":"CommandExecution"}}),
        ),
        codex(
            1_000,
            json!({"type":"task_complete","last_agent_message":"done"}),
        ),
        json!({"timestamp":stamp(NOW_MS - 1_000),"type":"response_item","payload":{"type":"function_call"}}),
        json!({"timestamp":stamp(NOW_MS - 1_000),"type":"response_item","payload":{"type":"reasoning"}}),
        json!({"timestamp":stamp(NOW_MS - 1_000),"type":"response_item","payload":{"type":"agent_message"}}),
        json!({"type":"event_msg","payload":{"type":"task_started"}}),
    ] {
        let tail = lines(&[error.clone(), activity, metadata.clone()]);
        assert!(!current(&tail), "{tail}");
        assert!(codex_turn_failure(&tail).is_none(), "{tail}");
        let unrelated = failed(100, json!("server_overloaded"));
        assert!(!current(&format!("{tail}{unrelated}\n")));
        let again = failed(50, json!("usage_limit_exceeded"));
        assert!(current(&format!("{tail}{again}\n")));
    }
    let message = codex(
        1_000,
        json!({"type":"task_complete","error":{"message":"usage limit"}}),
    );
    let tail = lines(&[started(4_000), message, metadata]);
    assert!(current(&tail));
    assert!(codex_turn_failure(&tail).is_none());
    let request = json!({"type":"response_item","payload":{"type":"message","role":"user",
        "content":[{"type":"input_text","text":"check the build"}]}});
    assert!(current(&lines(std::slice::from_ref(&request))));
    assert!(!current(&lines(&[error, request])));
    assert!(current(&lines(&[started(4_000)])));
    assert!(!current(&format!("{tail}{{")));
}

#[test]
fn a_picker_can_recap_new_work_only_if_its_completion_is_still_current() {
    let seen = NOW_MS - 2_000;
    let completed = NOW_MS - 1_000;
    let answer = codex(
        1_000,
        json!({"type":"task_complete","last_agent_message":"done"}),
    );
    let mut rows = vec![started(1_500), answer];
    assert!(!codex_limit_still_current(&lines(&rows), seen, None));
    assert!(codex_limit_still_current(
        &lines(&rows),
        seen,
        Some(completed)
    ));
    rows.push(started(1_000));
    assert!(!codex_limit_still_current(
        &lines(&rows),
        seen,
        Some(completed)
    ));
}

#[test]
fn a_codex_turn_that_lost_its_sign_in_needs_another_login() {
    for info in [
        json!("unauthorized"),
        json!({"http_connection_failed":{"http_status_code":401}}),
        json!({"response_stream_connection_failed":{"http_status_code":401}}),
        json!({"response_stream_disconnected":{"http_status_code":401}}),
        json!({"response_too_many_failed_attempts":{"http_status_code":401}}),
    ] {
        let end = failed(5_000, info.clone());
        let bare = codex(5_000, json!({"type":"error","codex_error_info":info}));
        for tail in [
            lines(std::slice::from_ref(&end)),
            lines(std::slice::from_ref(&bare)),
            lines(&[bare, codex(4_000, json!({"type":"task_complete"}))]),
        ] {
            let failure = codex_turn_failure(&tail).unwrap();
            assert_eq!(failure.kind, FailureKind::SignInExpired);
            assert_eq!(failure.summary, CODEX_SIGN_IN_EXPIRED);
            assert_eq!(
                decide(&failure, &[], None, NOW_MS),
                LeaveToPerson(SIGN_IN_EXPIRED)
            );
            assert_eq!(codex_turn_failure(tail.trim_end()), None);
        }
        assert_eq!(codex_turn_failure(&lines(&[end, started(1_000)])), None);
    }
    let mut end = failed(2_000, json!("unauthorized"));
    end["payload"]["turn_id"] = json!("build");
    let start = codex(5_000, json!({"type":"task_started","turn_id":"build"}));
    let failure =
        codex_turn_failure(&lines(&[start.clone(), end, prior_command_exit(500, 1)])).unwrap();
    assert_eq!(failure.kind, FailureKind::SignInExpired);
    assert_ne!(
        failure.id,
        codex_turn_failure(&lines(&[start, codex_quota_end()]))
            .unwrap()
            .id
    );
}

#[test]
fn codex_account_holds_take_precedence_over_refreshing_the_login() {
    let message = "Your account has been deactivated.";
    let response = json!({"error":{
        "code":"account_deactivated",
        "message":format!("{message} Contact https://help.openai.com/ for assistance. Reference: private")
    }});
    let http = format!("unexpected status 401 Unauthorized: {response}, url: private");
    let notice = format!("{message} https://help.openai.com/");
    let error = |info: Value, message: &str| {
        codex(
            5_000,
            json!({"type":"error","codex_error_info":info,"message":message}),
        )
    };
    for (row, expected) in [
        (error(json!("unauthorized"), &http), notice.as_str()),
        (
            error(
                json!({"http_connection_failed":{"http_status_code":403}}),
                CODEX_WORKSPACE_ACCESS,
            ),
            CODEX_WORKSPACE_ACCESS,
        ),
        (
            error(json!("account_deactivated"), "private"),
            "account_deactivated",
        ),
        (
            error(
                json!("other"),
                r#"unexpected status 403 Forbidden: {"detail":{"code":"workspace_deactivated"}}"#,
            ),
            "workspace_deactivated",
        ),
        (
            codex(
                5_000,
                json!({"type":"task_complete", "error":{
                    "codex_error_info":"other","message":"Your account has been suspended."
                }}),
            ),
            "Your account has been suspended.",
        ),
    ] {
        let text = lines(std::slice::from_ref(&row));
        let failure = codex_turn_failure(&text).unwrap();
        well_formed(&failure);
        assert_eq!(failure.kind, FailureKind::AccountHeld);
        assert_eq!(failure.summary, expected);
        assert!(provider_hold(vapor_proto::ProviderKind::Codex, expected));
        assert!(!provider_hold(vapor_proto::ProviderKind::Claude, expected));
        assert!(matches!(
            decide(&failure, &[], None, NOW_MS),
            LeaveToPerson(_)
        ));
        assert_ne!(
            failure.id,
            codex_turn_failure(&lines(&[failed(5_000, json!("unauthorized"))]))
                .unwrap()
                .id
        );
        assert_eq!(codex_turn_failure(text.trim_end()), None);
        assert_eq!(codex_turn_failure(&lines(&[row, started(1_000)])), None);
    }
    for event in [
        "user_message",
        "agent_message",
        "exec_command_end",
        "stream_error",
    ] {
        let row = codex(5_000, json!({"type":event, "message":http}));
        assert_eq!(codex_turn_failure(&lines(&[row])), None);
    }
    for words in [
        "Forbidden",
        "Tool reported: Your account has been deactivated.",
        "unexpected status 403 Forbidden: {",
        "Your account has been deactivated.example",
    ] {
        let row = error(
            json!({"http_connection_failed":{"http_status_code":403}}),
            words,
        );
        assert_eq!(codex_turn_failure(&lines(&[row])), None);
    }
    let row = error(
        json!("other"),
        &format!("{message} https://help.openai.com.example.test/"),
    );
    assert_eq!(codex_turn_failure(&lines(&[row])).unwrap().summary, message);
}

#[test]
fn only_a_terminal_codex_error_can_report_a_failed_refresh() {
    let changed = codex(
        5_000,
        json!({"type":"task_complete","error":{
            "message":"Your access token could not be refreshed because you have since logged out or signed in to another account. Please sign in again."
        }}),
    );
    assert_eq!(
        kind(codex_turn_failure(&lines(&[changed]))),
        Some(FailureKind::SignInExpired)
    );
    for why in [
        "",
        " because your refresh token has expired",
        " because your refresh token was already used",
        " because your refresh token was revoked",
    ] {
        let message = format!(
            "Your access token could not be refreshed{why}. Please log out and sign in again."
        );
        let row = |kind: &str, text: &str| {
            codex(
                5_000,
                json!({"type":kind, "message":text, "codex_error_info":"other"}),
            )
        };
        assert_eq!(
            kind(codex_turn_failure(&lines(&[row("error", &message)]))),
            Some(FailureKind::SignInExpired)
        );
        for event in [
            "stream_error",
            "agent_message",
            "user_message",
            "exec_command_end",
        ] {
            assert_eq!(codex_turn_failure(&lines(&[row(event, &message)])), None);
        }
        assert_eq!(
            codex_turn_failure(&lines(&[row(
                "error",
                &format!("Tool reported: {message}")
            )])),
            None
        );
    }
    for info in [
        json!({"unknown":{"http_status_code":401}}),
        json!({"http_connection_failed":{"http_status_code":401}, "other":{}}),
    ] {
        assert_eq!(codex_turn_failure(&lines(&[failed(5_000, info)])), None);
    }
}

#[test]
fn codex_failures_that_asking_again_can_get_past() {
    for info in [
        json!("server_overloaded"),
        json!("internal_server_error"),
        json!("other"),
        json!({"http_connection_failed":{"http_status_code":null}}),
        json!({"response_stream_connection_failed":{"http_status_code":503}}),
        json!({"response_stream_disconnected":{"http_status_code":null}}),
        json!({"response_too_many_failed_attempts":{"http_status_code":500}}),
    ] {
        let failure = codex_turn_failure(&lines(&[started(9_000), failed(5_000, info.clone())]))
            .unwrap_or_else(|| panic!("{info}"));
        assert_eq!(failure.kind, FailureKind::Transient, "{info}");
        assert_eq!(failure.recent, 1, "{info}");
        assert_eq!(failure.at_ms, NOW_MS - 5_000, "{info}");
        well_formed(&failure);
    }
    for info in [
        json!("context_window_exceeded"),
        json!("bad_request"),
        json!({"http_connection_failed":{"http_status_code":403}}),
        json!({"response_stream_connection_failed":{"http_status_code":429}}),
        json!({"unknown_kind":{"http_status_code":null}}),
        json!({"http_connection_failed":{},"response_stream_disconnected":{}}),
        Value::Null,
    ] {
        assert_eq!(
            codex_turn_failure(&lines(&[started(9_000), failed(5_000, info.clone())])),
            None,
            "{info}"
        );
    }
    // Current Codex names a dropped stream only in its message.
    let other = |message: &str| {
        codex(
            5_000,
            json!({"type":"task_complete","error":{"message":message,"codex_error_info":"other"}}),
        )
    };
    assert_eq!(
        codex_recent(&[other("stream disconnected before completion: reset")]),
        Some(1)
    );
    assert_eq!(
        codex_turn_failure(&lines(&[other("the model refused this request")])),
        None
    );
}

fn codex_routing_error() -> Value {
    json!({"message":"workspace routing discovery failed","codex_error_info":"other"})
}

// [sessions.by-hand] The editor can be idle for hours after the connection drops.
#[test]
fn codex_workspace_routing_failure_requires_an_unanswered_completion() {
    let error = codex_routing_error();
    let completion = |error: Value| {
        codex(
            5_000,
            json!({"type":"task_complete","turn_id":"t1",
            "last_agent_message":null,"error":error}),
        )
    };
    let end = completion(error.clone());
    let tail = lines(&[started(9_000), end.clone()]);
    let failure = codex_turn_failure(&tail).expect("retry the failed workspace lookup");
    assert_eq!(failure.kind, FailureKind::CodexRouting);
    assert_eq!(failure.at_ms, NOW_MS - 5_000);
    assert_eq!(failure.recent, 1);
    assert!(failure.summary.contains("routing"));
    assert!(!failure.kind.can_move());
    let policy = ContinuationPolicy::default();
    let due = failure.at_ms + policy.first_wait_ms;
    assert_eq!(
        policy.decide(&failure, 0, &[], None, NOW_MS),
        WaitUntil(due)
    );
    assert_eq!(
        policy.decide(&failure, 0, &[], None, due),
        ContinuationDecision::CheckNetwork
    );
    for decision in [
        policy.decide(&failure, 0, &[], Some(failure.at_ms), due),
        policy.decide(&failure, failure.at_ms, &[], None, due),
        policy.decide(&failure, 0, &[due], None, due),
        policy.decide(&failure, 0, &[], None, due + policy.window_ms),
    ] {
        assert!(matches!(decision, LeaveToPerson(_)));
    }
    assert_eq!(codex_turn_failure(tail.trim_end()), None);
    for later in [
        started(0),
        codex(0, json!({"type":"turn_aborted","turn_id":"t1"})),
        codex(0, json!({"type":"user_message","message":"stop"})),
        codex(
            0,
            json!({"type":"task_complete","last_agent_message":"done"}),
        ),
    ] {
        assert_eq!(codex_turn_failure(&lines(&[end.clone(), later])), None);
    }
    for event in ["error", "stream_error", "agent_message", "exec_command_end"] {
        let mut quoted = error.clone();
        quoted["type"] = json!(event);
        assert_eq!(codex_turn_failure(&lines(&[codex(0, quoted)])), None);
    }
    let mut replied = end;
    replied["payload"]["last_agent_message"] = json!("done");
    assert_eq!(codex_turn_failure(&lines(&[replied])), None);
    for other in [
        json!({"message":"workspace routing discovery failed: access denied","codex_error_info":"other"}),
        json!({"message":"workspace routing discovery failed","codex_error_info":"bad_request"}),
        json!({"message":"workspace routing discovery failed"}),
        json!({"message":"another error","codex_error_info":"other"}),
    ] {
        assert_eq!(codex_turn_failure(&lines(&[completion(other)])), None);
    }
}

// [limit.switch] Codex 0.179 retries brief refusals itself before ending the turn.
#[test]
fn codex_spend_limits_and_short_refusals_are_told_apart() {
    for info in [
        "api_key_spend_limit_exceeded",
        "project_spend_limit_exceeded",
        "organization_spend_limit_exceeded",
        "gateway_spend_limit_exceeded",
    ] {
        let rows = [started(9_000), failed(5_000, json!(info))];
        assert_eq!(
            kind(codex_turn_failure(&lines(&rows))),
            Some(FailureKind::UsageLimit),
            "{info}"
        );
        let bare = codex(5_000, json!({"type":"error","codex_error_info":info}));
        let tail = lines(&[started(9_000), bare]);
        assert_eq!(
            kind(codex_turn_failure(&tail)),
            Some(FailureKind::UsageLimit)
        );
        assert!(codex_limit_still_current(&tail, NOW_MS - 10_000, None));
        assert_eq!(codex_turn_failure(tail.trim_end()), None);
        assert_eq!(
            codex_turn_failure(&format!("{tail}{}\n", started(1_000))),
            None
        );
    }
    for info in ["rate_limit_exceeded", "policy_capacity_unavailable"] {
        let rows = [started(9_000), failed(5_000, json!(info))];
        assert_eq!(codex_recent(&rows), Some(1), "{info}");
        for event in ["stream_error", "error"] {
            let warning = codex(5_000, json!({"type":event,"codex_error_info":info}));
            assert_eq!(codex_turn_failure(&lines(&[started(9_000), warning])), None);
        }
    }
}

#[test]
fn codex_spend_limits_require_the_clients_error_code() {
    let text = failed(5_000, json!("project_spend_limit_exceeded")).to_string();
    for payload in [
        json!({"type":"agent_message","message":text}),
        json!({"type":"user_message","message":text}),
        json!({"type":"exec_command_end","aggregated_output":text}),
        json!({"type":"error","message":text}),
    ] {
        let quote = codex(5_000, payload);
        assert_eq!(codex_turn_failure(&lines(&[started(9_000), quote])), None);
    }
    for info in ["session_budget_exceeded", "unknown_spend_limit_exceeded"] {
        assert_eq!(
            codex_turn_failure(&lines(&[failed(5_000, json!(info))])),
            None
        );
    }
}

#[test]
fn codex_summaries_name_the_cause_and_its_status() {
    let summary = |info: Value| {
        codex_turn_failure(&lines(&[failed(5_000, info)]))
            .unwrap()
            .summary
    };
    assert_eq!(
        summary(json!("server_overloaded")),
        "Codex server overloaded"
    );
    assert_eq!(
        summary(json!("rate_limit_exceeded")),
        "Codex rate limit reached"
    );
    assert_eq!(
        summary(json!("policy_capacity_unavailable")),
        "Codex policy capacity unavailable"
    );
    assert_eq!(
        summary(json!({"http_connection_failed":{"http_status_code":503}})),
        "Codex connection failed (503)"
    );
    assert_eq!(
        summary(json!({"response_stream_disconnected":{"http_status_code":null}})),
        "Codex response stream disconnected"
    );
    assert_eq!(
        summary(json!("usage_limit_exceeded")),
        "Codex usage limit reached"
    );
    assert_eq!(
        summary(json!({"usage_limit_exceeded":{"resets_at":1797510606}})),
        "Codex usage limit reached"
    );
}

#[test]
fn only_one_well_formed_codex_error_can_trigger_a_switch() {
    for info in [
        json!({"usage_limit_exceeded":false}),
        json!({"usage_limit_exceeded":null}),
        json!({"usage_limit_exceeded":["unexpected"]}),
        json!({"usage_limit_exceeded":"no"}),
        json!({"usage_limit_exceeded":{}, "unrelated":{}}),
        json!({"http_connection_failed":{"http_status_code":503},"usage_limit_exceeded":{}}),
    ] {
        for event in [
            failed(5_000, info.clone()),
            codex(
                5_000,
                json!({"type":"error","message":"limit","codex_error_info":info}),
            ),
        ] {
            assert_eq!(
                codex_turn_failure(&lines(&[started(9_000), event])),
                None,
                "{info}"
            );
        }
    }
}

#[test]
fn codex_response_items_can_supersede_a_refusal_without_a_user_event() {
    let limit = failed(5_000, json!("usage_limit_exceeded"));
    for (role, text) in [("user", "New request."), ("assistant", "Working on it.")] {
        let message = json!({"type":"response_item","payload":{
            "type":"message","role":role,"content":[{"type":"text","text":text}]
        }});
        assert_eq!(codex_turn_failure(&lines(&[limit.clone(), message])), None);
    }
    let mut completion = limit;
    completion["payload"]["type"] = json!("turn_complete");
    assert_eq!(
        kind(codex_turn_failure(&lines(&[completion]))),
        Some(FailureKind::UsageLimit)
    );
}

#[test]
fn activity_after_a_completion_invalidates_both_failure_and_followup() {
    let completed = codex(
        5_000,
        json!({"type":"task_complete","last_agent_message":"Done."}),
    );
    let limit = failed(5_000, json!("usage_limit_exceeded"));
    for next in [
        json!({"type":"item_completed","item":{"type":"UserMessage","content":[{"type":"text","text":"A newer request."}]}}),
        json!({"type":"item_started","item":{"type":"RequestUserInput"}}),
        json!({"type":"item_completed","item":{"type":"Extension"}}),
        json!({"type":"request_user_input"}),
        json!({"type":"turn_started"}),
    ] {
        let event = codex(1_000, next);
        let tail = lines(&[limit.clone(), event.clone()]);
        assert!(codex_turn_failure(&tail).is_none(), "{event}");
        assert!(
            !codex_limit_still_current(&tail, NOW_MS - 4_000, None),
            "{event}"
        );
        assert!(
            crate::completed_turn::codex_completed_turn(&lines(&[
                completed.clone(),
                event.clone()
            ]))
            .is_none(),
            "{event}"
        );
    }
}

#[test]
fn a_codex_failure_waits_for_its_record_terminator() {
    let row = failed(5_000, json!("usage_limit_exceeded")).to_string();
    assert!(codex_turn_failure(&row).is_none());
    assert!(codex_turn_failure(&format!("{row}\n")).is_some());
}

#[test]
fn only_a_fresh_interrupted_recap_with_commentary_can_keep_its_review() {
    let prompt = "You are continuing an active coding session in demo after Vapor switched this session to another harness. Recap the last final answer for the person, including results, links, pending work, and any question. Stop after the recap.";
    let start = NOW_MS - 10_000;
    let request = json!({"type":"response_item","timestamp":stamp(NOW_MS-8_000),"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":prompt}]}});
    let progress = json!({"type":"response_item","timestamp":stamp(NOW_MS-6_000),"payload":{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"Looking at the last answer."}]}});
    let limit = failed(5_000, json!("usage_limit_exceeded"));
    let rows = [request.clone(), progress.clone(), limit.clone()];
    let log = lines(&rows);
    assert!(codex_interrupted_recap(&log, prompt, start));
    let expired = log.replace("usage_limit_exceeded", "unauthorized");
    assert!(codex_interrupted_recap(&expired, prompt, start));
    assert!(!codex_interrupted_recap(log.trim_end(), prompt, start));
    assert!(!codex_interrupted_recap(&log, prompt, NOW_MS - 7_000));
    assert!(!codex_interrupted_recap(
        &log,
        &format!("{prompt} Other"),
        start
    ));
    assert!(!codex_interrupted_recap(&lines(&rows[1..]), prompt, start));
    assert!(!codex_interrupted_recap(&lines(&rows[..2]), prompt, start));

    let mut event_rows = rows.clone();
    event_rows[0] = codex(8_000, json!({"type":"user_message","message":prompt}));
    event_rows[1] = codex(
        6_000,
        json!({"type":"agent_message","phase":"commentary","message":"Checking."}),
    );
    assert!(codex_interrupted_recap(&lines(&event_rows), prompt, start));
    let mirrored = lines(&[
        request.clone(),
        event_rows[0].clone(),
        progress.clone(),
        limit.clone(),
    ]);
    assert!(codex_interrupted_recap(&mirrored, prompt, start));
    for other in [
        started(7_000),
        codex(7_000, json!({"type":"request_user_input","call_id":"q"})),
        codex(
            7_000,
            json!({"type":"agent_message","phase":"final_answer","message":"Already done."}),
        ),
        codex(7_000, json!({"type":"user_message","message":"Wait."})),
        codex(7_000, json!({"type":"exec_command_begin"})),
        codex(7_000, json!({"type":"something_new"})),
        json!({"timestamp":stamp(NOW_MS-7_000),"type":"response_item","payload":{"type":"function_call","name":"run"}}),
        json!({"timestamp":stamp(NOW_MS-7_000),"type":"response_item","payload":{"type":"custom_tool_call_output"}}),
    ] {
        let log = lines(&[
            request.clone(),
            other.clone(),
            progress.clone(),
            limit.clone(),
        ]);
        assert!(!codex_interrupted_recap(&log, prompt, start), "{other}");
        // A second copy of the handoff cannot erase work, a question
        // or a different request before the first words of the recap.
        let echo = codex(6_500, json!({"type":"user_message","message":prompt}));
        let echoed = lines(&[
            request.clone(),
            other.clone(),
            echo,
            progress.clone(),
            limit.clone(),
        ]);
        assert!(!codex_interrupted_recap(&echoed, prompt, start), "{other}");
    }

    for i in 0..3 {
        let mut missing = rows.clone();
        missing[i]["timestamp"] = Value::Null;
        assert!(!codex_interrupted_recap(&lines(&missing), prompt, start));
    }
    for phase in [Value::Null, json!("final_answer")] {
        let mut final_reply = rows.clone();
        final_reply[1]["payload"]["phase"] = phase;
        assert!(!codex_interrupted_recap(
            &lines(&final_reply),
            prompt,
            start
        ));
    }
    let mut empty = rows.clone();
    empty[1]["payload"]["content"][0]["text"] = Value::Null;
    assert!(!codex_interrupted_recap(&lines(&empty), prompt, start));
    let mut twice = rows.to_vec();
    twice.insert(2, codex(5_500, json!({"type":"task_complete"})));
    assert!(!codex_interrupted_recap(&lines(&twice), prompt, start));
    let mut unordered = rows.clone();
    unordered[1]["timestamp"] = json!(stamp(NOW_MS - 9_000));
    assert!(!codex_interrupted_recap(&lines(&unordered), prompt, start));
}

#[test]
fn codex_can_mirror_the_handoff_and_record_client_context_before_a_refusal() {
    use HandoffProgress::{Advanced, PromptOnly, Unknown};
    use vapor_proto::ProviderKind::Codex;
    let prompt = "Read the handoff.";
    let request = json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":prompt}]}});
    let mirror = codex(
        8_000,
        json!({"type":"item_completed","item":{"type":"UserMessage","content":[{"type":"text","text":prompt,"text_elements":[]}]}}),
    );
    let context = json!({"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"Client state."}]}});
    let mut rows = vec![
        request,
        mirror,
        context,
        failed(5_000, json!("usage_limit_exceeded")),
    ];
    let read = |rows: &[Value]| handoff_progress(Codex, &lines(rows), prompt, NOW_MS - 10_000);
    assert_eq!(read(&rows), PromptOnly);
    assert_eq!(read(&rows[1..]), Unknown);
    rows[1]["payload"]["item"]["content"][0]["text"] = json!("Some other request");
    assert_eq!(read(&rows), Unknown);
    for kind in [
        "AgentMessage",
        "CommandExecution",
        "FileChange",
        "McpToolCall",
        "WebSearch",
        "ImageView",
        "SubAgentActivity",
        "Reasoning",
        "ContextCompaction",
    ] {
        rows[1]["payload"]["item"]["type"] = json!(kind);
        for event in ["item_started", "item_completed"] {
            rows[1]["payload"]["type"] = json!(event);
            assert_eq!(read(&rows), Advanced);
        }
    }
}

#[test]
fn claude_can_describe_its_surroundings_behind_the_handoff_before_a_refusal() {
    use HandoffProgress::{Advanced, PromptOnly};
    let prompt = "Read the handoff.";
    let beside =
        |attachment: Value| claude(7_000, json!({"type":"attachment","attachment":attachment}));
    let typed = json!({"type":"queued_command","commandMode":"prompt",
        "origin":{"kind":"human"},"prompt":"Fix the lint."});
    for (attachment, seen) in [
        (
            json!({"type":"environment","content":"A folder"}),
            PromptOnly,
        ),
        (json!({"type":"date","date":"2026-12-23"}), PromptOnly),
        (typed, Advanced),
    ] {
        let rows = [
            claude(
                8_000,
                json!({"type":"user","message":{"role":"user","content":prompt}}),
            ),
            beside(attachment.clone()),
            usage_limit(),
        ];
        // The refusal can be on the screen before the client writes it down.
        for rows in [&rows[..], &rows[..2]] {
            let claude = vapor_proto::ProviderKind::Claude;
            assert_eq!(
                handoff_progress(claude, &lines(rows), prompt, NOW_MS - 10_000),
                seen,
                "{attachment}"
            );
        }
    }
}

#[test]
fn a_later_refusal_does_not_replay_over_work_or_another_request() {
    use HandoffProgress::{Advanced, PromptOnly, Unknown};
    use vapor_proto::ProviderKind;
    let prompt = "Read the handoff.";
    let claude_refuses = |refusal: Value| {
        (
            ProviderKind::Claude,
            claude(
                8_000,
                json!({"type":"user","message":{"role":"user","content":prompt}}),
            ),
            claude(
                7_000,
                json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use"}]}}),
            ),
            refusal,
        )
    };
    for (provider, request, action, refusal) in [
        claude_refuses(usage_limit()),
        claude_refuses(api_error(
            5_000,
            "authentication_failed",
            Value::Null,
            json!(401),
        )),
        claude_refuses(worded(
            api_error(5_000, "unknown", Value::Null, json!(403)),
            CLAUDE_ACCOUNT_HELD,
        )),
        claude_refuses(api_error(
            5_000,
            "oauth_org_not_allowed",
            Value::Null,
            json!(403),
        )),
        (
            ProviderKind::Codex,
            codex(8_000, json!({"type":"user_message","message":prompt})),
            json!({"type":"response_item","timestamp":stamp(NOW_MS-7_000),"payload":{"type":"function_call","name":"tool"}}),
            failed(5_000, json!("usage_limit_exceeded")),
        ),
        (
            ProviderKind::Antigravity,
            with(
                step(1, NOW_MS / 1000 - 8, "USER_INPUT", "USER_EXPLICIT"),
                "content",
                json!(prompt),
            ),
            with(
                step(2, NOW_MS / 1000 - 7, "PLANNER_RESPONSE", "MODEL"),
                "tool_calls",
                json!([{"name":"run_command"}]),
            ),
            agy_failed(3, NOW_MS / 1000 - 5, "Individual quota reached."),
        ),
    ] {
        let tail = lines(&[request.clone(), refusal.clone()]);
        let read =
            |tail: &str, prompt: &str| handoff_progress(provider, tail, prompt, NOW_MS - 10_000);
        assert_eq!(read(&tail, prompt), PromptOnly);
        if provider == ProviderKind::Antigravity {
            // The answer that the refusal cut off is a step of its own.
            let mut cut_off = step(2, NOW_MS / 1000 - 5, "PLANNER_RESPONSE", "MODEL");
            cut_off["status"] = json!("ERROR");
            let tail = lines(&[request.clone(), cut_off, refusal.clone()]);
            assert_eq!(read(&tail, prompt), PromptOnly);
        }
        assert_eq!(read(&tail, "Other handoff."), Advanced);
        assert_eq!(read(tail.trim_end(), prompt), Unknown);
        let mirrored = lines(&[request.clone(), request.clone(), refusal.clone()]);
        assert_eq!(read(&mirrored, prompt), PromptOnly, "{provider:?}");
        let echoed = lines(&[
            request.clone(),
            action.clone(),
            request.clone(),
            refusal.clone(),
        ]);
        assert_eq!(read(&echoed, prompt), Advanced, "{provider:?}");
        let acted = lines(&[request, action, refusal]);
        assert_eq!(read(&acted, prompt), Advanced);
        assert_eq!(
            handoff_progress(provider, &acted, prompt, NOW_MS - 6_000),
            Unknown
        );
    }
}

#[test]
fn what_vapor_types_behind_a_server_error_leaves_the_request_open() {
    use crate::completed_turn::{
        antigravity_completed_turn, claude_completed_turn, codex_completed_turn,
    };
    let claude_turn = |n: u32, request: &str, done: bool| {
        let ago = 100_000 - u64::from(n) * 2_000;
        let end = if done {
            claude(
                ago - 1_000,
                json!({"type":"assistant","message":{"id":"done","role":"assistant",
                    "stop_reason":"end_turn","content":[{"type":"text","text":"Done."}]}}),
            )
        } else {
            api_error(ago - 1_000, "server_error", Value::Null, json!(503))
        };
        let request = json!({"type":"user","message":{"role":"user","content":request}});
        vec![claude(ago, request), end]
    };
    let codex_turn = |n: u32, request: &str, done: bool| {
        let ago = 100_000 - u64::from(n) * 2_000;
        let mut end = failed(ago - 1_000, json!("server_overloaded"));
        if done {
            end["payload"]["error"] = Value::Null;
            end["payload"]["last_agent_message"] = json!("Done.");
        }
        let request = codex(ago, json!({"type":"user_message","message":request}));
        let mut rows = vec![started(ago), request, end];
        for at in [0, 2] {
            rows[at]["payload"]["turn_id"] = json!(n.to_string());
        }
        rows
    };
    let agy_turn = |n: u32, request: &str, done: bool| {
        let at = NOW_MS / 1000 - 100 + u64::from(n) * 2;
        let end = if done {
            let answer = step(n * 2 + 1, at + 1, "PLANNER_RESPONSE", "MODEL");
            with(answer, "content", json!("Done."))
        } else {
            agy_failed(n * 2 + 1, at + 1, "UNAVAILABLE (code 503)")
        };
        let row = step(n * 2, at, "USER_INPUT", "USER_EXPLICIT");
        vec![with(row, "content", json!(request)), end]
    };

    let build = "Build it.";
    let news = "Vapor: Pull request example/repo#7 merged.";
    let retried = [vec![(build, false)], vec![(CONTINUE_PROMPT, false); 9]].concat();
    for (turns, open) in [
        (vec![(build, false), (news, true)], Some(build)),
        (vec![(build, false), (CONTINUE_PROMPT, true)], Some(build)),
        // It had only answered that it waits for its agents.
        (vec![(build, true), (CONTINUE_PROMPT, true)], Some(build)),
        ([&retried[..], &[(news, true)]].concat(), Some(build)),
        // Nothing was left of it, or the person went on to something else.
        (vec![(build, true), (news, true)], None),
        (vec![(build, false), ("Write the docs.", true)], None),
    ] {
        let text = |turn: &dyn Fn(u32, &str, bool) -> Vec<Value>| {
            let rows = (0..).zip(&turns);
            lines(
                &(rows.flat_map(|(n, (request, done))| turn(n, request, *done)))
                    .collect::<Vec<_>>(),
            )
        };
        let steps = text(&agy_turn);
        for (client, turn) in [
            ("claude", claude_completed_turn(&text(&claude_turn))),
            ("codex", codex_completed_turn(&text(&codex_turn))),
            ("agy", antigravity_completed_turn(&steps, None)),
            (
                "agy with both files",
                antigravity_completed_turn(&steps, Some(&steps)),
            ),
        ] {
            let turn = turn.expect(client);
            let newest = turns.last().map(|(request, _)| *request);
            assert_eq!(turn.user_prompt.as_deref(), newest, "{client}");
            let first = turn.earlier_requests.first().map(String::as_str);
            assert_eq!(first, open, "{client}: {turns:?}");
        }
    }
}

#[test]
fn work_shows_behind_a_row_that_says_nothing() {
    use HandoffProgress::{Advanced, PromptOnly, Unknown};
    use vapor_proto::ProviderKind::{Antigravity, Claude, Codex};
    let prompt = "Read the handoff.";
    let now = NOW_MS / 1000;
    let said = |row: Value, text: &str| with(row, "content", json!(text));
    for (provider, handoff, work, refusal, nothing) in [
        (
            Claude,
            claude(
                7_000,
                json!({"type":"user","message":{"role":"user","content":prompt}}),
            ),
            claude(
                8_000,
                json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use"}]}}),
            ),
            usage_limit(),
            claude(
                4_000,
                json!({"type":"user","isMeta":true,"message":{"role":"user","content":"A note."}}),
            ),
        ),
        (
            Codex,
            codex(7_000, json!({"type":"user_message","message":prompt})),
            codex(8_000, json!({"type":"exec_command_end"})),
            failed(5_000, json!("usage_limit_exceeded")),
            codex(4_000, json!({"type":"thread_name_updated"})),
        ),
        (
            Antigravity,
            said(step(2, now - 7, "USER_INPUT", "USER_EXPLICIT"), prompt),
            said(step(1, now - 8, "GENERIC", "MODEL"), "Edited parser.rs"),
            agy_failed(3, now - 5, "Individual quota reached."),
            said(step(4, now - 4, "EPHEMERAL_MESSAGE", "SYSTEM"), "A note."),
        ),
    ] {
        let read = |rows: &[&Value]| {
            let rows: Vec<Value> = rows.iter().map(|row| (*row).clone()).collect();
            handoff_progress(provider, &lines(&rows), prompt, NOW_MS - 10_000)
        };
        // The handoff itself can be too far back to be read.
        assert_eq!(read(&[&work, &refusal, &nothing]), Advanced, "{provider:?}");
        assert_eq!(read(&[&refusal, &nothing]), Unknown, "{provider:?}");
        // What was done before the handoff says nothing about it.
        assert_eq!(read(&[&work, &handoff, &refusal]), PromptOnly);
        assert_eq!(read(&[&work, &handoff, &refusal, &nothing]), Unknown);
    }
}

#[test]
fn a_codex_usage_limit_is_never_transient() {
    let limit = failed(5_000, json!("usage_limit_exceeded"));
    let failure = codex_turn_failure(&lines(&[started(9_000), limit.clone()])).unwrap();
    assert_eq!(failure.kind, FailureKind::UsageLimit);
    assert_eq!(failure.at_ms, NOW_MS - 5_000);
    assert_eq!(codex_recent(&[started(9_000), limit.clone()]), None);
    // An older Codex records it as an error of its own, with or without a completion yet.
    let bare = codex(
        5_000,
        json!({"type":"error","message":"limit","codex_error_info":"usage_limit_exceeded"}),
    );
    let complete = codex(
        4_000,
        json!({"type":"task_complete","last_agent_message":null,"error":null}),
    );
    assert_eq!(
        kind(codex_turn_failure(&lines(&[started(9_000), bare.clone()]))),
        Some(FailureKind::UsageLimit)
    );
    assert_eq!(
        kind(codex_turn_failure(&lines(&[
            started(9_000),
            bare.clone(),
            complete.clone()
        ]))),
        Some(FailureKind::UsageLimit)
    );
    assert_eq!(
        kind(codex_turn_failure(&lines(&[
            started(9_000),
            failed(
                5_000,
                json!({"usage_limit_exceeded":{"resets_at":1797510606}})
            )
        ]))),
        Some(FailureKind::UsageLimit)
    );
    // A turn that started since, a reply, or a later error of another kind answers it.
    assert_eq!(
        codex_turn_failure(&lines(&[limit.clone(), started(1_000)])),
        None
    );
    let replied = codex(
        1_000,
        json!({"type":"task_complete","last_agent_message":"done","error":null}),
    );
    assert_eq!(codex_turn_failure(&lines(&[limit.clone(), replied])), None);
    let unrelated = codex(1_000, json!({"type":"error","message":"no"}));
    assert_eq!(
        codex_turn_failure(&lines(&[limit.clone(), unrelated.clone()])),
        None
    );
    assert_eq!(codex_turn_failure(&lines(&[bare, unrelated])), None);
    assert_eq!(
        codex_turn_failure(&lines(&[limit, complete.clone(), complete])),
        None
    );
}

#[test]
fn an_older_codex_records_the_error_before_completing_the_turn() {
    let error = codex(
        6_000,
        json!({"type":"error","message":"stream disconnected","codex_error_info":{"response_stream_disconnected":{"http_status_code":null}}}),
    );
    let complete = |reply: Value| {
        codex(
            5_000,
            json!({"type":"task_complete","last_agent_message":reply,"error":null}),
        )
    };
    let failure = codex_turn_failure(&lines(&[
        started(9_000),
        error.clone(),
        complete(Value::Null),
    ]))
    .unwrap();
    assert_eq!(failure.kind, FailureKind::Transient);
    assert_eq!(failure.recent, 1);
    // The failure is keyed by its error record.
    assert_eq!(failure.at_ms, NOW_MS - 6_000);
    assert_eq!(
        failure.id,
        failure_id("codex", &error["timestamp"], &[], "")
    );
    // A turn that replied, or an error that was not the turn's last word, is not a failure.
    assert_eq!(
        codex_turn_failure(&lines(&[
            started(9_000),
            error.clone(),
            complete(json!("done"))
        ])),
        None
    );
    assert_eq!(
        codex_turn_failure(&lines(&[started(9_000), complete(Value::Null)])),
        None
    );
    assert_eq!(codex_turn_failure(&lines(&[started(9_000), error])), None);
    // A stream warning is not a failed turn.
    let warning = codex(
        5_000,
        json!({"type":"stream_error","message":"Reconnecting... 1/5"}),
    );
    assert_eq!(codex_turn_failure(&lines(&[started(9_000), warning])), None);
}

#[test]
fn a_codex_failure_is_reported_only_while_it_is_the_conversations_latest_turn() {
    let failure = failed(5_000, json!("server_overloaded"));
    let settings = codex(4_000, json!({"type":"thread_settings_applied"}));
    let token_count = codex(4_000, json!({"type":"token_count","info":null}));
    assert_eq!(
        codex_recent(&[failure.clone(), settings, token_count]),
        Some(1)
    );
    for next in [
        "task_started",
        "turn_started",
        "turn_aborted",
        "user_message",
    ] {
        assert_eq!(
            codex_turn_failure(&lines(&[
                failure.clone(),
                codex(1_000, json!({"type":next}))
            ])),
            None,
            "{next}"
        );
    }
    let replied = codex(
        1_000,
        json!({"type":"task_complete","last_agent_message":"done","error":null}),
    );
    assert_eq!(
        codex_turn_failure(&lines(&[failure.clone(), replied])),
        None
    );
    // Rows of other kinds say nothing about the turn.
    let item = json!({"type":"response_item","timestamp":stamp(NOW_MS - 1_000),"payload":{}});
    assert_eq!(codex_recent(&[failure.clone(), item]), Some(1));
    // Blank lines between records are not records.
    let spaced = format!("{failure}\n\n\n");
    assert_eq!(transient(codex_turn_failure(&spaced)), Some(1));
    // A record still being written is read once it is complete.
    let unfinished = format!("{}{{\"type\":\"event_msg\",\"payl", lines(&[failure]));
    assert_eq!(codex_turn_failure(&unfinished), None);
    assert_eq!(codex_turn_failure(""), None);
}

#[test]
fn a_codex_failure_without_a_time_is_reported_but_never_due() {
    let mut row = failed(5_000, json!("server_overloaded"));
    row.as_object_mut().unwrap().remove("timestamp");
    let failure = codex_turn_failure(&lines(std::slice::from_ref(&row))).unwrap();
    assert_eq!(failure.at_ms, 0);
    well_formed(&failure);
    // The same record reads as the same failure, and another record as another.
    assert_eq!(
        codex_turn_failure(&lines(std::slice::from_ref(&row)))
            .unwrap()
            .id,
        failure.id
    );
    row["payload"]["error"]["codex_error_info"] = json!("internal_server_error");
    assert_ne!(codex_turn_failure(&lines(&[row])).unwrap().id, failure.id);
    assert_eq!(
        ContinuationPolicy::default().decide(&failure, 0, &[], None, NOW_MS),
        ContinuationDecision::LeaveToPerson(NO_TIMESTAMP)
    );
}

#[test]
fn codex_failures_within_the_window_are_counted() {
    let overloaded = json!("server_overloaded");
    let replied = |ago_ms| {
        codex(
            ago_ms,
            json!({"type":"task_complete","last_agent_message":"done","error":null}),
        )
    };
    let rows = [
        // Outside the window: not counted.
        started(WINDOW_MS + 60_000),
        failed(WINDOW_MS + 30_000, overloaded.clone()),
        started(5 * 3_600_000),
        failed(5 * 3_600_000 - 1_000, overloaded.clone()),
        started(3_600_000),
        replied(3_500_000),
        started(600_000),
        // A usage limit within the window is not one of these failures.
        failed(590_000, json!("usage_limit_exceeded")),
        started(120_000),
        failed(
            110_000,
            json!({"response_stream_disconnected":{"http_status_code":null}}),
        ),
        started(60_000),
        failed(5_000, overloaded.clone()),
    ];
    assert_eq!(codex_recent(&rows), Some(3));
    // The first record of a tail can be cut short. The count stops there.
    let tail = format!("0000\"}}}}\n{}", lines(&rows[8..]));
    assert_eq!(transient(codex_turn_failure(&tail)), Some(2));
}

// ---------------------------------------------------------------------------------------
// Claude
// ---------------------------------------------------------------------------------------

const SESSION: &str = "0b8bb2ac-7d63-4a8c-9a59-26c8b2f4f0a1";

fn claude(ago_ms: u64, row: Value) -> Value {
    let mut row = row;
    row["sessionId"] = json!(SESSION);
    row["timestamp"] = json!(stamp(NOW_MS - ago_ms));
    row
}

fn api_error(ago_ms: u64, error: &str, api_error: Value, status: Value) -> Value {
    claude(
        ago_ms,
        json!({"type":"assistant","isApiErrorMessage":true,"error":error,
               "apiError":api_error,"apiErrorStatus":status,
               "message":{"role":"assistant","content":[{"type":"text","text":"API Error"}]}}),
    )
}

fn prompt(ago_ms: u64) -> Value {
    claude(
        ago_ms,
        json!({"type":"user","message":{"role":"user","content":"go on"}}),
    )
}

fn turn_note(ago_ms: u64, subtype: &str) -> Value {
    claude(ago_ms, json!({"type":"system","subtype":subtype}))
}

fn worded(mut row: Value, words: &str) -> Value {
    row["message"]["content"][0]["text"] = json!(words);
    row
}

fn with(mut row: Value, field: &str, value: Value) -> Value {
    row[field] = value;
    row
}

/// A 429 that the client marks as a moment's hold.
fn hold() -> Value {
    let row = api_error(5_000, "rate_limit", Value::Null, json!(429));
    with(row, "apiErrorIsTransient", json!(true))
}

fn high_load(words: &str) -> Value {
    worded(
        api_error(5_000, "rate_limit", Value::Null, json!(529)),
        words,
    )
}

fn quota() -> Value {
    json!({"status": "rejected", "resetsAt": 1_764_633_600, "rateLimitType": "five_hour"})
}

/// The account's usage limit, as the client records it.
fn usage_limit() -> Value {
    let row = api_error(
        5_000,
        "rate_limit",
        json!("usage_limit_reached"),
        json!(429),
    );
    worded(
        with(row, "quotaLimits", quota()),
        "You've hit your limit \u{b7} resets 6pm",
    )
}

fn claude_recent(rows: &[Value]) -> Option<u32> {
    transient(claude_turn_failure(&lines(rows)))
}

#[test]
fn wide_claude_results_cannot_hide_a_question_from_the_retry_reader() {
    let dir = temp_dir("question");
    let path = dir.join("transcript.jsonl");
    let ask = claude(
        1500,
        json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","name":"AskUserQuestion","id":"open"}
        ]}}),
    );
    let failure = api_error(1000, "server_error", Value::Null, json!(503));
    for size in [DEFAULT_TAIL_BYTES, 2_100_000] {
        let result = claude(
            1300,
            json!({"type":"user","message":{"content":[
                {"type":"tool_result","tool_use_id":"other","content":"x".repeat(size)},
                {"type":"text","text":"Extra tool context"}
            ]}}),
        );
        let rows = [prompt(1800), ask.clone(), result, failure.clone()];
        fs::write(&path, lines(&rows)).unwrap();
        let short = read_tail(&path, DEFAULT_TAIL_BYTES).unwrap();
        assert!(claude_session_failure(&short, SESSION).is_some());
        // The first look at a long file only starts the read. This one waits for its end.
        let provider = vapor_proto::ProviderKind::Claude;
        assert!(crate::completed_turn::read_completed_turn(provider, &path).is_none());
        let seen = crate::completed_turn::read_turn_tail(provider, &path).unwrap();
        assert!(claude_session_failure(seen.for_automation().unwrap(), SESSION).is_none());
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn transient_failure_does_not_answer_an_open_claude_form() {
    let failure = api_error(1000, "server_error", Value::Null, json!(503));
    let ask = claude(
        1500,
        json!({"type":"assistant","message":{"content":[{"type":"tool_use","name":"AskUserQuestion","id":"choose"}]}}),
    );
    assert!(claude_turn_failure(&lines(&[ask.clone(), failure.clone()])).is_none());
    assert!(claude_turn_failure(&lines(&[ask, prompt(1200), failure])).is_some());
}

#[test]
fn a_claude_hold_is_neither_a_sign_in_nor_a_quota_reset() {
    let error = api_error(5_000, "authentication_failed", Value::Null, json!(401));
    let row = worded(
        error.clone(),
        &format!("{CLAUDE_ACCOUNT_HELD} (Reference: TS-example)"),
    );
    for refusal in [
        row.clone(),
        worded(
            api_error(5_000, "unknown", Value::Null, json!(403)),
            "Your account is on hold and can't use Claude Code.",
        ),
    ] {
        let text = lines(&[refusal]);
        let failure = claude_session_failure(&text, SESSION).unwrap();
        well_formed(&failure);
        assert_eq!(failure.kind, FailureKind::AccountHeld);
        assert_eq!(failure.summary, CLAUDE_ACCOUNT_HELD);
        assert_ne!(
            failure.id,
            claude_session_failure(&lines(std::slice::from_ref(&error)), SESSION)
                .unwrap()
                .id
        );
        assert_eq!(claude_session_failure(&text, "other"), None);
        assert_eq!(claude_session_failure(text.trim_end(), SESSION), None);
        assert!(matches!(
            ContinuationPolicy::default().decide(&failure, 0, &[], None, NOW_MS),
            LeaveToPerson(_)
        ));
    }
    let mut tool = worded(
        api_error(5_000, "unknown", Value::Null, json!(403)),
        CLAUDE_ACCOUNT_HELD,
    );
    tool["message"]["content"][0]["type"] = json!("tool_result");
    for rows in [
        vec![with(row.clone(), "isApiErrorMessage", json!(false))],
        vec![tool],
        vec![row, prompt(1_000)],
        vec![worded(
            api_error(5_000, "unknown", Value::Null, json!(403)),
            "Forbidden",
        )],
    ] {
        assert_eq!(claude_session_failure(&lines(&rows), SESSION), None);
    }
}

/// The kind and the words are those of Claude Code 2.1.357, for a person's own plan and for a
/// seat in an organization.
#[test]
fn a_claude_login_without_access_leaves_the_turn_to_another_login() {
    for words in [
        "Claude Code can't use your Claude subscription, usually because your plan has ended or \
         a payment is past due · Pay or renew at https://claude.ai/settings/billing (if you just \
         paid, try again shortly)",
        "Claude Code can't use your Claude subscription, usually because your organization's \
         payment is past due, its plan has ended, or you don't have a seat that includes Claude \
         Code · Ask an owner of your organization to check the plan at \
         https://claude.ai/admin-settings/billing and your seat at \
         https://claude.ai/admin-settings/members",
    ] {
        let row = worded(
            api_error(5_000, "oauth_org_not_allowed", Value::Null, json!(403)),
            words,
        );
        let text = lines(&[prompt(20_000), row.clone()]);
        let failure = claude_session_failure(&text, SESSION).unwrap();
        well_formed(&failure);
        assert_eq!(failure.kind, FailureKind::AccountHeld);
        assert!(failure.kind.can_move());
        assert_eq!(failure.summary, CLAUDE_NO_ACCESS);
        assert!(provider_hold(
            vapor_proto::ProviderKind::Claude,
            &failure.summary
        ));
        // Only the row of a failed request says so, and an answer after it ends it.
        for rows in [
            vec![with(row.clone(), "isApiErrorMessage", json!(false))],
            vec![row, prompt(1_000)],
        ] {
            assert_eq!(claude_session_failure(&lines(&rows), SESSION), None);
        }
    }
}

#[test]
fn a_lost_claude_sign_in_belongs_only_to_the_failed_turn() {
    let lost = api_error(5_000, "authentication_failed", Value::Null, json!(401));
    for row in [
        worded(lost.clone(), "Login expired · Please run /login"),
        worded(lost.clone(), "limit reached · resets 6pm"),
        with(lost.clone(), "apiErrorStatus", Value::Null),
    ] {
        let text = lines(&[prompt(20_000), row]);
        let failure = claude_session_failure(&text, SESSION).unwrap();
        well_formed(&failure);
        assert_eq!(failure.kind, FailureKind::SignInExpired);
        assert_eq!(failure.summary, CLAUDE_SIGN_IN_EXPIRED);
        let limit = api_error(
            5_000,
            "rate_limit",
            json!("usage_limit_reached"),
            json!(429),
        );
        assert_ne!(
            failure.id,
            claude_session_failure(&lines(&[limit]), SESSION)
                .unwrap()
                .id
        );
        assert_eq!(claude_session_failure(&text, "other"), None);
        assert_eq!(claude_session_failure(text.trim_end(), SESSION), None);
        assert_eq!(
            ContinuationPolicy::default().decide(&failure, 0, &[], None, NOW_MS),
            LeaveToPerson(SIGN_IN_EXPIRED)
        );
    }
    for rows in [
        vec![lost.clone(), prompt(1_000)],
        vec![with(lost.clone(), "isSidechain", json!(true))],
        vec![with(lost, "isApiErrorMessage", json!(false))],
        vec![worded(
            api_error(5_000, "unknown", Value::Null, json!(401)),
            "Login expired · Please run /login",
        )],
    ] {
        assert_eq!(claude_session_failure(&lines(&rows), SESSION), None);
    }
}

#[test]
fn claude_failures_that_asking_again_can_get_past() {
    for (error, kind, status) in [
        ("server_error", Value::Null, Value::Null),
        ("server_error", json!("connection_failed"), Value::Null),
        ("server_error", json!("no_response"), Value::Null),
        ("server_error", json!("stream_idle_timeout"), Value::Null),
        ("server_error", json!("computer_slept"), Value::Null),
        ("server_error", json!("empty_completion"), Value::Null),
        ("server_error", json!("request_timeout"), Value::Null),
        ("server_error", json!("unexpected_response"), Value::Null),
        ("server_error", Value::Null, json!(500)),
        ("server_error", Value::Null, json!(503)),
        ("overloaded", Value::Null, json!(529)),
        // A stream that went quiet or a response the client couldn't read can end without a
        // server's answer to classify it.
        ("unknown", json!("stream_idle_timeout"), Value::Null),
        ("unknown", json!("unexpected_response"), Value::Null),
        ("unknown", json!("unexpected_response"), json!(502)),
    ] {
        let rows = [
            prompt(20_000),
            api_error(5_000, error, kind.clone(), status.clone()),
        ];
        let failure =
            claude_turn_failure(&lines(&rows)).unwrap_or_else(|| panic!("{error} {kind} {status}"));
        assert_eq!(
            (failure.kind, failure.recent, failure.at_ms),
            (FailureKind::Transient, 1, NOW_MS - 5_000),
            "{error} {kind} {status}"
        );
        well_formed(&failure);
    }
    for (error, kind, status) in [
        ("rate_limit", Value::Null, json!(429)),
        (
            "rate_limit",
            json!("model_requires_usage_credits"),
            json!(429),
        ),
        ("authentication_failed", Value::Null, json!(403)),
        ("invalid_request", Value::Null, json!(400)),
        ("invalid_request", Value::Null, json!(413)),
        ("invalid_request", json!("network_edge_blocked"), json!(403)),
        ("server_error", json!("network_edge_blocked"), Value::Null),
        ("server_error", Value::Null, json!(404)),
        ("unknown", Value::Null, Value::Null),
        ("unknown", json!("network_edge_blocked"), Value::Null),
        ("unknown", json!("unexpected_response"), json!(403)),
        ("unknown", json!("max_output_tokens"), Value::Null),
        ("max_output_tokens", Value::Null, Value::Null),
    ] {
        let rows = [
            prompt(20_000),
            api_error(5_000, error, kind.clone(), status.clone()),
        ];
        assert_eq!(
            claude_turn_failure(&lines(&rows)),
            None,
            "{error} {kind} {status}"
        );
    }
    // The client marks a 429 it calls a moment's hold as transient.
    let limited = |kind: Value, status: Value, transient: Value| {
        let mut row = api_error(5_000, "rate_limit", kind, status);
        row["apiErrorIsTransient"] = transient;
        claude_recent(&[prompt(20_000), row])
    };
    assert_eq!(limited(Value::Null, json!(429), json!(true)), Some(1));
    assert_eq!(limited(Value::Null, Value::Null, json!(true)), Some(1));
    for (kind, status, transient) in [
        (Value::Null, json!(429), json!(false)),
        (Value::Null, json!(429), Value::Null),
        (json!("usage_limit_reached"), json!(429), json!(true)),
        (Value::Null, json!(400), json!(true)),
    ] {
        assert_eq!(
            limited(kind.clone(), status.clone(), transient.clone()),
            None,
            "{kind} {status} {transient}"
        );
    }
    for (what, row) in [
        (
            "a moment's hold in the client's words",
            worded(
                hold(),
                "API Error: Server is temporarily limiting requests (not your usage limit) \u{b7} \
                 this may be a temporary capacity issue.",
            ),
        ),
        // The server sheds a model's load. The client's words are all that tell it apart.
        (
            "high load",
            high_load("Opus is experiencing high load, please use /model to switch to Sonnet"),
        ),
        (
            "high load, short",
            high_load("Fable is experiencing high load. Switch to Sonnet."),
        ),
    ] {
        assert_eq!(claude_recent(&[prompt(20_000), row]), Some(1), "{what}");
    }
}

#[test]
fn a_claude_limit_or_a_coded_failure_is_never_transient() {
    // The client can mark a 429 it can't place as transient, a spend limit among them, and
    // a usage limit can come without its kind. An error code, quota figures or a reset time
    // rule a record out, and an error code rules out any failure.
    let limit = Some(FailureKind::UsageLimit);
    for (what, row, expected) in [
        (
            "spend limit code",
            with(
                hold(),
                "apiErrorCode",
                json!("enforced_spend_limit_reached"),
            ),
            None,
        ),
        ("quota figures", with(hold(), "quotaLimits", quota()), limit),
        (
            "spend limit words",
            worded(
                hold(),
                "API Error: Server is temporarily limiting requests (not your usage limit) \u{b7} \
                 spend limit reached \u{b7} resets Dec 3",
            ),
            limit,
        ),
        (
            "usage limit words",
            worded(hold(), "You've hit your limit \u{b7} resets 6pm"),
            limit,
        ),
        (
            "a monthly limit without a reset time",
            worded(
                hold(),
                "You've hit your org's monthly spend limit \u{b7} contact your admin to increase it",
            ),
            limit,
        ),
        (
            "used-up credits",
            worded(
                hold(),
                "You\u{2019}re out of usage credits \u{b7} /usage-credits to buy more",
            ),
            limit,
        ),
        (
            "an organization's used-up credits",
            worded(
                api_error(5_000, "billing_error", Value::Null, json!(403)),
                "Your organization is out of usage credits. Contact your admin to add more.",
            ),
            limit,
        ),
        (
            "an API key's balance",
            worded(
                api_error(5_000, "billing_error", Value::Null, json!(400)),
                "Credit balance is too low",
            ),
            None,
        ),
        ("the usage limit as recorded", usage_limit(), limit),
        (
            "the usage limit's kind alone",
            api_error(
                5_000,
                "rate_limit",
                json!("usage_limit_reached"),
                json!(429),
            ),
            limit,
        ),
        (
            "high load with quota figures",
            with(
                high_load("Opus is experiencing high load. Switch to Sonnet."),
                "quotaLimits",
                quota(),
            ),
            limit,
        ),
        (
            "server error with a code",
            with(
                api_error(5_000, "server_error", Value::Null, json!(500)),
                "apiErrorCode",
                json!("ccs_no_request_token"),
            ),
            None,
        ),
        (
            "lost connection with a code",
            with(
                api_error(
                    5_000,
                    "server_error",
                    json!("connection_failed"),
                    Value::Null,
                ),
                "apiErrorCode",
                json!("internal_policy_refused"),
            ),
            None,
        ),
    ] {
        let failure = claude_turn_failure(&lines(&[prompt(20_000), row]));
        if let Some(failure) = &failure {
            well_formed(failure);
            assert_eq!(failure.summary, "Claude usage limit reached", "{what}");
            assert_eq!(failure.recent, 1, "{what}");
        }
        assert_eq!(kind(failure), expected, "{what}");
    }
    // The policy never continues a usage limit, however old or untouched.
    let failure = claude_turn_failure(&lines(&[prompt(20_000), usage_limit()])).unwrap();
    assert_eq!(
        ContinuationPolicy::default().decide(&failure, 0, &[], None, NOW_MS),
        ContinuationDecision::LeaveToPerson(USAGE_LIMIT)
    );
}

#[test]
fn claude_summaries_name_the_cause_and_never_quote_the_record() {
    let summary = |row: Value| claude_turn_failure(&lines(&[row])).unwrap().summary;
    assert_eq!(
        summary(api_error(5_000, "overloaded", Value::Null, json!(529))),
        "API overloaded (529)"
    );
    assert_eq!(
        summary(api_error(5_000, "server_error", Value::Null, json!(503))),
        "API server error (503)"
    );
    assert_eq!(
        summary(api_error(
            5_000,
            "server_error",
            json!("connection_failed"),
            Value::Null
        )),
        "Connection to the API failed"
    );
    assert_eq!(
        summary(api_error(
            5_000,
            "unknown",
            json!("stream_idle_timeout"),
            Value::Null
        )),
        "API stream went idle"
    );
    assert_eq!(summary(hold()), "API temporarily limiting requests (429)");
    assert_eq!(
        summary(high_load("Opus is experiencing high load.")),
        "Model under high load (529)"
    );
    // Whatever the record's words hold, none of them reach the summary.
    let private = "PRIVATE-WORDS ".repeat(400);
    let row = worded(
        api_error(5_000, "server_error", Value::Null, json!(500)),
        &private,
    );
    let failure = claude_turn_failure(&lines(&[row])).unwrap();
    well_formed(&failure);
    assert!(!failure.summary.contains("PRIVATE"));
    let row = failed(5_000, json!("other"));
    let row = with(row, "note", json!(private));
    let failure = codex_turn_failure(&lines(&[row])).unwrap();
    assert!(!failure.summary.contains("PRIVATE"));
    let row = agy_failed(4, T + 5, &format!("{private} deadline exceeded"));
    let failure = antigravity_turn_failure(&lines(&[row])).unwrap();
    assert_eq!(failure.summary, "Antigravity deadline exceeded");
    // A status too large to be one still fits.
    let row = api_error(5_000, "server_error", Value::Null, json!(u64::MAX));
    well_formed(&claude_turn_failure(&lines(&[row])).unwrap());
}

#[test]
fn a_claude_failure_is_reported_only_while_nothing_has_followed_it() {
    let failure = api_error(
        5_000,
        "server_error",
        json!("connection_failed"),
        Value::Null,
    );
    // The client's own notes on the ended turn, its bookkeeping, and helpers' records do
    // not answer it.
    let quiet = [
        prompt(20_000),
        failure.clone(),
        turn_note(4_000, "turn_duration"),
        turn_note(4_000, "stop_hook_summary"),
        turn_note(3_000, "away_summary"),
        claude(3_000, json!({"type":"last-prompt"})),
        claude(3_000, json!({"type":"ai-title","title":"x"})),
        claude(3_000, json!({"type":"api-request"})),
        json!({"type":"api-request-blob"}),
        json!({"type":"session-owner"}),
        claude(3_000, json!({"type":"pr-link"})),
        json!({"type":"data-flow-records"}),
        json!({"type":"mode"}),
        json!({"type":"permission-mode"}),
        claude(2_000, json!({"type":"assistant","isSidechain":true})),
        claude(2_000, json!({"type":"assistant","agentId":"a1"})),
        claude(2_000, json!({"type":"user","isSidechain":true})),
        json!({"type":"file-history-snapshot","messageId":"m"}),
        json!(7),
        json!([]),
    ];
    let reported = claude_turn_failure(&lines(&quiet)).unwrap();
    assert_eq!(
        (reported.kind, reported.recent, reported.at_ms),
        (FailureKind::Transient, 1, NOW_MS - 5_000)
    );
    // It is the same failure however much follows it.
    assert_eq!(
        claude_turn_failure(&lines(&quiet[..2])).unwrap().id,
        reported.id
    );
    assert_eq!(
        reported.id,
        failure_id("claude", &failure["timestamp"], &[], "")
    );
    for next in [
        prompt(1_000),
        // The person stopped the turn.
        claude(
            1_000,
            json!({"type":"user","message":{"role":"user",
                   "content":[{"type":"text","text":"[Request interrupted by user]"}]}}),
        ),
        claude(
            1_000,
            json!({"type":"assistant","message":{"role":"assistant"}}),
        ),
        claude(1_000, json!({"type":"attachment"})),
        turn_note(1_000, "compact_boundary"),
        claude(1_000, json!({"type":"system"})),
        claude(
            1_000,
            json!({"type":"queue-operation","operation":"enqueue"}),
        ),
        // Rows are not matched against a session id: another conversation's row counts too.
        json!({"type":"user","sessionId":"6e2f3f43-1f8e-4e47-8f3c-4b6f9df29b11",
               "timestamp":stamp(NOW_MS - 2_000)}),
        // A later failure that asking again can't get past.
        api_error(1_000, "invalid_request", Value::Null, json!(400)),
    ] {
        let rows = [prompt(20_000), failure.clone(), next.clone()];
        assert_eq!(claude_turn_failure(&lines(&rows)), None, "{next}");
    }
    // A later usage limit is the latest failure, and is not transient.
    let rows = [prompt(20_000), failure.clone(), usage_limit()];
    assert_eq!(
        kind(claude_turn_failure(&lines(&rows))),
        Some(FailureKind::UsageLimit)
    );
    // A helper agent's failure is not the conversation's.
    let helper = with(failure.clone(), "isSidechain", json!(true));
    assert_eq!(
        claude_turn_failure(&lines(&[prompt(20_000), helper.clone()])),
        None
    );
    let agent = with(failure.clone(), "agentId", json!("a1"));
    assert_eq!(claude_turn_failure(&lines(&[prompt(20_000), agent])), None);
    let rows = [
        prompt(20_000),
        failure.clone(),
        with(helper, "timestamp", json!(stamp(NOW_MS))),
    ];
    assert_eq!(claude_turn_failure(&lines(&rows)).unwrap().id, reported.id);
    // A record still being written is read once it is complete.
    let unfinished = format!("{}{{\"type\":\"user\"", lines(&quiet));
    assert_eq!(claude_turn_failure(&unfinished), None);
    let whole = lines(&quiet);
    assert_eq!(claude_turn_failure(whole.trim_end()), None);
    // An unreadable line may have answered it, and a blank one can't.
    assert_eq!(claude_turn_failure(&format!("{whole}not json\n")), None);
    let blank = claude_turn_failure(&format!("{whole}\n"));
    assert_eq!(blank.unwrap().id, reported.id);
    assert_eq!(claude_turn_failure(""), None);
    assert_eq!(claude_turn_failure("\n"), None);
    // A tail that begins after the turn's first message still holds the failure.
    let cut = format!("d\":true}}\n{}", lines(&quiet[1..]));
    assert_eq!(claude_turn_failure(&cut).unwrap().id, reported.id);
}

/// While a limit stands, the client writes rows of its own: the notice of its wait, results
/// of background work that it holds in its queue, and the entry of its limit menu. None of
/// them says that the login has room again.
#[test]
fn a_claude_usage_limit_stands_while_only_the_client_writes() {
    for (what, after) in [
        (
            "the notice of the client's own wait",
            vec![claude(
                4_900,
                json!({"type":"system","subtype":"informational","content":"Usage limit reached \u{b7} set to continue automatically at 6pm"}),
            )],
        ),
        (
            "a background result held in the queue",
            vec![
                turn_note(4_000, "turn_duration"),
                claude(
                    3_000,
                    json!({"type":"queue-operation","operation":"enqueue","content":"<task-notification>\n<status>completed</status>\n</task-notification>"}),
                ),
            ],
        ),
        (
            "the entry of the limit menu",
            vec![claude(
                3_000,
                json!({"type":"system","subtype":"local_command","content":"<command-name>/rate-limit-options</command-name>"}),
            )],
        ),
    ] {
        let rows = [vec![prompt(20_000), usage_limit()], after].concat();
        assert_eq!(
            kind(claude_turn_failure(&lines(&rows))),
            Some(FailureKind::UsageLimit),
            "{what}"
        );
    }
}

#[test]
fn claude_failures_within_the_window_are_counted() {
    let failure = |ago_ms| api_error(ago_ms, "overloaded", Value::Null, json!(529));
    let rows = [
        prompt(WINDOW_MS + 60_000),
        failure(WINDOW_MS + 30_000),
        prompt(3_600_000),
        failure(3_590_000),
        prompt(120_000),
        api_error(110_000, "rate_limit", Value::Null, json!(429)),
        prompt(50_000),
        failure(45_000),
        prompt(30_000),
        failure(5_000),
    ];
    assert_eq!(claude_recent(&rows), Some(3));
    // A helper agent's failures are not the conversation's.
    let mut rows = rows.to_vec();
    rows.insert(8, with(failure(40_000), "isSidechain", json!(true)));
    assert_eq!(claude_recent(&rows), Some(3));
}

// ---------------------------------------------------------------------------------------
// Antigravity
// ---------------------------------------------------------------------------------------

/// 2027-01-15T08:00:00Z, in seconds.
const T: u64 = 1_800_000_000;

fn agy_stamp(at_secs: u64) -> String {
    let of_day = at_secs - DAY_MS / 1000;
    assert!(of_day < 86_400);
    format!(
        "2027-01-15T{:02}:{:02}:{:02}+00:00",
        of_day / 3600,
        of_day / 60 % 60,
        of_day % 60
    )
}

fn step(index: u32, at_secs: u64, kind: &str, source: &str) -> Value {
    json!({"step_index":index, "created_at":agy_stamp(at_secs),
           "type":kind, "source":source, "status":"DONE"})
}

fn agy_failed(index: u32, at_secs: u64, error: &str) -> Value {
    let mut row = step(index, at_secs, "ERROR_MESSAGE", "SYSTEM");
    row["error"] = json!(error);
    row
}

fn reported(rows: &[Value]) -> Option<TurnFailure> {
    antigravity_turn_failure(&lines(rows))
}

#[test]
fn an_antigravity_writer_can_reopen_only_for_older_work() {
    let current = |tail: &str| antigravity_limit_still_current(tail, NOW_MS);
    let old = step(7, T, "PLANNER_RESPONSE", "MODEL");
    let mut tail = lines(&[old]);
    assert!(current(&tail));
    assert!(!current(""));
    assert!(!current(&format!("{tail}{{")));
    assert!(!current(&format!("{tail}{{}}\n")));
    let tool = with(
        step(8, T, "GENERIC", "MODEL"),
        "created_at",
        json!(stamp(NOW_MS + 1)),
    );
    tail.push_str(&lines(&[
        tool,
        agy_failed(9, T, "Individual quota reached"),
        step(10, T, "CHECKPOINT", "SYSTEM"),
    ]));
    assert!(!current(&tail));
}

#[test]
fn a_late_antigravity_step_from_the_second_of_the_notice_came_before_it() {
    let edit = with(
        step(8, NOW_MS / 1000, "GENERIC", "MODEL"),
        "content",
        json!("Edited parser.rs"),
    );
    // The refusal leaves the answer that it cut off, and a step of its own.
    let mut cut_off = step(9, NOW_MS / 1000 + 1, "PLANNER_RESPONSE", "MODEL");
    cut_off["status"] = json!("ERROR");
    cut_off["error"] = json!("Individual quota reached");
    let refusal = agy_failed(10, NOW_MS / 1000 + 1, "Individual quota reached");
    let current = |rows: &[&Value], at| {
        let rows: Vec<Value> = rows.iter().map(|row| (*row).clone()).collect();
        antigravity_limit_still_current(&lines(&rows), at)
    };
    for last in [
        edit.clone(),
        // A task that goes on beside the agent, and a tool that failed.
        with(edit.clone(), "status", json!("RUNNING")),
        with(edit.clone(), "error", json!("failed")),
    ] {
        assert!(!current(&[&last], NOW_MS - 1), "{last}");
        assert!(current(&[&last], NOW_MS + 250), "{last}");
        assert!(current(&[&last, &cut_off, &refusal], NOW_MS + 250));
    }
    for (fraction, start) in [("2", 200), ("24", 240), ("249", 249), ("249999", 249)] {
        let timestamp = format!("2027-01-15T12:00:00.{fraction}Z");
        let precise = with(edit.clone(), "created_at", json!(timestamp));
        assert!(!current(&[&precise], NOW_MS + start - 1), "{precise}");
        assert!(current(&[&precise], NOW_MS + start), "{precise}");
    }
}

#[test]
fn antigravity_progress_requires_a_dated_step_from_the_client_or_model() {
    use HandoffProgress::{Advanced, Unknown};
    let progress = |row: Value| {
        let tail = lines(&[row, step(9, T + 60, "CHECKPOINT", "SYSTEM")]);
        handoff_progress(
            vapor_proto::ProviderKind::Antigravity,
            &tail,
            "Handoff.",
            T * 1000,
        )
    };
    let tool = with(
        step(8, T + 30, "GENERIC", "MODEL"),
        "content",
        json!("Edited parser.rs"),
    );
    assert_eq!(progress(tool.clone()), Advanced);
    for ambiguous in [
        with(tool.clone(), "status", json!("RUNNING")),
        with(tool.clone(), "source", json!("SYSTEM")),
        with(tool.clone(), "created_at", Value::Null),
        with(tool.clone(), "created_at", json!(agy_stamp(T - 1))),
        with(tool, "content", Value::Null),
        with(
            step(8, T + 30, "USER_INPUT", "USER_EXPLICIT"),
            "truncated_fields",
            json!(["content"]),
        ),
    ] {
        assert_eq!(progress(ambiguous), Unknown);
    }
}

#[test]
fn what_antigravity_did_in_the_second_of_its_start_came_after_it() {
    use HandoffProgress::{Advanced, PromptOnly, Unknown};
    let request = step(0, T, "USER_INPUT", "USER_EXPLICIT");
    let request = with(request, "content", json!("Handoff."));
    let tool = with(step(1, T, "GENERIC", "MODEL"), "content", json!("Edited."));
    let rows = [request, tool];
    let progress = |rows: &[Value], start| {
        let antigravity = vapor_proto::ProviderKind::Antigravity;
        handoff_progress(antigravity, &lines(rows), "Handoff.", start)
    };
    for start in [T * 1000, T * 1000 + 999] {
        assert_eq!(progress(&rows[..1], start), PromptOnly);
        assert_eq!(progress(&rows, start), Advanced);
    }
    assert_eq!(progress(&rows, (T + 1) * 1000), Unknown);
}

#[test]
fn antigravity_quota_failures_are_usage_limits_with_a_stable_identity() {
    let exhausted = "Model error: RESOURCE_EXHAUSTED (code 429): quota exceeded";
    let a = agy_failed(4, T + 100, exhausted);
    let b = agy_failed(8, T + 110, exhausted);
    let checkpoint = step(9, T + 111, "CHECKPOINT", "SYSTEM");
    let first = reported(std::slice::from_ref(&a)).unwrap();
    let repeat = reported(&[a, b.clone(), checkpoint]).unwrap();
    assert_eq!(first.kind, FailureKind::UsageLimit);
    assert_eq!(first.at_ms, (T + 100) * 1000);
    assert_eq!((repeat.kind, repeat.recent), (FailureKind::UsageLimit, 2));
    assert_ne!(repeat.id, first.id);
    well_formed(&repeat);
    assert_eq!(repeat.summary, "Antigravity usage limit reached");
    // The same step reads as the same failure whatever surrounds it.
    assert_eq!(reported(std::slice::from_ref(&b)).unwrap().id, repeat.id);
    // Timestamps can have only second resolution. The step tells two failures apart.
    let same_second = agy_failed(12, T + 110, exhausted);
    assert_ne!(reported(&[same_second]).unwrap().id, repeat.id);
    for words in [
        "Quota exceeded",
        "You have reached the quota for this model",
        "You have exhausted your quota",
        "Antigravity usage limit",
        "Your quota has been exhausted",
        "Your quota will reset in 2 hours",
        "Third-party quota reached. Please switch to Gemini models or upgrade your subscription.",
        "You've reached your Google AI Plus quota limit.",
        "Your AI credits balance is too low to continue.",
        "Your organization's prepaid balance is insufficient.",
        "your organization's AI spending limit was reached; ask your admin to raise it",
    ] {
        assert_eq!(
            kind(reported(&[agy_failed(1, T + 50, words)])),
            Some(FailureKind::UsageLimit),
            "{words}"
        );
    }
    assert_eq!(
        ContinuationPolicy::default().decide(&repeat, 0, &[], None, (T + 600) * 1000),
        ContinuationDecision::LeaveToPerson(USAGE_LIMIT)
    );
}

#[test]
fn only_an_explicit_antigravity_block_carries_an_appeal() {
    const LINK: &str = "https://forms.gle/ExampleAppeal";
    let details = json!({"error":{"code":403,"status":"PERMISSION_DENIED",
        "details":[{"reason":"TOS_VIOLATION","metadata":{"appeal_url":LINK}}]}});
    let prefix = "Service error: PERMISSION_DENIED (code 403): ";
    let direct = agy_failed(
        1,
        T,
        &format!("{prefix}{AGY_BLOCKED} Submit an appeal: {LINK}"),
    );
    let notice = format!("{AGY_BLOCKED} {LINK}");
    for row in [
        direct.clone(),
        agy_failed(1, T, &format!("{prefix}{details}")),
        with(
            agy_failed(1, T, "TOS_VIOLATION_CONTACT_SUPPORT"),
            "appeal_url",
            json!(LINK),
        ),
        with(agy_failed(1, T, ""), "error", details["error"].clone()),
    ] {
        let failure = reported(&[row, step(2, T, "CHECKPOINT", "SYSTEM")]).unwrap();
        well_formed(&failure);
        assert_eq!(failure.kind, FailureKind::AccountHeld);
        assert_eq!(failure.summary, notice);
        assert!(provider_hold(
            vapor_proto::ProviderKind::Antigravity,
            &failure.summary
        ));
        assert_ne!(
            failure.id,
            reported(&[agy_failed(1, T, "Quota exceeded")]).unwrap().id
        );
        assert_ne!(
            failure.id,
            reported(&[agy_failed(1, T, "UNAUTHENTICATED (code 401)")])
                .unwrap()
                .id
        );
    }
    let form = "https://docs.google.com/forms/d/e/ExamplePublicAppealFormIdentifier/viewform";
    let row = with(agy_failed(1, T, "TOS_VIOLATION"), "appealUrl", json!(form));
    let failure = reported(&[row]).unwrap();
    well_formed(&failure);
    assert_eq!(failure.summary, format!("Submit an appeal {form}"));
    assert!(provider_hold(
        vapor_proto::ProviderKind::Antigravity,
        &failure.summary
    ));
    for link in [
        "https://forms.gle.example.test/fake",
        "https://forms.gle/id?private=1",
        "http://forms.gle/id",
    ] {
        let error = with(
            agy_failed(1, T, "WORKSPACE_TOS_VIOLATION_CONTACT_SUPPORT"),
            "appeal_url",
            json!(link),
        );
        assert_eq!(reported(&[error]).unwrap().summary, AGY_BLOCKED);
        assert!(!provider_hold(
            vapor_proto::ProviderKind::Antigravity,
            &format!("{AGY_BLOCKED} {link}")
        ));
    }
    for later in [
        with(direct.clone(), "status", json!("RUNNING")),
        with(direct.clone(), "source", json!("MODEL")),
        with(direct.clone(), "type", json!("TOOL_RESULT")),
        agy_failed(2, T, &format!("The tool reported: {AGY_BLOCKED}")),
        agy_failed(2, T, &format!("{prefix}Update billing. {LINK}")),
        agy_failed(2, T, &format!("{prefix}Verify your account to continue.")),
        step(2, T, "USER_INPUT", "USER_EXPLICIT"),
    ] {
        assert_eq!(reported(&[direct.clone(), later]), None);
    }
}

#[test]
fn only_a_finished_antigravity_service_error_can_expire_the_sign_in() {
    let expired = "authentication expired; please sign in again";
    for words in [
        expired,
        "saved credentials are expired or revoked",
        "stored CLI credentials are expired or revoked; run `agy login` to sign in again",
        "Service error: UNAUTHENTICATED (code 401): authentication expired",
    ] {
        let failure =
            reported(&[agy_failed(1, T, words), step(2, T, "CHECKPOINT", "SYSTEM")]).unwrap();
        assert_eq!(failure.kind, FailureKind::SignInExpired);
        assert_eq!(failure.summary, ANTIGRAVITY_SIGN_IN_EXPIRED);
        assert_ne!(
            failure.id,
            reported(&[agy_failed(1, T, "Quota exceeded")]).unwrap().id
        );
    }
    let row = agy_failed(1, T, expired);
    for other in [
        with(row.clone(), "status", json!("RUNNING")),
        with(row.clone(), "source", json!("MODEL")),
        with(row.clone(), "type", json!("TOOL_RESULT")),
        agy_failed(2, T, &format!("The tool reported: {expired}")),
        agy_failed(2, T, "HTTP 401"),
        step(2, T, "USER_INPUT", "USER_EXPLICIT"),
    ] {
        assert_eq!(reported(&[row.clone(), other]), None);
    }
    assert_eq!(antigravity_turn_failure(&format!("{row}\n{{")), None);
}

#[test]
fn antigravity_transient_failures_are_counted_and_ordinary_failures_wait() {
    let dropped = "Service error: UNAVAILABLE (code 503): service temporarily unavailable";
    let interrupted = "The stream was interrupted. Please continue the conversation.";
    let a = agy_failed(1, T + 2, dropped);
    let b = agy_failed(5, T + 60, interrupted);
    let failure = reported(&[a.clone(), b.clone()]).unwrap();
    assert_eq!(
        (failure.kind, failure.recent, failure.at_ms),
        (FailureKind::Transient, 2, (T + 60) * 1000)
    );
    assert_eq!(failure.summary, "Antigravity stream interrupted");
    well_formed(&failure);
    for (words, summary) in [
        (dropped, "Antigravity service unavailable (503)"),
        (
            "Service error: INTERNAL (code 500): try again",
            "Antigravity internal error (500)",
        ),
        ("Deadline exceeded", "Antigravity deadline exceeded"),
        (
            "read tcp: connection reset by peer",
            "Antigravity connection reset",
        ),
        ("stream idle timeout", "Antigravity stream went idle"),
    ] {
        let failure = reported(&[agy_failed(1, T + 50, words)]).unwrap();
        assert_eq!(failure.kind, FailureKind::Transient, "{words}");
        assert_eq!(failure.summary, summary);
    }
    for words in [
        "Access denied",
        "Permission denied (code 403)",
        "authentication failed",
        "Canceled by user",
        // A dropped stream is only the service's own word when its error starts with it.
        "The tool reported: the stream was interrupted.",
        "",
    ] {
        assert_eq!(reported(&[agy_failed(1, T + 50, words)]), None, "{words}");
    }
    // A quota failure is not counted with the transient ones, nor one out of the window.
    let old = agy_failed(0, T - WINDOW_MS / 1000 + 59, dropped);
    let quota = agy_failed(2, T + 30, "Quota exceeded");
    let failure = reported(&[old, a, quota, b.clone()]).unwrap();
    assert_eq!(failure.recent, 2);
    // Only the provider's error field is read, and only on its own finished error.
    let mut quoted = step(6, T + 61, "ERROR_MESSAGE", "SYSTEM");
    quoted["content"] = json!(dropped);
    assert_eq!(reported(&[quoted.clone()]), None);
    quoted["error"] = json!({"message": dropped});
    assert_eq!(reported(&[quoted]), None);
    for (field, value) in [
        ("status", "RUNNING"),
        ("source", "MODEL"),
        ("type", "GENERIC"),
    ] {
        assert_eq!(
            reported(&[with(b.clone(), field, json!(value))]),
            None,
            "{field}"
        );
    }
    // A checkpoint may follow the failure. A step still being written, or an unreadable
    // one, means nothing is reported.
    let checkpoint = step(9, T + 61, "CHECKPOINT", "SYSTEM");
    let text = lines(&[b.clone(), checkpoint]);
    assert_eq!(
        kind(antigravity_turn_failure(&text)),
        Some(FailureKind::Transient)
    );
    assert_eq!(
        kind(antigravity_turn_failure(&format!("{text}\n\n"))),
        Some(FailureKind::Transient)
    );
    assert_eq!(
        antigravity_turn_failure(&format!("{text}{{\"type\":\"CHECK")),
        None
    );
    assert_eq!(antigravity_turn_failure(&format!("{text}7\n")), None);
    assert_eq!(antigravity_turn_failure(""), None);
    // A failure without a time is reported, and the policy leaves it alone.
    let mut untimed = b;
    untimed.as_object_mut().unwrap().remove("created_at");
    let failure = reported(&[untimed]).unwrap();
    assert_eq!(failure.at_ms, 0);
    well_formed(&failure);
}

// ---------------------------------------------------------------------------------------
// Reading the end of a file
// ---------------------------------------------------------------------------------------

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "vapor-interrupted-test-{label}-{}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn read_tail_returns_whole_lines_from_the_end_of_a_file() {
    let dir = temp_dir("tail");
    let path = dir.join("transcript.jsonl");
    fs::write(&path, "first\nsecond\nthird\n").unwrap();
    // Shorter than the most to read: all of it.
    assert_eq!(read_tail(&path, 1024).unwrap(), "first\nsecond\nthird\n");
    assert_eq!(read_tail(&path, 19).unwrap(), "first\nsecond\nthird\n");
    assert_eq!(
        read_tail(&path, usize::MAX).unwrap(),
        "first\nsecond\nthird\n"
    );
    // Longer: the line the tail begins inside is dropped.
    assert_eq!(read_tail(&path, 10).unwrap(), "third\n");
    assert_eq!(read_tail(&path, 18).unwrap(), "second\nthird\n");
    // A tail that begins exactly at a line's start keeps that line.
    assert_eq!(read_tail(&path, 13).unwrap(), "second\nthird\n");
    assert_eq!(read_tail(&path, 6).unwrap(), "third\n");
    // A tail inside the last line holds no whole line.
    assert_eq!(read_tail(&path, 5).unwrap(), "");
    assert_eq!(read_tail(&path, 1).unwrap(), "");
    assert_eq!(read_tail(&path, 0).unwrap(), "");
    // A last line still being written is returned as it is.
    fs::write(&path, "first\nsecond\nthi").unwrap();
    assert_eq!(read_tail(&path, 12).unwrap(), "second\nthi");
    assert_eq!(read_tail(&path, 3).unwrap(), "thi");
    assert_eq!(read_tail(&path, 2).unwrap(), "");
    // Bytes that are not UTF-8 are replaced, and a cut character is dropped with its line.
    fs::write(&path, b"caf\xc3\xa9\n\xff\xfe\nlast\n").unwrap();
    assert_eq!(read_tail(&path, 9).unwrap(), "\u{fffd}\u{fffd}\nlast\n");
    assert_eq!(
        read_tail(&path, 64).unwrap(),
        "caf\u{e9}\n\u{fffd}\u{fffd}\nlast\n"
    );
    fs::write(&path, "").unwrap();
    assert_eq!(read_tail(&path, 64).unwrap(), "");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn read_tail_reads_only_a_regular_file() {
    let dir = temp_dir("refused");
    let missing = read_tail(&dir.join("missing.jsonl"), 64).unwrap_err();
    assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    let directory = read_tail(&dir, 64).unwrap_err();
    assert_eq!(directory.kind(), io::ErrorKind::InvalidInput);
    #[cfg(unix)]
    {
        let real = dir.join("real.jsonl");
        fs::write(&real, "line\n").unwrap();
        let link = dir.join("link.jsonl");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(read_tail(&real, 64).unwrap(), "line\n");
        let linked = read_tail(&link, 64).unwrap_err();
        assert_eq!(linked.kind(), io::ErrorKind::InvalidInput);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_failure_is_found_in_the_tail_of_a_long_transcript() {
    let dir = temp_dir("long");
    let path = dir.join("transcript.jsonl");
    let mut rows: Vec<Value> = (0..400).map(|i| prompt(3_600_000 - i)).collect();
    rows.push(api_error(5_000, "overloaded", Value::Null, json!(529)));
    rows.push(turn_note(4_000, "turn_duration"));
    fs::write(&path, lines(&rows)).unwrap();
    assert!(fs::metadata(&path).unwrap().len() > 8 * 1024);
    let tail = read_tail(&path, 2 * 1024).unwrap();
    assert!(tail.len() <= 2 * 1024);
    let failure = claude_turn_failure(&tail).unwrap();
    assert_eq!(failure, claude_turn_failure(&lines(&rows)).unwrap());
    assert_eq!(failure.summary, "API overloaded (529)");
    let _ = fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------------------
// Policy
// ---------------------------------------------------------------------------------------

use ContinuationDecision::{Continue, LeaveToPerson, WaitUntil};

/// When this terminal's client started: an hour before the fixtures' failures.
const STARTED_MS: u64 = NOW_MS - 3_600_000;

fn transient_failure(at_ms: u64, recent: u32) -> TurnFailure {
    TurnFailure {
        id: "f".into(),
        kind: FailureKind::Transient,
        at_ms,
        summary: "API overloaded (529)".into(),
        recent,
    }
}

fn decide(
    failure: &TurnFailure,
    attempted_at_ms: &[u64],
    last_typed_at_ms: Option<u64>,
    now_ms: u64,
) -> ContinuationDecision {
    ContinuationPolicy::default().decide(
        failure,
        STARTED_MS,
        attempted_at_ms,
        last_typed_at_ms,
        now_ms,
    )
}

#[test]
fn the_default_policy_is_fifteen_seconds_to_half_an_hour_over_six_hours() {
    assert_eq!(
        ContinuationPolicy::default(),
        ContinuationPolicy {
            first_wait_ms: 15_000,
            longest_wait_ms: 1_800_000,
            window_ms: 21_600_000,
            most_failures: 12,
        }
    );
    assert_eq!(
        CONTINUE_PROMPT,
        "Continue the interrupted turn from the last confirmed result. Check completed work before repeating any action."
    );
}

#[test]
fn each_failure_doubles_the_wait_up_to_half_an_hour() {
    let waits = [
        15_000, 30_000, 60_000, 120_000, 240_000, 480_000, 960_000, 1_800_000, 1_800_000,
        1_800_000, 1_800_000, 1_800_000,
    ];
    for (recent, wait) in (1u32..).zip(waits) {
        // Counted from the transcript.
        let failure = transient_failure(NOW_MS, recent);
        assert_eq!(
            decide(&failure, &[], None, NOW_MS),
            WaitUntil(NOW_MS + wait)
        );
        assert_eq!(
            decide(&failure, &[], None, NOW_MS + wait - 1),
            WaitUntil(NOW_MS + wait),
            "{recent}"
        );
        assert_eq!(
            decide(&failure, &[], None, NOW_MS + wait),
            Continue,
            "{recent}"
        );
        // Counted from this session's own continuations, a minute apart before the failure.
        let attempts: Vec<u64> = (1..u64::from(recent))
            .map(|n| NOW_MS - n * 60_000)
            .collect();
        let failure = transient_failure(NOW_MS, 1);
        assert_eq!(
            decide(&failure, &attempts, None, NOW_MS + wait - 1),
            WaitUntil(NOW_MS + wait),
            "{recent}"
        );
        assert_eq!(
            decide(&failure, &attempts, None, NOW_MS + wait),
            Continue,
            "{recent}"
        );
    }
    // A count of none is treated as the first failure.
    assert_eq!(
        decide(&transient_failure(NOW_MS, 0), &[], None, NOW_MS),
        WaitUntil(NOW_MS + 15_000)
    );
    // The larger of the two counts decides.
    let attempts = [NOW_MS - 120_000, NOW_MS - 60_000];
    assert_eq!(
        decide(&transient_failure(NOW_MS, 2), &attempts, None, NOW_MS),
        WaitUntil(NOW_MS + 60_000)
    );
    assert_eq!(
        decide(&transient_failure(NOW_MS, 5), &attempts, None, NOW_MS),
        WaitUntil(NOW_MS + 240_000)
    );
}

#[test]
fn a_thirteenth_failure_within_six_hours_is_left_to_the_person() {
    let later = NOW_MS + LONGEST_WAIT_MS;
    assert_eq!(
        decide(&transient_failure(NOW_MS, 12), &[], None, later),
        Continue
    );
    assert_eq!(
        decide(&transient_failure(NOW_MS, 13), &[], None, later),
        LeaveToPerson(TOO_MANY)
    );
    assert_eq!(
        decide(&transient_failure(NOW_MS, u32::MAX), &[], None, later),
        LeaveToPerson(TOO_MANY)
    );
    // Twelve continuations typed in the window make the next failure the thirteenth, even
    // when the transcript text holds only the latest.
    let attempts: Vec<u64> = (1..=12).map(|n| NOW_MS - n * 60_000).collect();
    let failure = transient_failure(NOW_MS, 1);
    assert_eq!(
        decide(&failure, &attempts, None, later),
        LeaveToPerson(TOO_MANY)
    );
    assert_eq!(decide(&failure, &attempts[1..], None, later), Continue);
    // Continuations that have left the window no longer count.
    let mut aged = attempts.clone();
    aged[11] = later - WINDOW_MS;
    assert_eq!(decide(&failure, &aged, None, later), Continue);
    aged[11] = later - WINDOW_MS + 1;
    assert_eq!(
        decide(&failure, &aged, None, later),
        LeaveToPerson(TOO_MANY)
    );
}

#[test]
fn a_failure_older_than_six_hours_is_left_to_the_person() {
    let failure = transient_failure(NOW_MS, 1);
    assert_eq!(
        decide(&failure, &[], None, NOW_MS + WINDOW_MS - 1),
        Continue
    );
    assert_eq!(
        decide(&failure, &[], None, NOW_MS + WINDOW_MS),
        LeaveToPerson(TOO_OLD)
    );
    assert_eq!(
        decide(&failure, &[], None, NOW_MS + 10 * WINDOW_MS),
        LeaveToPerson(TOO_OLD)
    );
}

#[test]
fn typing_after_the_failure_leaves_it_to_the_person_for_good() {
    let failure = transient_failure(NOW_MS, 1);
    let due = NOW_MS + 15_000;
    assert_eq!(decide(&failure, &[], Some(NOW_MS - 1), due), Continue);
    assert_eq!(decide(&failure, &[], Some(0), due), Continue);
    for typed in [NOW_MS, NOW_MS + 1, NOW_MS + 5_000] {
        // Before the wait is over, when it is over, and long after.
        for now_ms in [typed.max(NOW_MS + 1), due, due + 3_600_000] {
            assert_eq!(
                decide(&failure, &[], Some(typed), now_ms),
                LeaveToPerson(TYPED_SINCE),
                "{typed} {now_ms}"
            );
        }
    }
}

#[test]
fn each_failure_is_continued_at_most_once() {
    let failure = transient_failure(NOW_MS, 1);
    let due = NOW_MS + 15_000;
    assert_eq!(decide(&failure, &[], None, due), Continue);
    // The caller typed the continuation and recorded when.
    let mut attempts = vec![due];
    for now_ms in [due, due + 1, due + 60_000, due + WINDOW_MS] {
        assert_eq!(
            decide(&failure, &attempts, None, now_ms),
            LeaveToPerson(ALREADY_CONTINUED),
            "{now_ms}"
        );
    }
    // The continued turn failed again: a new failure, waiting twice as long.
    let again = transient_failure(due + 40_000, 1);
    assert_eq!(
        decide(&again, &attempts, None, again.at_ms + 29_999),
        WaitUntil(again.at_ms + 30_000)
    );
    assert_eq!(
        decide(&again, &attempts, None, again.at_ms + 30_000),
        Continue
    );
    attempts.push(again.at_ms + 30_000);
    assert_eq!(
        decide(&again, &attempts, None, again.at_ms + 30_001),
        LeaveToPerson(ALREADY_CONTINUED)
    );
    // The order the continuations are listed in does not matter.
    attempts.reverse();
    assert_eq!(
        decide(&again, &attempts, None, again.at_ms + 30_001),
        LeaveToPerson(ALREADY_CONTINUED)
    );
}

#[test]
fn only_this_sessions_own_timed_transient_failures_are_continued() {
    let due = NOW_MS + 15_000;
    let limit = TurnFailure {
        kind: FailureKind::UsageLimit,
        ..transient_failure(NOW_MS, 1)
    };
    assert_eq!(decide(&limit, &[], None, due), LeaveToPerson(USAGE_LIMIT));
    assert_eq!(
        decide(&transient_failure(0, 1), &[], None, due),
        LeaveToPerson(NO_TIMESTAMP)
    );
    // A failure from before this terminal's client started came with the conversation it
    // resumed, and one from the instant it started cannot be told apart.
    let policy = ContinuationPolicy::default();
    let failure = transient_failure(NOW_MS, 1);
    assert_eq!(
        policy.decide(&failure, NOW_MS + 1, &[], None, due),
        LeaveToPerson(NOT_THIS_SESSION)
    );
    assert_eq!(
        policy.decide(&failure, NOW_MS, &[], None, due),
        LeaveToPerson(NOT_THIS_SESSION)
    );
    assert_eq!(
        policy.decide(&failure, NOW_MS - 1, &[], None, due),
        Continue
    );
    assert_eq!(policy.decide(&failure, 0, &[], None, due), Continue);
    // A failure stamped in the future is not this terminal's to answer.
    assert_eq!(
        decide(&failure, &[], None, NOW_MS - 1),
        LeaveToPerson(AHEAD_OF_CLOCK)
    );
}

#[test]
fn a_custom_policy_cannot_overflow() {
    let policy = ContinuationPolicy {
        first_wait_ms: u64::MAX / 2,
        longest_wait_ms: u64::MAX,
        window_ms: u64::MAX,
        most_failures: u32::MAX,
    };
    let failure = transient_failure(u64::MAX - 5, u32::MAX);
    assert_eq!(
        policy.decide(&failure, 0, &[1, 2, 3], None, u64::MAX - 1),
        WaitUntil(u64::MAX)
    );
    let none = ContinuationPolicy {
        first_wait_ms: 0,
        longest_wait_ms: 0,
        window_ms: 0,
        most_failures: 0,
    };
    let failure = transient_failure(NOW_MS, 1);
    assert_eq!(
        none.decide(&failure, 0, &[], None, NOW_MS),
        LeaveToPerson(TOO_OLD)
    );
}

#[test]
fn a_parsed_failure_is_continued_once_its_wait_is_over() {
    let rows = [
        prompt(60_000),
        api_error(20_000, "overloaded", Value::Null, json!(529)),
        turn_note(19_000, "turn_duration"),
    ];
    let failure = claude_turn_failure(&lines(&rows)).unwrap();
    assert_eq!(
        decide(&failure, &[], None, NOW_MS - 10_000),
        WaitUntil(NOW_MS - 5_000)
    );
    assert_eq!(decide(&failure, &[], None, NOW_MS), Continue);
    assert_eq!(
        decide(&failure, &[], Some(NOW_MS - 10_000), NOW_MS),
        LeaveToPerson(TYPED_SINCE)
    );
    assert_eq!(
        decide(&failure, &[NOW_MS], None, NOW_MS + 1),
        LeaveToPerson(ALREADY_CONTINUED)
    );
}

// ---------------------------------------------------------------------------------------
// Properties
// ---------------------------------------------------------------------------------------

const KEYS: &[&str] = &[
    "type",
    "subtype",
    "isApiErrorMessage",
    "error",
    "apiError",
    "apiErrorStatus",
    "apiErrorCode",
    "apiErrorIsTransient",
    "quotaLimits",
    "message",
    "content",
    "text",
    "timestamp",
    "isSidechain",
    "agentId",
    "payload",
    "codex_error_info",
    "last_agent_message",
    "http_status_code",
    "http_connection_failed",
    "response_stream_disconnected",
    "source",
    "status",
    "created_at",
    "step_index",
];

const WORDS: &[&str] = &[
    "assistant",
    "user",
    "system",
    "attachment",
    "turn_duration",
    "server_error",
    "overloaded",
    "rate_limit",
    "unknown",
    "connection_failed",
    "usage_limit_reached",
    "event_msg",
    "task_complete",
    "task_started",
    "error",
    "server_overloaded",
    "other",
    "usage_limit_exceeded",
    "stream disconnected before completion: reset",
    "ERROR_MESSAGE",
    "CHECKPOINT",
    "SYSTEM",
    "DONE",
    "Quota exceeded",
    "The stream was interrupted.",
    "Opus is experiencing high load",
    "You've hit your limit \u{b7} resets 6pm",
    "2027-01-15T08:00:00.000Z",
    "2027-01-15T09:30:00+00:00",
    "2027-01-15T",
];

/// A JSON value made of the fields and words the parsers look for, nested any which way.
fn field() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        any::<i64>().prop_map(Value::from),
        (0u64..700).prop_map(Value::from),
        any::<f64>().prop_map(Value::from),
        prop::sample::select(WORDS).prop_map(Value::from),
        ".{0,12}".prop_map(Value::from),
    ];
    leaf.prop_recursive(3, 24, 5, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Value::from),
            object(inner),
        ]
    })
}

fn object(inner: impl Strategy<Value = Value>) -> impl Strategy<Value = Value> {
    prop::collection::vec((prop::sample::select(KEYS), inner), 0..8).prop_map(|fields| {
        Value::Object(
            fields
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value))
                .collect(),
        )
    })
}

/// Records one to a line, the last one possibly cut short.
fn records() -> impl Strategy<Value = String> {
    (
        prop::collection::vec(object(field()), 0..8),
        any::<prop::sample::Index>(),
        any::<bool>(),
    )
        .prop_map(|(rows, cut, whole)| {
            let mut text = lines(&rows);
            if !whole && !text.is_empty() {
                let mut end = cut.index(text.len());
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                text.truncate(end);
            }
            text
        })
}

fn any_text() -> impl Strategy<Value = String> {
    prop_oneof![
        any::<String>(),
        "[ -~\\n\\r\\t{}\\[\\]\":,0-9]{0,200}",
        records()
    ]
}

fn check(failure: Option<TurnFailure>, now_ms: u64) {
    let Some(failure) = failure else {
        return;
    };
    well_formed(&failure);
    let decision = ContinuationPolicy::default().decide(&failure, 0, &[], None, now_ms);
    if !failure.kind.is_transient() {
        assert!(matches!(decision, LeaveToPerson(_)));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    // [limit.switch] [limit.safe] Command completion order need not match turn order.
    #[test]
    fn late_codex_exits_require_each_command_to_start_before_its_own_refusal(
        owners in prop::collection::vec((0usize..3, 0u64..5), 1..7),
    ) {
        let mut rows = Vec::new();
        let turns = [("build", 2_000), ("notice", 1_500), ("retry", 1_000)];
        for (id, at) in turns {
            rows.push(codex(at + 300, json!({"type":"task_started", "turn_id":id})));
            let mut end = failed(at, json!("usage_limit_exceeded"));
            end["payload"]["turn_id"] = json!(id);
            rows.push(end);
        }
        let refusal = codex_turn_failure(&lines(&rows)).unwrap();
        let mut valid = true;
        for (i, (owner, offset)) in owners.into_iter().enumerate() {
            let mut exit = prior_command_exit(900 - i as u64 * 100, i as u32);
            let (id, at) = turns[owner];
            exit["payload"]["turn_id"] = json!(id);
            exit["payload"]["started_at_ms"] = json!(NOW_MS - at + 1 - offset);
            valid &= offset > 1;
            rows.push(exit);
        }
        let tail = lines(&rows);
        prop_assert_eq!(codex_limit_still_current(&tail, refusal.at_ms, None), valid);
        prop_assert_eq!(codex_turn_failure(&tail), valid.then_some(refusal));
    }

    #[test]
    fn only_an_ordered_suffix_of_prior_command_exits_preserves_a_refusal(
        times in prop::collection::vec((1_950u64..4_000, 10u64..2_100), 1..6),
        sorted in any::<bool>(),
        complete in any::<bool>(),
    ) {
        let mut times = times;
        if sorted {
            times.sort_unstable_by_key(|&(_, end)| std::cmp::Reverse(end));
        }
        let expected = complete
            && times.iter().all(|&(start, end)| start > 2_000 && end < 2_000)
            && times.windows(2).all(|pair| pair[0].1 >= pair[1].1);
        let mut rows = vec![codex_quota_end()];
        for (i, (start, end)) in times.into_iter().enumerate() {
            let mut exit = prior_command_exit(end, i as u32);
            exit["payload"]["started_at_ms"] = json!(NOW_MS - start);
            rows.push(exit);
        }
        let mut tail = lines(&rows);
        if !complete {
            tail.pop();
        }
        prop_assert_eq!(codex_turn_failure(&tail).is_some(), expected);
        // The screen notice predates every generated exit. A command
        // already finished when the notice appears cannot supersede it.
        prop_assert_eq!(codex_limit_still_current(&tail, NOW_MS - 2_101, None), expected);

        rows[0]["payload"]["error"] = codex_routing_error();
        let mut routing = lines(&rows);
        if !complete {
            routing.pop();
        }
        prop_assert_eq!(codex_turn_failure(&routing).is_some(), expected);
        prop_assert!(!codex_limit_still_current(&routing, NOW_MS - 2_101, None));
    }

    #[test]
    fn the_parsers_never_panic_and_report_only_well_formed_failures(
        text in any_text(),
        now_ms in any::<u64>(),
    ) {
        check(claude_turn_failure(&text), now_ms);
        check(codex_turn_failure(&text), now_ms);
        check(antigravity_turn_failure(&text), now_ms);
        let _ = antigravity_limit_still_current(&text, now_ms);
    }

    #[test]
    fn anything_later_in_the_conversation_answers_a_failure(
        text in any_text(),
        failed_first in any::<bool>(),
        typed in "[^\\n\\r]{0,40}",
    ) {
        // A real failure first, so the property is not only about text that holds none.
        let claude_text = if failed_first {
            format!("{text}\n{}", lines(&[api_error(5_000, "overloaded", Value::Null, json!(529))]))
        } else {
            text.clone()
        };
        let user = claude(1_000, json!({"type":"user","message":{"role":"user","content":typed}}));
        prop_assert_eq!(claude_turn_failure(&format!("{claude_text}{user}\n")), None);
        prop_assert_eq!(claude_turn_failure(&format!("{claude_text}\n{user}\n")), None);

        let codex_text = if failed_first {
            format!("{text}\n{}", lines(&[failed(5_000, json!("server_overloaded"))]))
        } else {
            text.clone()
        };
        for next in ["task_started", "turn_started", "turn_aborted", "user_message"] {
            let next = codex(1_000, json!({"type":next,"message":typed}));
            let updated = format!("{codex_text}\n{next}\n");
            prop_assert_eq!(codex_turn_failure(&updated), None);
            prop_assert!(!codex_limit_still_current(&updated, NOW_MS - 2_000, None));
        }

        let agy_text = if failed_first {
            format!("{text}\n{}", lines(&[agy_failed(4, T + 5, "Deadline exceeded")]))
        } else {
            text
        };
        let mut next = step(5, T + 10, "USER_INPUT", "USER_EXPLICIT");
        next["content"] = json!(typed);
        let updated = format!("{agy_text}\n{}", lines(std::slice::from_ref(&next)));
        prop_assert_eq!(antigravity_turn_failure(&updated), None);
        let progress = |tail: &str| {
            handoff_progress(vapor_proto::ProviderKind::Antigravity, tail, typed.trim(), T * 1000)
        };
        if !typed.trim().is_empty() {
            prop_assert_eq!(progress(&updated), HandoffProgress::PromptOnly);
        }
        // A handoff is never so long that the client shortens it.
        next["content"] = json!(format!("{typed}\n<truncated 9 bytes>\n"));
        next["truncated_fields"] = json!(["content"]);
        prop_assert_eq!(progress(&format!("{agy_text}\n{next}\n")), HandoffProgress::Advanced);
    }

    #[test]
    fn a_real_failure_survives_whatever_precedes_it(text in any_text()) {
        let row = api_error(5_000, "overloaded", Value::Null, json!(529));
        let failure = claude_turn_failure(&format!("{text}\n{row}\n")).unwrap();
        prop_assert_eq!(&failure.id, &claude_turn_failure(&lines(&[row])).unwrap().id);
        prop_assert_eq!(failure.kind, FailureKind::Transient);

        let row = failed(5_000, json!("server_overloaded"));
        let failure = codex_turn_failure(&format!("{text}\n{row}\n")).unwrap();
        prop_assert_eq!(&failure.id, &codex_turn_failure(&lines(&[row])).unwrap().id);

        let row = agy_failed(4, T + 5, "Deadline exceeded");
        let failure = antigravity_turn_failure(&format!("{text}\n{row}\n")).unwrap();
        prop_assert_eq!(&failure.id, &antigravity_turn_failure(&lines(&[row])).unwrap().id);
    }

    #[test]
    fn newer_antigravity_activity_or_quoted_errors_never_report_a_failure(
        index in 1u32..256,
        source in prop_oneof![Just("MODEL"), Just("USER_EXPLICIT")],
        kind in prop_oneof![
            Just("PLANNER_RESPONSE"),
            Just("SYSTEM_MESSAGE"),
            Just("GENERIC"),
            Just("USER_INPUT"),
            Just("UNKNOWN"),
        ],
    ) {
        let mut row = step(index, T + 10, kind, source);
        row["content"] = json!("usage limit");
        row["error"] = json!("quota exceeded");
        let failure = agy_failed(index - 1, T + 5, "quota exceeded");
        prop_assert_eq!(reported(&[failure, row.clone()]), None);
        row["type"] = json!("ERROR_MESSAGE");
        prop_assert_eq!(reported(&[row]), None);
    }

    #[test]
    fn the_policy_only_continues_an_untouched_timed_transient_failure(
        recent in prop_oneof![0u32..16, any::<u32>()],
        limit in prop::bool::weighted(0.1),
        // Everything else is placed around the failure: an hour before it to eight after.
        started in prop_oneof![Just(0u64), around()],
        attempts in prop::collection::vec(prop_oneof![9 => before(), 1 => around()], 0..16),
        typed in prop::option::of(prop_oneof![9 => before(), 1 => around()]),
        now_ms in prop_oneof![1 => around(), 9 => after()],
    ) {
        let mut failure = transient_failure(NOW_MS, recent);
        if limit {
            failure.kind = FailureKind::UsageLimit;
        }
        let at_ms = failure.at_ms;
        let policy = ContinuationPolicy::default();
        let decision = policy.decide(&failure, started, &attempts, typed, now_ms);
        if !limit {
            let mut lookup = failure.clone();
            lookup.kind = FailureKind::CodexRouting;
            let expected = if decision == Continue {
                ContinuationDecision::CheckNetwork
            } else {
                decision
            };
            prop_assert_eq!(policy.decide(&lookup, started, &attempts, typed, now_ms), expected);
        }
        match decision {
            ContinuationDecision::CheckNetwork => prop_assert!(false, "unexpected connection check"),
            Continue => {
                prop_assert!(!limit && at_ms > started && at_ms <= now_ms);
                prop_assert!(now_ms - at_ms >= FIRST_WAIT_MS && now_ms - at_ms < WINDOW_MS);
                prop_assert!(recent <= MOST_FAILURES);
                prop_assert!(typed.is_none_or(|typed| typed < at_ms));
                prop_assert!(attempts.iter().all(|attempt| *attempt < at_ms));
                prop_assert!(attempts.iter().filter(|a| now_ms - **a < WINDOW_MS).count() < 12);
            }
            WaitUntil(due) => {
                prop_assert!(!limit && due > now_ms);
                prop_assert!(due - at_ms >= FIRST_WAIT_MS && due - at_ms <= LONGEST_WAIT_MS);
                // Asked again when the wait is over, the answer is to continue.
                prop_assert_eq!(policy.decide(&failure, started, &attempts, typed, due), Continue);
            }
            LeaveToPerson(reason) => prop_assert!(!reason.is_empty()),
        }
    }
}

/// A time within the eight hours before the fixture failure.
fn before() -> impl Strategy<Value = u64> {
    (1u64..8 * 3_600_000).prop_map(|ago_ms| NOW_MS - ago_ms)
}

/// A time within a minute either side of the fixture failure.
fn around() -> impl Strategy<Value = u64> {
    (0u64..120_000).prop_map(|ms| NOW_MS - 60_000 + ms)
}

/// A time within the eight hours after the fixture failure.
fn after() -> impl Strategy<Value = u64> {
    (0u64..8 * 3_600_000).prop_map(|ms| NOW_MS + ms)
}

#[test]
fn a_new_answer_excludes_replayed_history_prompts_and_refusals() {
    use vapor_proto::ProviderKind::*;
    let said = |at| {
        json!({"type":"assistant", "timestamp":stamp(at),
        "message":{"content":[{"type":"text","text":"ok"}]}})
    };
    let mut failure = said(NOW_MS);
    failure["isApiErrorMessage"] = json!(true);
    let mut helper = said(NOW_MS);
    helper["isSidechain"] = json!(true);
    let before = lines(&[said(NOW_MS - 1), failure, helper]);
    assert_eq!(first_answer_ms(Claude, &before, NOW_MS), None);
    let after = before + &lines(&[said(NOW_MS + 1), said(NOW_MS + 2)]);
    assert_eq!(first_answer_ms(Claude, &after, NOW_MS), Some(NOW_MS + 1));
    let prompt = codex(0, json!({"type":"user_message","message":"go"}));
    let answer = codex(0, json!({"type":"agent_message","message":"ok"}));
    assert_eq!(first_answer_ms(Codex, &lines(&[prompt]), NOW_MS), None);
    assert_eq!(
        first_answer_ms(Codex, &lines(&[answer]), NOW_MS),
        Some(NOW_MS)
    );
    let response = json!({"created_at":stamp(NOW_MS), "source":"MODEL", "type":"PLANNER_RESPONSE","status":"DONE","content":"ok"});
    assert_eq!(
        first_answer_ms(Antigravity, &lines(&[response]), NOW_MS),
        Some(NOW_MS)
    );
}

/// Many a turn calls tools for an hour before its first words.
#[test]
fn a_tool_call_answers_but_a_late_result_of_the_cut_turn_does_not() {
    use vapor_proto::ProviderKind::*;
    let (late, called) = (stamp(NOW_MS), stamp(NOW_MS + 1));
    let item = |at: &str, kind: &str| json!({"type":"response_item", "timestamp":at, "payload":{"type":kind, "call_id":"c1"}});
    for (provider, result, call) in [
        (
            Claude,
            json!({"type":"user", "timestamp":late,
                "message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}),
            json!({"type":"assistant", "timestamp":called,
                "message":{"content":[{"type":"tool_use","id":"t2","name":"Bash","input":{}}]}}),
        ),
        (
            Codex,
            item(&late, "function_call_output"),
            item(&called, "function_call"),
        ),
        (
            Codex,
            item(&late, "custom_tool_call_output"),
            item(&called, "custom_tool_call"),
        ),
        (
            Antigravity,
            json!({"created_at":late, "source":"MODEL", "type":"GENERIC", "status":"DONE",
                "content":"ok"}),
            json!({"created_at":called, "source":"MODEL", "type":"PLANNER_RESPONSE",
                "status":"DONE", "tool_calls":[{"name":"edit"}]}),
        ),
    ] {
        let before = lines(&[result]);
        assert_eq!(first_answer_ms(provider, &before, NOW_MS), None);
        let after = before + &lines(&[call]);
        assert_eq!(first_answer_ms(provider, &after, NOW_MS), Some(NOW_MS + 1));
    }
}
