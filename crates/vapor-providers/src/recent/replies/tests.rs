// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] Only the text of completed main conversations.

use super::*;
use proptest::prelude::*;
use serde_json::json;

fn parse(kind: ProviderKind, rows: &[Value]) -> History {
    let mut bytes = Vec::new();
    for row in rows {
        serde_json::to_writer(&mut bytes, row).unwrap();
        bytes.push(b'\n');
    }
    let history = History::new(kind.as_str(), Path::new("fixture"));
    lines(history, kind, &bytes, 0).unwrap()
}

#[test]
fn claude_joins_one_message_and_separates_human_and_automated_requests() {
    let user = |text: &str| json!({"type":"user","message":{"role":"user","content":text}});
    let assistant = |text: &str, stop: Option<&str>| {
        json!({"type":"assistant",
        "message":{"id":"m","role":"assistant","content":text,"stop_reason":stop}})
    };
    let rows = [
        user("Test \u{1b}[31mred\u{1b}[0m"),
        assistant("Start", None),
        json!({"type":"user","isSidechain":true,"message":{"role":"user","content":"Worker"}}),
        assistant("End", Some("end_turn")),
        user("Vapor: status"),
        assistant("For the machine", Some("end_turn")),
        json!({"type":"user","origin":{"kind":"agent"},"message":{"role":"user","content":"Other"}}),
        assistant("For an agent", Some("end_turn")),
        user("Wait"),
        assistant("Progress", Some("tool_use")),
        user("Private"),
        json!({"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn",
            "content":[{"type":"text","text":"Secret","is_secret":true}]}}),
    ];
    let history = parse(ProviderKind::Claude, &rows);
    assert_eq!(history.rows.len(), 1);
    assert_eq!(history.rows[0].prompt, "Test red");
    assert_eq!(history.rows[0].answer, "Start\nEnd");
}

#[test]
fn codex_duplicate_formats_count_once_and_an_abort_discards_the_tentative_answer() {
    let event = |payload: Value| json!({"type":"event_msg","payload":payload});
    let ask = event(json!({"type":"user_message","message":"One"}));
    let answer = event(json!({"type":"agent_message","phase":"final_answer","message":"Two"}));
    let rows = [
        ask.clone(),
        event(json!({"type":"agent_message","phase":"commentary","message":"Looking"})),
        answer.clone(),
        json!({"type":"response_item","payload":{"role":"assistant","type":"message",
            "phase":"final_answer","content":[{"type":"output_text","text":"Two"}]}}),
        event(json!({"type":"task_complete","last_agent_message":"Two"})),
        ask.clone(),
        answer,
        event(json!({"type":"turn_aborted"})),
        ask,
        event(json!({"type":"agent_message","phase":"commentary","message":"Again"})),
    ];
    let history = parse(ProviderKind::Codex, &rows);
    assert_eq!(history.rows.len(), 1);
    assert_eq!(history.rows[0].answer, "Two");
}

#[test]
fn a_private_codex_copy_vetoes_the_turn_in_either_order_and_only_that_turn() {
    let event = |payload: Value| json!({"type":"event_msg","payload":payload});
    let start = event(json!({"type":"task_started","turn_id":"a"}));
    let public = event(json!({"type":"user_message","message":"Question"}));
    let private = json!({"type":"input_text","text":"Question","is_secret":true});
    for hidden in [
        json!({"type":"response_item","payload":{"role":"user","type":"message","content":[private]}}),
        event(json!({"type":"item_completed","item":{"type":"UserMessage","content":[private]}})),
        event(json!({"type":"user_message","message":"Question","isSecret":true})),
    ] {
        for (first, second) in [(&hidden, &public), (&public, &hidden)] {
            for replay in [
                None,
                Some(event(json!({"type":"turn_started","turn_id":"a"}))),
                Some(event(json!({"type":"error","turn_id":"a"}))),
            ] {
                let mut rows = vec![start.clone(), first.clone(), second.clone()];
                if let Some(marker) = replay {
                    rows.push(marker);
                    rows.push(public.clone());
                }
                rows.extend([
                    event(json!({"type":"task_complete","turn_id":"a","last_agent_message":"Hidden"})),
                    event(json!({"type":"task_started","turn_id":"b"})),
                    public.clone(),
                    event(json!({"type":"task_complete","turn_id":"b","last_agent_message":"Visible"})),
                ]);
                let history = parse(ProviderKind::Codex, &rows);
                assert_eq!(history.rows.len(), 1);
                assert_eq!(history.rows[0].answer, "Visible");
            }
        }
    }
}

#[test]
fn a_partial_codex_turn_cannot_publish_an_echo_after_the_privacy_marker_was_cut() {
    let lines_after_cut = [
        json!({"type":"event_msg","payload":{"type":"user_message","message":"Echo"}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Hidden"}}),
        json!({"type":"event_msg","payload":{"type":"user_message","message":"Question"}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Visible"}}),
    ];
    for offset in [0, 8] {
        let kind = ProviderKind::Codex;
        let mut bytes = b"damaged\n".to_vec();
        for row in &lines_after_cut {
            serde_json::to_writer(&mut bytes, row).unwrap();
            bytes.push(b'\n');
        }
        let history = lines(
            History::new(kind.as_str(), Path::new("fixture")),
            kind,
            &bytes,
            offset,
        )
        .unwrap();
        assert!(history.partial);
        assert_eq!(history.rows.len(), 1);
        assert_eq!(history.rows[0].answer, "Visible");
    }
}

#[test]
fn claude_queued_and_flat_messages_check_each_text_part() {
    let private = json!([{"type":"text","text":"Hidden","isSecret":true}]);
    let user = json!({"type":"user","message":{"role":"user","content":"Question"}});
    let answer = json!({"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn","content":"Answer"}});
    let rows = [
        json!({"type":"attachment","attachment":{"type":"queued_command","commandMode":"prompt","prompt":private}}),
        answer.clone(),
        json!({"type":"user","content":private}),
        answer,
        user,
        json!({"type":"assistant","stop_reason":"end_turn","content":private}),
    ];
    assert!(parse(ProviderKind::Claude, &rows).rows.is_empty());
}

#[test]
fn a_replayed_claude_uuid_or_antigravity_step_cannot_restore_private_text() {
    for (kind, user, answer) in [
        (
            ProviderKind::Claude,
            json!({"type":"user","uuid":"a","message":{"role":"user","content":"Ask"}}),
            json!({"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn","content":"Done"}}),
        ),
        (
            ProviderKind::Antigravity,
            json!({"type":"USER_INPUT","step_index":1,"source":"USER","status":"DONE","content":"Ask"}),
            json!({"type":"PLANNER_RESPONSE","step_index":2,"source":"MODEL","status":"DONE","content":"Done"}),
        ),
    ] {
        let mut hidden = user.clone();
        hidden["is_secret"] = true.into();
        for (first, second) in [(&hidden, &user), (&user, &hidden)] {
            assert!(
                parse(kind, &[first.clone(), second.clone(), answer.clone()])
                    .rows
                    .is_empty()
            );
        }
        let mut private = answer.clone();
        private["is_secret"] = true.into();
        assert!(
            parse(kind, &[user.clone(), private, answer.clone()])
                .rows
                .is_empty()
        );
        let mut next = user.clone();
        next["uuid"] = "b".into();
        next["step_index"] = 3.into();
        assert_eq!(parse(kind, &[hidden, next, answer]).rows.len(), 1);
    }
}

#[test]
fn antigravity_keeps_finished_model_steps_without_tools() {
    let ask = json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE",
        "content":"<USER_REQUEST>Build</USER_REQUEST> settings"});
    let done = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":"Built",
        "created_at":"2026-10-15T20:30:12.250Z"});
    let mut tool = done.clone();
    tool["tool_calls"] = json!([{"name":"exec"}]);
    let mut cut = done.clone();
    cut["truncated_fields"] = json!(["content"]);
    let history = parse(
        ProviderKind::Antigravity,
        &[ask.clone(), tool, ask.clone(), done, ask, cut],
    );
    assert_eq!(history.rows.len(), 1);
    assert_eq!(history.rows[0].prompt, "Build");
    assert_eq!(history.rows[0].at_ms % 1000, 250);
}

#[test]
fn file_boundaries_and_damage_never_join_unrelated_text() {
    let ask = b"{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"Ask\"}}\n";
    let answer = b"{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":\"Said\",\"stop_reason\":\"end_turn\"}}\n";
    let parse = |bytes: &[u8], offset| {
        lines(
            History::new("claude", Path::new("fixture")),
            ProviderKind::Claude,
            bytes,
            offset,
        )
    };
    let broken = [ask.as_slice(), b"broken\n", answer].concat();
    let history = parse(&broken, 0).unwrap();
    assert!(history.partial && history.rows.is_empty());
    let interrupted = [ask.as_slice(), &answer[..answer.len() - 1]].concat();
    let history = parse(&interrupted, 0).unwrap();
    assert!(history.partial && history.rows.is_empty());
    let copied = [b"{\"forkedFrom\":{}}\n".as_slice(), ask, answer].concat();
    assert!(parse(&copied, 0).is_none());
    let mut full = Vec::new();
    for _ in 0..DEPTH + 1 {
        full.extend(ask);
        full.extend(answer);
    }
    let history = parse(&full, 0).unwrap();
    assert!(history.partial);
    assert_eq!(history.rows.len(), DEPTH);
    let from = ask.len() + answer.len() - 1;
    let later = parse(&full[from..], from as u64).unwrap();
    assert_eq!(later.rows.len(), history.rows.len());
    assert!(
        later
            .rows
            .iter()
            .zip(&history.rows)
            .all(|(a, b)| a.id == b.id)
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]
    #[test]
    fn malformed_bytes_are_bounded_and_never_return_terminal_controls(bytes in prop::collection::vec(any::<u8>(),0..2048)) {
        for kind in [ProviderKind::Claude,ProviderKind::Codex,ProviderKind::Antigravity] {
            if let Some(history)=lines(History::new(kind.as_str(),Path::new("fixture")),kind,&bytes,0) {
                prop_assert!(history.rows.len() <= DEPTH);
                for reply in &history.rows {
                    prop_assert!(!reply.answer.contains('\x1b'));
                    prop_assert!(!reply.prompt.contains('\x1b'));
                }
            }
        }
    }
}

#[test]
fn a_peer_manager_schedule_or_incomplete_codex_turn_does_not_make_a_reply() {
    let ready = json!({"type":"assistant","message":{"role":"assistant","content":"Agent","stop_reason":"end_turn"}});
    let mut rows = Vec::new();
    for text in [
        "Vapor: [from manager] Next",
        "/btw Vapor: [from worker] Done",
        "<agent-message>Update</agent-message>",
        "<teammate-message>Update</teammate-message>",
        "<cross-session-message>News</cross-session-message>",
        "You are w1, a worker of the Vapor mission \"Parser\". Do the work below and nothing else.\n\nYour work:\n\nRun tests.",
    ] {
        rows.push(json!({"type":"user","message":{"role":"user","content":text}}));
        rows.push(ready.clone());
    }
    for origin in [
        json!({"origin":{"kind":"peer"}}),
        json!({"scheduledTaskId":"id"}),
    ] {
        let mut row = origin;
        row["type"] = "user".into();
        row["message"] = json!({"role":"user","content":"Run"});
        rows.push(row);
        rows.push(ready.clone());
    }
    assert!(parse(ProviderKind::Claude, &rows).rows.is_empty());
    let event = |payload: Value| json!({"type":"event_msg","payload":payload});
    let ask = event(json!({"type":"user_message","message":"Check"}));
    let answer = event(json!({"type":"agent_message","phase":"final_answer","message":"Checked"}));
    let rows = [
        event(json!({"type":"user_message","message":"<subagent_notification>words"})),
        answer.clone(),
        event(json!({"type":"task_started","turn_id":"a"})),
        ask.clone(),
        answer.clone(),
        event(json!({"type":"task_complete","turn_id":"b","last_agent_message":"Something else"})),
        event(json!({"type":"task_started","turn_id":"c"})),
        ask.clone(),
        answer,
        event(json!({"type":"turn_failed"})),
        ask,
        event(json!({"type":"agent_message","message":"Unconfirmed"})),
    ];
    assert!(parse(ProviderKind::Codex, &rows).rows.is_empty());
}

#[test]
fn a_long_file_skips_old_rows_without_changing_the_latest_key() {
    use std::io::Write;
    let root = tempfile::tempdir().unwrap();
    let login = crate::import::signed_in(
        ProviderKind::Claude,
        Some(root.path()),
        "sam@example.org",
        None,
    );
    let id = "01a29d31-8d00-7000-8000-000000000001";
    let folder = root.path().join("projects/-work-app");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join(format!("{id}.jsonl"));
    let mut file = std::fs::File::create(&path).unwrap();
    writeln!(file, "{{}}").unwrap();
    file.set_len(WINDOW * 8).unwrap();
    file.seek(SeekFrom::End(0)).unwrap();
    writeln!(file).unwrap();
    file.write_all(b"{}\n".repeat(LINES + 1).as_slice())
        .unwrap();
    let turn = |file: &mut std::fs::File, answer: &str| {
        writeln!(
            file,
            "{}",
            json!({"type":"user","message":{"role":"user","content":"Asked"}})
        )
        .unwrap();
        writeln!(file,"{}",json!({"type":"assistant","message":{"role":"assistant","content":answer,"stop_reason":"end_turn"}})).unwrap();
    };
    turn(&mut file, "Latest");
    let load = || read(&mut reader(), &login, root.path(), "/work/app", id).unwrap();
    let first = load();
    assert!(first.partial);
    assert_eq!(first.rows.len(), 1);
    turn(&mut file, "Appended");
    let next = load();
    assert!(next.partial);
    assert_eq!(next.rows.len(), 2);
    assert_eq!(next.rows[0].id, first.rows[0].id);
}

#[test]
fn codex_replies_follow_the_selected_branch_without_reviving_rolled_back_answers() {
    let root = tempfile::tempdir().unwrap();
    let login = crate::import::signed_in(
        ProviderKind::Codex,
        Some(root.path()),
        "sam@example.org",
        None,
    );
    let id = "01a29d31-8d00-7000-8000-000000000001";
    let own = "01a29d31-8d00-7000-8000-000000000002";
    let folder = root.path().join("sessions/2026/12/22");
    std::fs::create_dir_all(&folder).unwrap();
    let original = folder.join(format!("rollout-2026-12-22T10-00-00-{id}.jsonl"));
    let branch = folder.join(format!("rollout-2026-12-22T11-00-00-{id}_{own}.jsonl"));
    let write = |path: &Path, meta: Value, answer: &str| {
        let mut rows = String::new();
        for row in [
            json!({"type":"session_meta","payload":meta}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"b"}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"Check"}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"b","last_agent_message":answer}}),
        ] {
            rows.push_str(&row.to_string());
            rows.push('\n');
        }
        std::fs::write(path, rows).unwrap();
    };
    let load = || read(&mut reader(), &login, root.path(), "/work/app", id);
    write(&original, json!({"id":id}), "Rolled back");
    let old = load().unwrap();
    assert_eq!(old.rows[0].answer, "Rolled back");
    let meta = json!({"id":id,"history_base":{"thread_id":id,"end_byte_offset":0}});
    write(&branch, meta.clone(), "Replacement");
    write(&original, json!({"id":id}), "Rolled back");
    let current = load().unwrap();
    assert_eq!(current.rows.len(), 1);
    assert_eq!(current.rows[0].answer, "Replacement");
    assert_ne!(current.rows[0].id, old.rows[0].id);
    assert!(current.partial);
    let later = root.path().join("sessions/2027/01/02");
    std::fs::create_dir_all(&later).unwrap();
    let next = later.join(format!(
        "rollout-2027-01-02T10-00-00-{id}_01a29d31-8d00-7000-8000-000000000003.jsonl"
    ));
    write(
        &next,
        json!({"id":id,"history_base":{"thread_id":own,"end_byte_offset":512}}),
        "Later",
    );
    assert_eq!(load().unwrap().rows[0].answer, "Later");
    // A copy in a shallower directory is a candidate for resume too.
    for level in ["sessions", "sessions/2027", "sessions/2027/01"] {
        let moved = root.path().join(level).join(next.file_name().unwrap());
        std::fs::rename(&next, &moved).unwrap();
        assert_eq!(load().unwrap().rows[0].answer, "Later");
        std::fs::write(&next, std::fs::read(&moved).unwrap()).unwrap();
        assert!(load().is_none());
        std::fs::remove_file(moved).unwrap();
    }
    write(&next, json!({"id":id}), "Unlinked");
    assert!(load().is_none());
    std::fs::remove_file(next).unwrap();
    std::fs::remove_file(&original).unwrap();
    let alone = load().unwrap();
    assert!(alone.partial);
    assert_eq!(alone.rows[0].id, current.rows[0].id);
    let duplicate = folder.join(format!("rollout-2026-12-22T12-00-00-{id}_{own}.jsonl"));
    write(&duplicate, meta, "Ambiguous");
    assert!(load().is_none());
    std::fs::remove_file(duplicate).unwrap();
    write(
        &branch,
        json!({"id":own,"history_base":{"thread_id":id,"end_byte_offset":0}}),
        "Other conversation",
    );
    assert!(load().is_none());
}

#[test]
fn missing_codex_profiles_leave_room_for_other_sources() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("sessions/2026/12/22");
    std::fs::create_dir_all(&folder).unwrap();
    let id = "01a29d31-8d00-7000-8000-000000000001";
    let file = folder.join(format!("rollout-2026-12-22T10-00-00-{id}.jsonl"));
    std::fs::write(&file, "").unwrap();
    let mut files = reader();
    for index in 0..8 {
        let missing = root.path().join(format!("login-{index}"));
        std::fs::create_dir(&missing).unwrap();
        assert!(files.selected(&missing, id).is_none());
    }
    assert_eq!(files.selected(root.path(), id), Some((file, false)));
}

#[test]
fn an_old_codex_lookup_cannot_exhaust_a_newer_one() {
    let root = tempfile::tempdir().unwrap();
    let login = crate::import::signed_in(
        ProviderKind::Codex,
        Some(root.path()),
        "sam@example.org",
        None,
    );
    let old = "01a29d31-8d00-7000-8000-000000000001";
    let recent = "01a3e9c9-9800-7000-8000-000000000002";
    for month in [1, 2] {
        for day in 1..=28 {
            std::fs::create_dir_all(
                root.path()
                    .join(format!("sessions/2027/{month:02}/{day:02}")),
            )
            .unwrap();
        }
    }
    for (date, id) in [("2026-12-22", old), ("2027-02-25", recent)] {
        let folder = root.path().join("sessions").join(date.replace('-', "/"));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join(format!("rollout-{date}T10-00-00-{id}.jsonl"));
        let request = json!({"type":"event_msg","payload":{"type":"user_message","message":"Ask"}});
        let answer = json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Legacy"}});
        std::fs::write(path, format!("{request}\n{answer}\n")).unwrap();
    }
    let mut files = reader();
    assert!(read(&mut files, &login, root.path(), "/work/app", old).is_none());
    let result = read(&mut files, &login, root.path(), "/work/app", recent).unwrap();
    assert_eq!(result.rows[0].answer, "Legacy");
    assert!(!result.partial);
}

#[test]
fn a_replayed_grok_request_cannot_spend_one_receipt_twice() {
    use vapor_test_support::grok::{self, ASK, answer, request};
    let root = tempfile::tempdir().unwrap();
    let id = "018f4b70-45aa-7000-8000-000000000001";
    let path = grok::snapshot(
        root.path(),
        Path::new("/workspace"),
        id,
        1798814672281,
        &[
            request("Question"),
            answer("First"),
            request("Question"),
            answer("Final"),
        ],
    );
    grok::finish(&path, id, ASK, 1, 10);
    let mut history = History::new("grok", &path);
    crate::grok::replies(&path, &mut history).unwrap();
    assert_eq!(history.rows.len(), 1);
    assert_eq!(history.rows[0].answer, "Final");
    grok::finish(&path, id, &format!("unfinished:{ASK}"), 1, 10);
    let mut history = History::new("grok", &path);
    crate::grok::replies(&path, &mut history).unwrap();
    assert!(history.rows.is_empty());
    let next = tempfile::tempdir().unwrap();
    let path = grok::snapshot(
        next.path(),
        Path::new("/workspace"),
        id,
        1798814672281,
        &[request("Question"), answer("First"), request("Question")],
    );
    grok::finish(&path, id, ASK, 1, 10);
    let mut history = History::new("grok", &path);
    crate::grok::replies(&path, &mut history).unwrap();
    assert!(history.rows.is_empty() && history.partial);
}

#[test]
fn grok_keeps_a_withheld_request_private_across_replayed_receipts() {
    use vapor_test_support::grok::{self, ASK, answer, request};
    let mut private = request("Question");
    private["content"][0]["is_secret"] = true.into();
    for (first, second) in [
        (private.clone(), request("Question")),
        (request("Question"), private),
    ] {
        let root = tempfile::tempdir().unwrap();
        let id = "018f4b70-45aa-7000-8000-000000000001";
        let path = grok::snapshot(
            root.path(),
            Path::new("/workspace"),
            id,
            1798814672281,
            &[first, answer("First"), second, answer("Last")],
        );
        grok::finish(&path, id, ASK, 1, 10);
        let mut history = History::new("grok", &path);
        crate::grok::replies(&path, &mut history).unwrap();
        assert!(history.rows.is_empty());
    }
}

#[test]
fn grok_does_not_publish_a_withheld_part_even_when_the_meter_confirms_it() {
    use vapor_test_support::grok::{self, ASK, answer, request};
    let root = tempfile::tempdir().unwrap();
    let login = crate::import::signed_in(
        ProviderKind::Grok,
        Some(root.path()),
        "sam@example.org",
        Some(&"a".repeat(64)),
    );
    let id = "018f4b70-45aa-7000-8000-000000000001";
    let mut private = answer("Hidden");
    private["content"][0]["is_secret"] = true.into();
    let path = grok::snapshot(
        root.path(),
        Path::new("/workspace"),
        id,
        1798814672281,
        &[request("Question"), private],
    );
    grok::finish(&path, id, ASK, 1, 10);
    let history = read(&mut reader(), &login, root.path(), "/workspace", id).unwrap();
    assert!(history.rows.is_empty());
}
