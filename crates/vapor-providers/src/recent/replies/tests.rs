// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] Only the text of completed main conversations.

use super::*;
use proptest::prelude::*;
use serde_json::json;

/// Exercise the same reader when the compact transcript contains the full text.
fn lines(history: History, kind: ProviderKind, bytes: &[u8], start: u64) -> Option<History> {
    if kind == ProviderKind::Antigravity {
        let one = Suffix {
            start,
            data: bytes.to_vec(),
        };
        antigravity::read(history, &one, &one)
    } else {
        super::lines(history, kind, bytes, start)
    }
}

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
        event(json!({"type":"item_started","item":{"type":"UserMessage","content":[private]}})),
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
fn a_codex_replay_cannot_restore_a_private_or_failed_turn_or_reset_a_read_mark() {
    let event = |payload: Value| json!({"type":"event_msg","payload":payload});
    let begin = event(json!({"type":"task_started","turn_id":"a"}));
    let ask = event(json!({"type":"user_message","message":"Build."}));
    let answer = event(json!({"type":"task_complete","turn_id":"a","last_agent_message":"Built."}));
    let turn = [begin.clone(), ask.clone(), answer.clone()];
    let once = parse(ProviderKind::Codex, &turn);
    assert_eq!(once.rows.len(), 1);
    let twice = parse(ProviderKind::Codex, &[turn.as_slice(), &turn].concat());
    assert_eq!(twice.rows.len(), 1);
    assert_eq!(twice.rows[0].id, once.rows[0].id);
    for marker in [
        event(json!({"type":"user_message","message":"Build.","is_secret":true})),
        event(json!({"type":"error","turn_id":"a"})),
    ] {
        let hidden = [begin.clone(), ask.clone(), marker, answer.clone()];
        for rows in [
            [hidden.as_slice(), &turn].concat(),
            [turn.as_slice(), &hidden].concat(),
        ] {
            assert!(parse(ProviderKind::Codex, &rows).rows.is_empty());
        }
    }
}

#[test]
fn a_codex_context_refresh_or_form_answer_keeps_the_persons_request() {
    let event = |payload: Value| json!({"type":"event_msg","payload":payload});
    for text in [
        "# AGENTS.md instructions for /work",
        "<send_user_message_question_reply>Choice</send_user_message_question_reply>",
    ] {
        for update in [
            event(json!({"type":"user_message","message":text})),
            event(
                json!({"type":"item_completed","item":{"type":"UserMessage","content":[{"type":"text","text":text}]}}),
            ),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}}),
        ] {
            let rows = [
                event(json!({"type":"task_started","turn_id":"a"})),
                event(json!({"type":"user_message","message":"Build."})),
                update,
                event(json!({"type":"task_complete","turn_id":"a","last_agent_message":"Built."})),
            ];
            let history = parse(ProviderKind::Codex, &rows);
            assert_eq!(history.rows.len(), 1);
            assert_eq!(history.rows[0].prompt, "Build.");
        }
    }
}

#[test]
fn a_mixed_form_or_a_missing_user_message_never_inherits_an_earlier_request() {
    let event = |payload: Value| json!({"type":"event_msg","payload":payload});
    let mixed = json!({"type":"UserMessage","content":[
        {"type":"text","text":"Also"},
        {"type":"text","text":"<send_user_message_question_reply>Form</send_user_message_question_reply>"}
    ]});
    for update in [
        event(json!({"type":"item_completed","item":mixed})),
        event(json!({"type":"item_started","item":mixed})),
        event(json!({"type":"user_message"})),
        event(json!({"type":"item_completed","item":{"type":"UserMessage","content":[]}})),
    ] {
        let rows = [
            event(json!({"type":"task_started","turn_id":"a"})),
            event(json!({"type":"user_message","message":"First"})),
            update,
            event(json!({"type":"task_complete","turn_id":"a","last_agent_message":"Answer"})),
        ];
        assert!(parse(ProviderKind::Codex, &rows).rows.is_empty());
    }
}

#[test]
fn a_private_codex_answer_start_vetoes_a_public_echo_of_the_answer() {
    let event = |payload: Value| json!({"type":"event_msg","payload":payload});
    let echo = event(json!({"type":"agent_message","phase":"final_answer","message":"Hidden"}));
    let hidden =
        event(json!({"type":"item_started","item":{"type":"AgentMessage","isSecret":true}}));
    for (a, b) in [(&hidden, &echo), (&echo, &hidden)] {
        let rows = [
            event(json!({"type":"task_started","turn_id":"a"})),
            event(json!({"type":"user_message","message":"Question"})),
            a.clone(),
            b.clone(),
            event(json!({"type":"task_complete","turn_id":"a","last_agent_message":"Hidden"})),
        ];
        assert!(parse(ProviderKind::Codex, &rows).rows.is_empty());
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
fn damaged_rows_cannot_restore_a_withheld_codex_or_claude_request() {
    let event = |payload: Value| json!({"type":"event_msg","payload":payload});
    let codex = |id: &str| {
        [
            event(json!({"type":"turn_started","turn_id":id})),
            event(json!({"type":"user_message","message":"Build"})),
            event(json!({"type":"task_complete","turn_id":id,"last_agent_message":id})),
        ]
    };
    let claude = |id: &str| {
        [
            json!({"type":"user","uuid":id,"message":{"role":"user","content":"Build"}}),
            json!({"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn","content":id}}),
        ]
    };
    let encode = |rows: &[Value]| {
        rows.iter()
            .map(|row| format!("{row}\n"))
            .collect::<String>()
    };
    for (kind, hidden, public, other) in [
        (
            ProviderKind::Codex,
            encode(&[
                event(json!({"type":"task_started","turn_id":"a"})),
                event(json!({"type":"user_message","message":"Build","is_secret":true})),
            ]),
            encode(&codex("a")),
            encode(&codex("b")),
        ),
        (
            ProviderKind::Claude,
            encode(&[
                json!({"type":"user","uuid":"a","is_secret":true,"message":{"role":"user","content":"Build"}}),
            ]),
            encode(&claude("a")),
            encode(&claude("b")),
        ),
    ] {
        for data in [
            format!("{hidden}broken\n{public}{other}"),
            format!("{public}{other}{hidden}broken\n"),
        ] {
            let history = lines(
                History::new(kind.as_str(), Path::new("fixture")),
                kind,
                data.as_bytes(),
                0,
            )
            .unwrap();
            assert!(history.partial);
            assert_eq!(history.rows.len(), 1, "{kind:?}");
            assert_eq!(history.rows[0].answer, "b");
        }
    }
}

#[test]
fn a_mismatched_codex_private_event_vetoes_its_own_replay() {
    let event = |payload: Value| json!({"type":"event_msg","payload":payload});
    let turn = |id: &str| {
        [
            event(json!({"type":"task_started","turn_id":id})),
            event(json!({"type":"user_message","message":"Build"})),
            event(json!({"type":"task_complete","turn_id":id,"last_agent_message":id})),
        ]
    };
    let mismatch = [
        event(json!({"type":"task_started","turn_id":"other"})),
        event(json!({"type":"user_message","turn_id":"a","message":"Build","is_secret":true})),
    ];
    for rows in [
        [mismatch.as_slice(), &turn("a"), &turn("b")].concat(),
        [turn("a").as_slice(), &mismatch, &turn("b")].concat(),
    ] {
        let history = parse(ProviderKind::Codex, &rows);
        assert!(history.partial);
        assert_eq!(history.rows.len(), 1);
        assert_eq!(history.rows[0].answer, "b");
    }
}

#[test]
fn flat_claude_messages_require_a_final_stop_reason_when_present() {
    for reason in [json!("tool_use"), Value::Null, json!("end_turn")] {
        let rows = [
            json!({"type":"user","uuid":"question","content":"Check"}),
            json!({"type":"assistant","uuid":"answer","content":"Result","stop_reason":reason}),
        ];
        let history = parse(ProviderKind::Claude, &rows);
        assert_eq!(
            history.rows.len(),
            usize::from(reason == "end_turn"),
            "{reason}"
        );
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
        let mut answer = answer;
        answer["step_index"] = 4.into();
        assert_eq!(parse(kind, &[hidden, next, answer]).rows.len(), 1);
    }
}

#[test]
fn antigravity_an_earlier_step_cannot_answer_a_later_request() {
    let hidden = json!({"type":"USER_INPUT","source":"USER","status":"DONE","step_index":1,
        "content":"Hidden","is_secret":true});
    let visible = json!({"type":"USER_INPUT","source":"USER","status":"DONE","step_index":3,
        "content":"Visible"});
    let response = |index, content: &str| {
        json!({"type":"PLANNER_RESPONSE","source":"MODEL",
        "status":"DONE","step_index":index,"content":content})
    };
    let good = response(4, "Public answer");
    // The window can start on an old answer. A replay after the next
    // request must not claim it even if its step number fits.
    let orphan = response(4, "Earlier branch");
    let history = parse(
        ProviderKind::Antigravity,
        &[orphan.clone(), visible.clone(), orphan],
    );
    assert!(history.rows.is_empty() && history.partial);
    for index in [2, 3] {
        for dated in [false, true] {
            let mut stale = response(index, "Private answer");
            if dated {
                stale["created_at"] = "2026-12-13T01:00:09Z".into();
            }
            let history = parse(
                ProviderKind::Antigravity,
                &[hidden.clone(), visible.clone(), stale.clone()],
            );
            assert!(history.rows.is_empty(), "step {index}, dated {dated}");
            assert!(history.partial);
            for (a, b) in [(&good, &stale), (&stale, &good)] {
                let history = parse(
                    ProviderKind::Antigravity,
                    &[hidden.clone(), visible.clone(), a.clone(), b.clone()],
                );
                assert!(history.partial);
                assert_eq!(history.rows.len(), 1, "step {index}, dated {dated}");
                assert_eq!(history.rows[0].prompt, "Visible");
                assert_eq!(history.rows[0].answer, "Public answer");
            }
        }
    }
}

#[test]
fn antigravity_cannot_match_an_indexed_step_to_an_unindexed_one() {
    let hidden = json!({"type":"USER_INPUT","source":"USER","status":"DONE","step_index":1,
        "content":"Hidden","is_secret":true});
    let visible = json!({"type":"USER_INPUT","source":"USER","status":"DONE","step_index":3,
        "content":"Visible"});
    let stale = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","step_index":2,
        "content":"Private answer"});
    for missing in [1, 2] {
        let mut rows = [hidden.clone(), visible.clone(), stale.clone()];
        rows[missing].as_object_mut().unwrap().remove("step_index");
        let history = parse(ProviderKind::Antigravity, &rows);
        assert!(history.rows.is_empty(), "missing index on row {missing}");
        assert!(history.partial);
    }
}

#[test]
fn antigravity_a_dated_orphan_cannot_reappear_after_a_request() {
    let orphan = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
        "step_index":4, "content":"Earlier branch", "created_at":"2026-12-13T01:00:04Z"});
    let request = json!({"type":"USER_INPUT","source":"USER","status":"DONE",
        "step_index":3, "content":"Visible","created_at":"2026-12-13T01:00:03Z"});
    let answer = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
        "step_index":5, "content":"Keep this answer","created_at":"2026-12-13T01:00:03.900Z"});
    for prior in [None, Some("bad clock"), Some("2026-12-13T01:00:04Z")] {
        let mut first = orphan.clone();
        first["created_at"] = prior.into();
        for stamp in ["2026-12-13T01:00:04Z", "2026-12-13T01:00:04.250Z"] {
            let mut replay = orphan.clone();
            replay["created_at"] = stamp.into();
            for keep in [false, true] {
                let mut rows = vec![first.clone(), request.clone()];
                if keep {
                    rows.push(answer.clone());
                }
                rows.push(replay.clone());
                let history = parse(ProviderKind::Antigravity, &rows);
                assert_eq!(history.rows.len(), usize::from(keep), "{prior:?} {stamp}");
                if keep {
                    assert_eq!(history.rows[0].answer, "Keep this answer");
                }
                assert!(history.partial);
            }
        }
    }
}

#[test]
fn antigravity_a_missing_clock_stays_unknown_through_multiple_copies() {
    let old = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
        "step_index":4, "content":"Earlier branch"});
    let request = json!({"type":"USER_INPUT","source":"USER","status":"DONE",
        "step_index":3,"content":"Visible","created_at":"2026-12-13T01:00:03Z"});
    let mut rows = vec![old.clone(), request];
    for time in ["2026-12-13T01:00:04Z", "2026-12-13T01:00:05Z"] {
        let mut copy = old.clone();
        copy["created_at"] = time.into();
        rows.push(copy);
    }
    assert!(parse(ProviderKind::Antigravity, &rows).rows.is_empty());
}

#[test]
fn antigravity_a_replay_uses_the_words_the_reader_sees() {
    let orphan = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
        "step_index":4, "content":"Earlier branch"});
    let request = json!({"type":"USER_INPUT","source":"USER","status":"DONE",
        "step_index":3, "content":"Visible"});
    for text in [
        "Earlier branch\n",
        "   Earlier branch  ",
        "\x1b[1mEarlier branch\x1b[0m",
    ] {
        let mut copy = orphan.clone();
        copy["content"] = text.into();
        let rows = [orphan.clone(), request.clone(), copy];
        assert!(
            parse(ProviderKind::Antigravity, &rows).rows.is_empty(),
            "{text:?}"
        );
    }
}

#[test]
fn antigravity_distinct_exchanges_can_repeat_the_same_answer() {
    let rows = [
        json!({"type":"USER_INPUT","source":"USER","status":"DONE","step_index":1,
            "created_at":"2026-12-13T01:00:01Z","content":"First"}),
        json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","step_index":4,
            "created_at":"2026-12-13T01:00:02Z","content":"Done"}),
        json!({"type":"USER_INPUT","source":"USER","status":"DONE","step_index":3,
            "created_at":"2026-12-13T01:00:03Z","content":"New question"}),
        json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","step_index":4,
            "created_at":"2026-12-13T01:00:04Z","content":"Done"}),
    ];
    let history = parse(ProviderKind::Antigravity, &rows);
    assert_eq!(history.rows.len(), 1);
    assert_eq!(history.rows[0].prompt, "New question");
    assert_eq!(history.rows[0].answer, "Done");
    let mut tied = rows;
    tied[3]["created_at"] = "2026-12-13T01:00:03.300Z".into();
    assert!(parse(ProviderKind::Antigravity, &tied).rows.is_empty());
}

#[test]
fn antigravity_rejects_stale_answers_even_without_step_numbers() {
    let hidden = json!({"type":"USER_INPUT","source":"USER","status":"DONE",
        "content":"Private","is_secret":true, "created_at":"2026-12-13T01:00:01Z"});
    let old = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
        "content":"Private answer","created_at":"2026-12-13T01:00:02Z"});
    let visible = json!({"type":"USER_INPUT","source":"USER","status":"DONE",
        "content":"Visible","created_at":"2026-12-13T01:00:03Z"});
    let good = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
        "content":"Public answer","created_at":"2026-12-13T01:00:04Z"});
    for keep in [false, true] {
        for seen in [false, true] {
            let mut rows = vec![hidden.clone()];
            if seen {
                rows.push(old.clone());
            }
            rows.push(visible.clone());
            if keep {
                rows.push(good.clone());
            }
            rows.push(old.clone());
            for omit in [false, true] {
                if omit {
                    if !seen {
                        continue;
                    }
                    for row in &mut rows {
                        row.as_object_mut().unwrap().remove("created_at");
                    }
                }
                let history = parse(ProviderKind::Antigravity, &rows);
                assert_eq!(history.rows.len(), usize::from(keep), "{seen} {omit}");
                if keep {
                    assert_eq!(history.rows[0].prompt, "Visible");
                    assert_eq!(history.rows[0].answer, "Public answer");
                }
                assert!(history.partial);
            }
        }
    }
    let mut repeated = old.clone();
    repeated["created_at"] = good["created_at"].clone();
    let history = parse(ProviderKind::Antigravity, &[hidden, old, visible, repeated]);
    assert_eq!(history.rows.len(), 1);
    assert_eq!(history.rows[0].prompt, "Visible");
    assert!(!history.partial);
}

#[test]
fn antigravity_honors_late_privacy_markers_on_unnumbered_steps() {
    let ask = json!({"type":"USER_INPUT","source":"USER","status":"DONE","content":"One"});
    let done =
        json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":"First"});
    let next = json!({"type":"USER_INPUT","source":"USER","status":"DONE","content":"Two"});
    let keep =
        json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":"Second"});
    for row in [&ask, &done] {
        let mut secret = row.clone();
        secret["is_secret"] = true.into();
        for prior in [true, false] {
            let mut rows = vec![ask.clone(), done.clone(), next.clone(), keep.clone()];
            rows.insert(if prior { 0 } else { rows.len() }, secret.clone());
            let history = parse(ProviderKind::Antigravity, &rows);
            assert_eq!(history.rows.len(), 1, "{prior} {row}");
            assert_eq!(history.rows[0].answer, "Second");
        }
    }
}

#[test]
fn antigravity_legacy_headers_do_not_reopen_a_superseded_request() {
    let mut rows = antigravity_rewind();
    rows[5] = rows[0].clone();
    let mut rows = rows.to_vec();
    rows.push(
        json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
        "created_at":"2026-12-13T01:00:07Z","content":"Unassigned"}),
    );
    for row in &mut rows {
        row.as_object_mut().unwrap().remove("step_index");
    }
    let history = parse(ProviderKind::Antigravity, &rows);
    assert!(history.partial);
    assert_eq!(history.rows.len(), 2);
    assert!(history.rows.iter().all(|r| r.answer != "Unassigned"));
    // Repeating a stale header twice must not look like a tool retry.
    for row in &mut rows {
        row.as_object_mut().unwrap().remove("created_at");
    }
    rows.insert(6, rows[5].clone());
    let history = parse(ProviderKind::Antigravity, &rows);
    assert!(history.partial);
    assert_eq!(history.rows.len(), 2);
    assert!(history.rows.iter().all(|r| r.answer != "Unassigned"));
}

#[test]
fn antigravity_invalid_indices_do_not_select_the_unnumbered_reader() {
    let kind = ProviderKind::Antigravity;
    for (i, j) in [
        (json!("3"), json!("2")),
        (json!(-3), json!(-2)),
        (json!(3.0), json!(2.0)),
        (Value::Null, Value::Null),
        (json!([]), json!(false)),
    ] {
        let request = json!({"type":"USER_INPUT","source":"USER","status":"DONE","step_index":i,"content":"Question"});
        let answer = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","step_index":j,"content":"Unassigned"});
        let bytes = format!("{request}\n{answer}\n");
        let history = lines(
            History::new(kind.as_str(), Path::new("fixture")),
            kind,
            bytes.as_bytes(),
            0,
        );
        assert!(history.is_none_or(|h| h.rows.is_empty()), "{i} {j}");
    }
}

#[test]
fn a_private_copy_vetoes_earlier_and_later_replays_across_other_prompts() {
    let user =
        json!({"type":"user","uuid":"a","message":{"role":"user","content":"Private question"}});
    let mut hidden = user.clone();
    hidden["is_secret"] = true.into();
    let reply = |id: &str| json!({"type":"assistant","message":{"id":id,"role":"assistant","stop_reason":"end_turn","content":id}});
    let other =
        json!({"type":"user","uuid":"b","message":{"role":"user","content":"Public question"}});
    for (first, last) in [(&hidden, &user), (&user, &hidden)] {
        let rows = [
            first.clone(),
            reply("one"),
            other.clone(),
            reply("two"),
            last.clone(),
            reply("one"),
        ];
        let history = parse(ProviderKind::Claude, &rows);
        assert_eq!(history.rows.len(), 1);
        assert_eq!(history.rows[0].answer, "two");
    }
}

#[test]
fn a_late_antigravity_privacy_marker_only_withholds_its_own_turn() {
    let first =
        json!({"type":"USER_INPUT","source":"USER","status":"DONE","step_index":1,"content":"One"});
    let mut hidden = first.clone();
    hidden["isSecret"] = true.into();
    let second =
        json!({"type":"USER_INPUT","source":"USER","status":"DONE","step_index":3,"content":"Two"});
    let answer = |id, text: &str| {
        json!({"type":"PLANNER_RESPONSE","source":"MODEL",
        "status":"DONE","step_index":id,"content":text})
    };
    for (a, b) in [(&hidden, &first), (&first, &hidden)] {
        let rows = [
            a.clone(),
            answer(2, "First"),
            second.clone(),
            answer(4, "Second"),
            b.clone(),
            answer(2, "First"),
        ];
        let h = parse(ProviderKind::Antigravity, &rows);
        assert_eq!(h.rows.len(), 1);
        assert_eq!(h.rows[0].answer, "Second");
    }
}

#[test]
fn antigravity_a_clock_regression_cannot_skip_a_private_request() {
    let rows = [
        json!({"type":"USER_INPUT","source":"USER","status":"DONE","step_index":1,
            "created_at":"2026-12-13T01:00:03Z","content":"Visible"}),
        json!({"type":"USER_INPUT","source":"USER","status":"DONE","step_index":2,
            "created_at":"2026-12-13T01:00:02Z","content":"Private","is_secret":true}),
        json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","step_index":3,
            "created_at":"2026-12-13T01:00:04Z","content":"Private answer"}),
        json!({"type":"USER_INPUT","source":"USER","status":"DONE","step_index":4,
            "created_at":"2026-12-13T01:00:05Z","content":"Next"}),
        json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","step_index":5,
            "created_at":"2026-12-13T01:00:06Z","content":"Public answer"}),
    ];
    for (request, answer) in [(2, 3), (3, 2)] {
        let mut rows = rows.clone();
        rows[1]["step_index"] = request.into();
        rows[2]["step_index"] = answer.into();
        let history = parse(ProviderKind::Antigravity, &rows);
        assert_eq!(history.rows.len(), 1);
        assert_eq!(history.rows[0].answer, "Public answer");
    }
}

fn antigravity_rewind() -> [Value; 6] {
    let ask = |i, t, s: &str| {
        json!({"type":"USER_INPUT","source":"USER_EXPLICIT",
        "status":"DONE","step_index":i,"created_at":t,"content":s})
    };
    let answer = |i, t, s: &str| {
        json!({"type":"PLANNER_RESPONSE","source":"MODEL",
        "status":"DONE","step_index":i,"created_at":t,"content":s})
    };
    let old = answer(4, "2026-12-13T01:00:04Z", "Built.");
    [
        ask(1, "2026-12-13T01:00:01Z", "Build."),
        answer(2, "2026-12-13T01:00:02Z", "It compiles."),
        old.clone(),
        ask(2, "2026-12-13T01:00:05Z", "Test it instead."),
        answer(3, "2026-12-13T01:00:06Z", "Tested."),
        old,
    ]
}

fn assert_antigravity_replacement(rows: &[Value]) {
    let history = parse(ProviderKind::Antigravity, rows);
    assert_eq!(history.rows.len(), 1);
    assert_eq!(history.rows[0].prompt, "Test it instead.");
    assert_eq!(history.rows[0].answer, "Tested.");
}

#[test]
fn antigravity_rewind_discards_the_old_answer_and_ignores_a_late_copy() {
    let mut rows = antigravity_rewind();
    for missing_from in [rows.len(), rows.len() - 1, 0] {
        for row in &mut rows[missing_from..] {
            row.as_object_mut().unwrap().remove("created_at");
        }
        assert_antigravity_replacement(&rows[..5]);
        assert_antigravity_replacement(&rows);
    }
}

#[test]
fn antigravity_a_clockless_replacement_rejects_a_dated_replay() {
    for missing in [3..5, 0..5] {
        let mut rows = antigravity_rewind();
        for row in &mut rows[missing] {
            row.as_object_mut().unwrap().remove("created_at");
        }
        assert_antigravity_replacement(&rows);
    }
}

#[test]
fn antigravity_tied_clocks_cannot_restore_a_replayed_answer() {
    let mut rows = antigravity_rewind();
    for row in &mut rows {
        row["created_at"] = "2026-12-13T01:00:01Z".into();
    }
    assert_antigravity_replacement(&rows);
}

#[test]
fn antigravity_replaying_an_old_request_cannot_claim_a_later_answer() {
    for missing in [false, true] {
        let mut rows = antigravity_rewind();
        rows[5] = rows[0].clone();
        if missing {
            rows[5].as_object_mut().unwrap().remove("created_at");
        }
        let mut rows = rows.to_vec();
        rows.push(
            json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
            "step_index":5,"created_at":"2026-12-13T01:00:07Z","content":"Unassigned"}),
        );
        assert_antigravity_replacement(&rows);
    }
}

#[test]
fn antigravity_checks_visibility_in_both_transcripts() {
    let root = tempfile::tempdir().unwrap();
    let login = crate::import::signed_in(
        ProviderKind::Antigravity,
        Some(root.path()),
        "sam@example.org",
        None,
    );
    let id = "01a29d31-8d00-7000-8000-000000000001";
    let dir = root
        .path()
        .join(format!("brain/{id}/.system_generated/logs"));
    std::fs::create_dir_all(&dir).unwrap();
    let query = json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE",
        "step_index":1,"created_at":"2026-12-13T01:00:01Z","content":"Build."});
    let reply = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
        "step_index":2,"created_at":"2026-12-13T01:00:02Z","content":"Built."});
    let write = |name, a: &Value, b: &Value| {
        std::fs::write(dir.join(name), format!("{a}\n{b}\n")).unwrap();
    };
    let full = "transcript_full.jsonl";
    let compact = "transcript.jsonl";
    let load = || read(&mut reader(), &login, root.path(), "/work/app", id);
    for (a, b) in [(full, compact), (compact, full)] {
        write(a, &query, &reply);
        write(b, &query, &reply);
        assert_eq!(load().unwrap().rows.len(), 1);
        let mut marked = query.clone();
        marked["is_secret"] = true.into();
        write(b, &marked, &reply);
        assert!(load().is_none_or(|h| h.rows.is_empty()));
        let mut marked = reply.clone();
        marked["isSecret"] = true.into();
        write(b, &query, &marked);
        assert!(load().is_none_or(|h| h.rows.is_empty()));
    }
    write(full, &query, &reply);
    let mut shortened = reply.clone();
    shortened["content"] = "Short".into();
    write(compact, &query, &shortened);
    assert!(load().unwrap().rows.is_empty());
    shortened["truncated_fields"] = json!(["content"]);
    shortened["content"] = "B\n<truncated 4 bytes>\n.".into();
    write(compact, &query, &shortened);
    assert_eq!(load().unwrap().rows[0].answer, "Built.");
    shortened["content"] = "T\n<truncated 4 bytes>\n.".into();
    write(compact, &query, &shortened);
    assert!(load().unwrap().rows.is_empty());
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
    for level in [
        "sessions",
        "sessions/2027",
        "sessions/2027/01",
        "sessions/imported",
        "sessions/2027/01/from-another-profile",
    ] {
        std::fs::create_dir_all(root.path().join(level)).unwrap();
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
