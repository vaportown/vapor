// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Public previews, private full logs and evidence of a finished reply.

use super::antigravity_rows::{framed, shortened};
use super::*;

fn antigravity_last_possible_answer_ms(path: &Path) -> Option<u64> {
    let revision = crate::stage::TranscriptRevision::read(path).ok()?;
    AntigravityLimitSnapshot::read(&revision)?.answer_ms
}

#[test]
fn an_antigravity_answer_in_the_launch_second_can_prevent_replay_only() {
    let path = std::env::temp_dir().join(format!("vapor-time-{}.jsonl", rand::random::<u64>()));
    fs::File::create_new(&path).unwrap();
    let base = record_ms(&json!("2026-12-13T01:00:03Z")).unwrap();
    for (stamp, first, last) in [
        ("03Z", 0, 999),
        ("03.2Z", 200, 299),
        ("03.23Z", 230, 239),
        ("03.234Z", 234, 234),
    ] {
        let reply = json!({"step_index":1,"created_at":format!("2026-12-13T01:00:{stamp}"),
            "type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":"Finished."});
        fs::write(&path, lines(&[reply])).unwrap();
        assert_eq!(
            antigravity_last_possible_answer_ms(&path),
            Some(base + last)
        );
        let turn = read_completed_turn(ProviderKind::Antigravity, &path).unwrap();
        assert_eq!(turn.at_ms, base + first);
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn a_full_answer_ahead_of_the_preview_prevents_replay_without_authorizing_review() {
    let dir = std::env::temp_dir().join(format!("vapor-agy-{}", rand::random::<u64>()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("transcript.jsonl");
    let sibling = dir.join("transcript_full.jsonl");
    let user = json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE",
        "step_index":1,"created_at":"2026-12-13T01:00:01Z","content":"Check the first build."});
    let answer = json!({"step_index":2,"created_at":"2026-12-13T01:00:02.123Z",
        "type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":"Private full answer."});
    let quota =
        json!({"type":"ERROR_MESSAGE","source":"SYSTEM","status":"DONE","error":"quota exceeded"});
    let next = json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE",
        "step_index":3,"created_at":"2026-12-13T01:00:04Z","content":"Check the other build."});
    for refused in [false, true] {
        let write = |file: &Path, mut rows: Vec<Value>| {
            if refused {
                rows.push(quota.clone());
            }
            fs::write(file, lines(&rows)).unwrap();
        };
        write(&path, vec![user.clone()]);
        write(&sibling, vec![user.clone(), answer.clone()]);
        assert_eq!(
            antigravity_last_possible_answer_ms(&path),
            record_ms(&answer["created_at"])
        );
        assert!(read_completed_turn(ProviderKind::Antigravity, &path).is_none());
        // Two writers can publish metadata before the preview has any text.
        for content in [json!(""), json!("  "), Value::Null] {
            let mut blank = answer.clone();
            blank["content"] = content;
            write(&path, vec![user.clone(), blank]);
            assert_eq!(
                antigravity_last_possible_answer_ms(&path),
                record_ms(&answer["created_at"])
            );
            assert!(read_completed_turn(ProviderKind::Antigravity, &path).is_none());
        }
        write(&path, vec![user.clone(), answer.clone(), next.clone()]);
        assert_eq!(antigravity_last_possible_answer_ms(&path), None);
    }
    fs::remove_file(sibling).unwrap();
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn both_antigravity_files_must_stay_current_through_admission() {
    let dir = std::env::temp_dir().join(format!("vapor-agy-{}", rand::random::<u64>()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("transcript.jsonl");
    let full = dir.join("transcript_full.jsonl");
    let user = json!({"step_index":1,"type":"USER_INPUT","source":"USER_EXPLICIT",
        "status":"DONE","created_at":"2026-12-13T01:00:01Z","content":"Check the build."});
    let answer = json!({"step_index":2,"type":"PLANNER_RESPONSE","source":"MODEL",
        "status":"DONE","created_at":"2026-12-13T01:00:02Z","content":"Done."});
    fs::write(&path, lines(std::slice::from_ref(&user))).unwrap();
    let snapshot =
        || AntigravityLimitSnapshot::read(&crate::stage::TranscriptRevision::read(&path).unwrap());
    let before = snapshot().unwrap();
    fs::write(&full, format!("{user}\n{{")).unwrap();
    assert!(!before.unchanged());
    assert!(snapshot().is_none());
    fs::write(&full, lines(&[user.clone(), answer.clone()])).unwrap();
    let first = snapshot().unwrap();
    assert!(first.answer_ms.is_some());
    let mut changed = answer.clone();
    changed["content"] = json!("Stop.");
    fs::write(&full, lines(&[user.clone(), changed.clone()])).unwrap();
    assert!(!first.unchanged());
    let second = snapshot().unwrap();
    fs::write(&path, lines(&[user.clone(), answer.clone()])).unwrap();
    assert!(!second.unchanged());
    fs::write(&full, lines(&[user.clone(), answer.clone()])).unwrap();
    let third = snapshot().unwrap();
    assert!(third.unchanged());
    fs::write(&path, lines(&[user.clone(), changed])).unwrap();
    assert!(!third.unchanged());
    let mut next = user.clone();
    next["step_index"] = json!(3);
    next["created_at"] = json!("2026-12-13T01:00:03Z");
    fs::write(&full, lines(&[user.clone(), answer.clone(), next.clone()])).unwrap();
    assert!(snapshot().is_none());
    fs::write(&path, lines(&[user, answer, next])).unwrap();
    let last = snapshot().unwrap();
    assert!(last.answer_ms.is_none());
    fs::remove_file(full).unwrap();
    assert!(!last.unchanged());
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn a_native_antigravity_limit_can_follow_an_answer_but_cannot_complete_it() {
    let dir = std::env::temp_dir().join(format!("vapor-agy-{}", rand::random::<u64>()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("transcript.jsonl");
    let mut answer = json!({"step_index":1,"created_at":"2026-12-13T01:00:03.001Z",
        "type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":"Finished."});
    let quota =
        json!({"type":"ERROR_MESSAGE","source":"SYSTEM","status":"DONE","error":"quota exceeded"});
    let checkpoint = json!({"type":"CHECKPOINT","source":"SYSTEM","status":"DONE"});
    for shortened in [false, true] {
        if shortened {
            answer["truncated_fields"] = json!(["content"]);
        }
        for after in [
            vec![quota.clone()],
            vec![
                json!({"type":"ERROR_MESSAGE","source":"SYSTEM","status":"DONE",
                "error":"authentication expired; please sign in again"}),
            ],
            vec![quota.clone(), checkpoint.clone(), quota.clone()],
        ] {
            let mut rows = vec![answer.clone()];
            rows.extend(after);
            fs::write(&path, lines(&rows)).unwrap();
            assert_eq!(
                antigravity_last_possible_answer_ms(&path),
                record_ms(&answer["created_at"])
            );
            assert!(read_completed_turn(ProviderKind::Antigravity, &path).is_none());
        }
        for unfinished in [
            json!({"type":"USER_INPUT","source":"USER_EXPLICIT","content":"Also test."}),
            json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","tool_calls":[{"name":"build"}]}),
            json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"RUNNING","content":"Working."}),
            json!({"type":"ERROR_MESSAGE","source":"SYSTEM","status":"DONE","error":"ask for permission"}),
            json!({"type":"ERROR_MESSAGE","source":"MODEL","status":"DONE","error":"quota exceeded"}),
            json!({"type":"GENERIC","source":"MODEL"}),
            json!({"type":"UNKNOWN"}),
        ] {
            fs::write(
                &path,
                lines(&[answer.clone(), unfinished.clone(), quota.clone()]),
            )
            .unwrap();
            assert!(
                antigravity_last_possible_answer_ms(&path).is_none(),
                "{unfinished}"
            );
        }
        fs::write(&path, format!("{answer}\n{{\n{quota}\n")).unwrap();
        assert!(antigravity_last_possible_answer_ms(&path).is_none());
    }
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn the_full_antigravity_log_can_invalidate_a_stale_compact_answer() {
    let dir = std::env::temp_dir().join(format!("vapor-agy-{}", rand::random::<u64>()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("transcript.jsonl");
    let sibling = dir.join("transcript_full.jsonl");
    let user = json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE",
        "step_index":3,"created_at":"2026-12-13T01:00:01Z","content":"Run tests."});
    let answer = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
        "step_index":4,"created_at":"2026-12-13T01:00:02Z","content":"Passed. More work remains."});
    let preview = shortened(&answer, " More work remains.");
    for reply in [&preview, &answer] {
        let compact = lines(&[user.clone(), reply.clone()]);
        fs::write(&path, &compact).unwrap();
        let checkpoint =
            json!({"step_index":5,"type":"CHECKPOINT","source":"SYSTEM","status":"DONE"});
        fs::write(
            &sibling,
            lines(&[user.clone(), answer.clone(), checkpoint.clone()]),
        )
        .unwrap();
        assert!(read_completed_turn(ProviderKind::Antigravity, &path).is_some());
        fs::write(&path, compact.trim_end()).unwrap();
        assert!(read_completed_turn(ProviderKind::Antigravity, &path).is_none());
        fs::write(&path, lines(std::slice::from_ref(reply))).unwrap();
        assert!(read_completed_turn(ProviderKind::Antigravity, &path).is_none());
        fs::write(&path, &compact).unwrap();
        for next in [
            json!({"step_index":5,"type":"CHECKPOINT","source":"SYSTEM","status":"DONE","error":"failure"}),
            json!({"step_index":5,"type":"CHECKPOINT","source":"SYSTEM","status":"DONE","tool_calls":[{"name":"build"}]}),
            json!({"step_index":5,"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE","content":"Wait for me."}),
            json!({"step_index":5,"type":"PLANNER_RESPONSE","source":"MODEL","tool_calls":[{"name":"build"}]}),
            json!({"step_index":5,"type":"ERROR_MESSAGE","source":"SYSTEM","error":"quota exceeded","status":"DONE"}),
            json!({"step_index":5,"type":"UNKNOWN"}),
            json!({"type":"USER_INPUT","content":"Stop."}),
            json!({"step_index":1,"type":"USER_INPUT","created_at":"2026-12-13T01:00:03Z","content":"Stop."}),
        ] {
            let full = lines(&[
                user.clone(),
                answer.clone(),
                next.clone(),
                checkpoint.clone(),
            ]);
            fs::write(&sibling, &full).unwrap();
            assert!(
                antigravity_completed_turn(&compact, Some(&full)).is_none(),
                "{next}"
            );
            assert!(
                read_completed_turn(ProviderKind::Antigravity, &path).is_none(),
                "{next}"
            );
        }
        for partial in [
            String::new(),
            format!("{user}\n{answer}"),
            format!("{answer}\n{{"),
        ] {
            fs::write(&sibling, &partial).unwrap();
            assert!(read_completed_turn(ProviderKind::Antigravity, &path).is_none());
        }
    }
    fs::remove_file(sibling).unwrap();
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn a_wide_antigravity_result_cannot_hide_the_request_or_replay_the_answer() {
    let dir = std::env::temp_dir().join(format!("vapor-agy-{}", rand::random::<u64>()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("transcript.jsonl");
    let sibling = dir.join("transcript_full.jsonl");
    let user = json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE",
        "step_index":1,"created_at":"2026-12-13T01:00:01Z","content":"Build it. Do not publish."});
    let preview = shortened(&user, " Do not publish.");
    let reply = json!({"step_index":3,"created_at":"2026-12-13T01:00:03Z",
        "type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":"May I publish?"});
    let work = |size| json!({"type":"GENERIC","step_index":2,"content":"x".repeat(size)});
    for size in [DEFAULT_TAIL_BYTES + 32, EXPANDED_TAIL_BYTES + 32] {
        fs::write(&sibling, lines(&[user.clone(), work(size), reply.clone()])).unwrap();
        for rows in [
            vec![user.clone(), work(size), reply.clone()],
            vec![preview.clone(), work(size), reply.clone()],
            // The client can shorten the work, too.
            vec![preview.clone(), reply.clone()],
        ] {
            fs::write(&path, lines(&rows)).unwrap();
            assert!(antigravity_last_possible_answer_ms(&path).is_some());
            let turn = read_completed_turn(ProviderKind::Antigravity, &path).unwrap();
            assert_eq!(turn.user_prompt.as_deref(), user["content"].as_str());
        }
    }
    fs::remove_file(path).unwrap();
    fs::remove_file(sibling).unwrap();
    fs::remove_dir(dir).unwrap();
}

/// Five megabytes of work, one step of them three megabytes long.
fn long_work() -> Vec<Value> {
    let step = |number: usize, size: usize| {
        json!({"type":"GENERIC","source":"MODEL","status":"DONE","step_index":number + 2,
            "created_at":"2026-12-13T01:00:02Z","content":"x".repeat(size)})
    };
    let mut steps = vec![step(0, 3_000_000)];
    steps.extend((1..500).map(|number| step(number, 4_000)));
    steps
}

/// Looks until no thread reads any more.
fn look<T>(look: impl Fn() -> std::io::Result<T>) -> T {
    loop {
        match look() {
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::yield_now();
            }
            seen => return seen.unwrap(),
        }
    }
}

#[test]
fn a_long_antigravity_turn_ends_like_a_short_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.jsonl");
    let user = json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE",
        "step_index":1,"created_at":"2026-12-13T01:00:01Z","content":"Build it."});
    let answer = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
        "step_index":900,"created_at":"2026-12-13T01:00:03Z","content":"Built."});
    let failed = json!({"type":"ERROR_MESSAGE","source":"SYSTEM","status":"DONE",
        "step_index":901,"created_at":"2026-12-13T01:00:04Z","error":"Deadline exceeded"});
    let write = |end: &Value| {
        let rows = [vec![user.clone()], long_work(), vec![end.clone()]].concat();
        fs::write(&path, lines(&rows)).unwrap();
    };
    write(&answer);
    // The terminal never waits for the first read of a long file.
    let first = poll_completed_turn(ProviderKind::Antigravity, &path).unwrap_err();
    assert_eq!(first.kind(), std::io::ErrorKind::WouldBlock);
    let turn = read_completed_turn(ProviderKind::Antigravity, &path).unwrap();
    assert_eq!(turn.user_prompt.as_deref(), Some("Build it."));
    assert_eq!(turn.assistant_response, "Built.");
    let later = look(|| poll_completed_turn(ProviderKind::Antigravity, &path));
    assert_eq!(later, Some(turn));

    // A server error can only be tried again when the start of the turn is known.
    write(&failed);
    assert_eq!(read_completed_turn(ProviderKind::Antigravity, &path), None);
    let tail = look(|| read_turn_tail(ProviderKind::Antigravity, &path));
    let steps = tail.for_automation().unwrap();
    assert!(steps.contains("Build it.") && steps.len() < 10_000);
    let failure = crate::interrupted::antigravity_turn_failure(steps).unwrap();
    assert_eq!(failure.kind, crate::interrupted::FailureKind::Transient);
}

#[test]
fn an_answer_is_a_stop_on_the_way_while_a_task_or_an_agent_of_the_request_goes_on() {
    use crate::completed_turn::steps::tests::beside;
    let step = |kind: &str, status: &str, content: &str| {
        let source = match kind {
            "USER_INPUT" => "USER_EXPLICIT",
            "SYSTEM_MESSAGE" => "SYSTEM",
            _ => "MODEL",
        };
        json!({"type":kind,"source":source,"status":status,"content":content})
    };
    let request = || step("USER_INPUT", "DONE", "Build it.");
    let answer = || step("PLANNER_RESPONSE", "DONE", "It runs.");
    let starts = |status: &str, id: &str| step("GENERIC", status, &beside(status, id));
    let news = |id: &str| step("SYSTEM_MESSAGE", "DONE", &beside("SYSTEM_MESSAGE", id));
    let (task, agent) = (|| starts("RUNNING", "one/task-1"), || starts("DONE", "two"));
    let quoted = || {
        let text = format!("A file\n\n\n\n\n{}", beside("DONE", "three"));
        step("GENERIC", "DONE", &text)
    };
    let go_on = || step("USER_INPUT", "DONE", crate::interrupted::CONTINUE_PROMPT);
    let written = |rows: Vec<Value>| -> String {
        (rows.into_iter().enumerate())
            .map(|(number, mut row)| {
                row["step_index"] = number.into();
                row["created_at"] = format!("2026-12-13T01:00:{number:02}Z").into();
                format!("{}\n", framed(&row))
            })
            .collect()
    };
    for (work, goes_on) in [
        (vec![], false),
        (vec![task()], true),
        (vec![agent()], true),
        (vec![task(), news("one/task-1")], false),
        (vec![agent(), news("two")], false),
        (vec![task(), agent(), news("two")], true),
        // The same words in a file that the agent has read.
        (vec![quoted()], false),
        // A server from an earlier request.
        (vec![task(), answer(), request()], false),
        // Vapor's word to go on after a server error is no request of its own.
        (vec![task(), go_on()], true),
        (vec![task(), news("one/task-1"), go_on()], false),
        (vec![task(), answer(), request(), go_on()], false),
    ] {
        let text = written([vec![request()], work, vec![answer()]].concat());
        let turn = antigravity_completed_turn(&text, Some(&text)).unwrap();
        assert_eq!(turn.has_active_background, goes_on, "{text}");
    }
    // News behind the answer wakes the agent up again. One file can have it a moment earlier.
    let before = vec![request(), task(), answer()];
    let after = written([before.clone(), vec![news("one/task-1")]].concat());
    let turn = antigravity_completed_turn(&after, Some(&after)).unwrap();
    assert_eq!(turn.assistant_response, "It runs.");
    assert!(turn.has_active_background);
    let before = written(before);
    assert_eq!(antigravity_completed_turn(&before, Some(&after)), None);
}

#[test]
fn an_answer_counts_after_the_person_took_the_conversation_back() {
    let row = |number: usize, second: usize, kind: &str, content: &str| {
        let source = if kind == "USER_INPUT" {
            "USER_EXPLICIT"
        } else {
            "MODEL"
        };
        json!({"type":kind,"source":source,"status":"DONE","step_index":number,
            "created_at":format!("2026-12-13T01:00:{second:02}Z"),"content":content})
    };
    let before = [
        row(1, 1, "USER_INPUT", "Build it."),
        row(2, 2, "PLANNER_RESPONSE", "It compiles."),
        row(3, 3, "GENERIC", "Linked."),
        row(4, 4, "PLANNER_RESPONSE", "Built."),
    ];
    let read = |rows: &[Value]| {
        let text = lines(rows);
        antigravity_completed_turn(&text, Some(&text)).map(|turn| turn.assistant_response)
    };
    // The numbers start again at the step that the person went back to.
    let after = [
        row(2, 5, "USER_INPUT", "Test it instead."),
        row(3, 6, "PLANNER_RESPONSE", "Tested."),
    ];
    let taken_back = [&before[..], &after[..]].concat();
    assert_eq!(read(&taken_back).as_deref(), Some("Tested."));
    // An old answer that the client writes again is no news.
    let again = [&before[..], &before[1..2]].concat();
    assert_eq!(read(&again), None);
}

#[test]
fn a_short_antigravity_preview_cannot_authorize_work_or_hide_a_question() {
    let user = json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE",
        "step_index":3,"created_at":"2026-12-13T01:00:01Z","content":"Build it. Wait for me before publishing."});
    let answer = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
        "step_index":4,"created_at":"2026-12-13T01:00:02Z","content":"Build passed. May I publish?"});
    let prompt = shortened(&user, " Wait for me before");
    let result = shortened(&answer, " May I");
    for compact in [
        lines(&[prompt.clone(), answer.clone()]),
        lines(&[user.clone(), result.clone()]),
        lines(&[prompt.clone(), result.clone()]),
    ] {
        assert!(antigravity_completed_turn(&compact, None).is_none());
        let full = lines(&[user.clone(), answer.clone()]);
        let turn = antigravity_completed_turn(&compact, Some(&full)).unwrap();
        assert_eq!(turn.user_prompt.as_deref(), user["content"].as_str());
        assert_eq!(turn.assistant_response, answer["content"]);
    }
    // The same goes for the request that a server error cut off.
    let failed = json!({"type":"ERROR_MESSAGE","source":"SYSTEM","status":"DONE",
        "step_index":4,"created_at":"2026-12-13T01:00:01Z","error":"Deadline exceeded"});
    let go_on = json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE",
        "step_index":5,"created_at":"2026-12-13T01:00:01Z","content":CONTINUE_PROMPT});
    let mut last = answer.clone();
    last["step_index"] = json!(6);
    let [short, full] =
        [&prompt, &user].map(|first| lines(&[first, &failed, &go_on, &last].map(Value::clone)));
    assert!(antigravity_completed_turn(&short, None).is_none());
    let turn = antigravity_completed_turn(&short, Some(&full)).unwrap();
    assert_eq!(turn.earlier_requests, [user["content"].as_str().unwrap()]);
    let compact = lines(&[user.clone(), result]);
    for (key, value) in [
        ("step_index", json!(1)),
        ("source", json!("USER")),
        ("type", json!("OTHER")),
        ("created_at", json!("2026-12-13T00:59:59Z")),
        ("status", json!("RUNNING")),
        ("error", json!("stopped")),
        ("tool_calls", json!([{"name":"pending"}])),
        ("function_calls", json!({"name":"tool"})),
        ("truncated_fields", json!(["content"])),
        ("content", json!(" ")),
        ("content", json!("A different answer.")),
        // The same start and end around more than was taken out.
        ("content", json!("Build passed. When may I publish?")),
    ] {
        let mut altered = answer.clone();
        altered[key] = value;
        assert!(
            antigravity_completed_turn(&compact, Some(&lines(&[altered]))).is_none(),
            "{key}"
        );
    }
    let partial = format!("{answer}\n{{");
    assert!(antigravity_completed_turn(&compact, Some(&partial)).is_none());
    let mut conflict = answer.clone();
    conflict["content"] = json!("Build passed. Other result.");
    for rows in [
        [answer.clone(), conflict.clone()],
        [conflict, answer.clone()],
    ] {
        assert!(antigravity_completed_turn(&compact, Some(&lines(&rows))).is_none());
    }
    let mut blank = user.clone();
    blank["source"] = json!("UNKNOWN");
    assert!(
        antigravity_completed_turn(&lines(&[user.clone(), blank.clone(), answer.clone()]), None)
            .is_none()
    );
    blank = user.clone();
    blank["content"] = json!("");
    let mixed = lines(&[user, blank, answer]);
    assert!(antigravity_completed_turn(&mixed, None).is_none());
}

#[test]
fn antigravity_completed_turn_recovers_truncated_content_and_skips_checkpoints() {
    let answer = json!({"step_index":2,"created_at":"2026-12-15T10:00:10Z","type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":"Step 1 done. Remaining: steps 2 and 3. Would you like me to continue?"});
    let compact = lines(&[
        json!({"step_index":1,"created_at":"2026-12-15T10:00:00Z","type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE","content":"Finish steps 1 through 3."}),
        shortened(&answer, " Remaining: steps 2 and 3. Would"),
        json!({"step_index":3,"created_at":"2026-12-15T10:00:11Z","type":"CHECKPOINT","source":"SYSTEM","status":"DONE"}),
    ]);
    let full = lines(std::slice::from_ref(&answer));
    let turn = antigravity_completed_turn(&compact, Some(&full)).unwrap();
    assert_eq!(
        turn.user_prompt.as_deref(),
        Some("Finish steps 1 through 3.")
    );
    assert_eq!(turn.assistant_response, answer["content"]);

    // Final step with tool_calls is still running a tool -> None.
    let with_tools = lines(&[
        json!({"step_index":2,"created_at":"2026-12-15T10:00:10Z","type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":"Running cargo test","tool_calls":[{"name":"run_command"}]}),
    ]);
    assert_eq!(antigravity_completed_turn(&with_tools, None), None);
}
