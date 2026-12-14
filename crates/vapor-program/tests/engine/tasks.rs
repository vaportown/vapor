// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Twelve sample programs of rising difficulty, each stepped through a scenario with its
//! state threaded from step to step. Every step runs twice (as every step does), and the
//! effects and final state are checked exactly.

use serde_json::{Value, json};

use super::{ok_output, step};

fn entry(kind: &str, subject: &str, at: u64, body: Value) -> Value {
    json!({
        "kind": kind,
        "key": format!("{kind}@{at}"),
        "lane": "main",
        "subject": subject,
        "count": 1,
        "first_at": at,
        "last_at": at,
        "body": body,
    })
}

/// Steps through `(entry, expected effects)` pairs and returns the final state.
fn scenario(source: &str, steps: &[(Value, Value)]) -> Value {
    let context = json!({"vocabulary": [], "mission": {"id": "m1"}, "planned": []});
    let mut state = json!({});
    for (i, (entry, effects)) in steps.iter().enumerate() {
        let input = json!([state, entry, context]).to_string();
        let outcome = step(source, &input);
        let output = ok_output(&outcome);
        assert_eq!(
            &output["effects"],
            effects,
            "step {} ({})",
            i + 1,
            entry["kind"]
        );
        state = output["state"].clone();
    }
    state
}

fn notify(text: &str) -> Value {
    json!({"command": "notify@1", "args": {"text": text}})
}

fn start(name: &str, text: &str, once: &str) -> Value {
    json!({"command": "session.start@1", "args": {"name": name, "prompt": {"text": text}}, "once": once})
}

#[test]
fn t01_count_entries() {
    let tick = || (entry("user.tick", "mission/m1", 1, json!({})), json!([]));
    let state = scenario(
        include_str!("../programs/tasks/t01_count.js"),
        &[tick(), tick(), tick()],
    );
    assert_eq!(state, json!({"count": 3}));
}

#[test]
fn t02_notify_on_a_session_end() {
    check_exit_notifications(include_str!("../programs/tasks/t02_notify_on_end.js"));
}

fn check_exit_notifications(source: &str) {
    let state = scenario(
        source,
        &[
            (
                entry("session.started", "session/a", 1, json!({})),
                json!([]),
            ),
            (
                entry("session.ended", "session/a", 2, json!({"exit_code": 0})),
                json!([{"command": "notify@1", "args": {"text": "Session session/a finished."}, "once": "ended:session.ended@2"}]),
            ),
            (
                entry("session.ended", "session/b", 3, json!({"exit_code": 2})),
                json!([{"command": "notify@1", "args": {"text": "Session session/b failed with exit code 2."}, "once": "ended:session.ended@3"}]),
            ),
        ],
    );
    assert_eq!(state, json!({}));
}

#[test]
fn t03_moving_average_alert_fires_once_and_rearms() {
    let values = [70, 90, 95, 100, 10, 10, 10, 100, 100, 100, 100];
    let steps: Vec<(Value, Value)> = values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let effects = match i {
                2 => json!([notify("Average 85.0 is above 80.")]),
                10 => json!([notify("Average 82.0 is above 80.")]),
                _ => json!([]),
            };
            (
                entry("metric", "mission/m1", i as u64, json!({"value": v})),
                effects,
            )
        })
        .collect();
    let state = scenario(
        include_str!("../programs/tasks/t03_moving_average.js"),
        &steps,
    );
    assert_eq!(
        state,
        json!({"values": [10, 100, 100, 100, 100], "average": 82, "armed": false})
    );
}

#[test]
fn t04_retry_counter_asks_after_three_tries() {
    let prompt = |n: u32| json!([{"command": "session.prompt@1", "args": {"session": "session/build", "prompt": {"text": format!("The build failed (try {n} of 3). Fix it and build again.")}}}]);
    let failed = |at| entry("build.failed", "session/build", at, json!({}));
    let state = scenario(
        include_str!("../programs/tasks/t04_retry_counter.js"),
        &[
            (failed(1), prompt(1)),
            (failed(2), prompt(2)),
            (
                failed(3),
                json!([{"command": "decision.ask@1", "args": {"question": "The build failed three times. Keep trying?", "choices": ["retry", "stop"]}, "once": "ask:build.failed@3"}]),
            ),
            (
                entry("build.passed", "session/build", 4, json!({})),
                json!([]),
            ),
            (failed(5), prompt(1)),
        ],
    );
    assert_eq!(state, json!({"tries": 1}));
}

#[test]
fn t05_approval_policy_by_command_prefix() {
    let asked = |at, command: &str| {
        entry(
            "decision.asked",
            "decision/d",
            at,
            json!({"kind": "approval", "id": format!("d{at}"), "command": command}),
        )
    };
    let answer = |at: u32, choice: &str| json!([{"command": "decision.answer@1", "args": {"decision": format!("d{at}"), "choice": choice}}]);
    let state = scenario(
        include_str!("../programs/tasks/t05_approval_policy.js"),
        &[
            (asked(1, "git status --short"), answer(1, "allow")),
            (asked(2, "rm -rf /"), answer(2, "deny")),
            (asked(3, "npm publish"), json!([])),
            (asked(4, "git push --force origin main"), answer(4, "deny")),
            (asked(5, "git statusx"), json!([])),
            (asked(6, "cargo test"), answer(6, "allow")),
        ],
    );
    assert_eq!(state, json!({"answered": 4}));
}

#[test]
fn t06_round_robin_across_harnesses_with_limits() {
    let new = |at, task: &str| entry("task.new", "mission/m1", at, json!({"task": task}));
    let started = |harness: &str, task: &str| json!([{"command": "session.start@1", "args": {"harness": harness, "name": task, "prompt": {"text": format!("Do {task}.")}}, "once": format!("start:{task}")}]);
    let state = scenario(
        include_str!("../programs/tasks/t06_round_robin.js"),
        &[
            (new(1, "t1"), started("claude", "t1")),
            (new(2, "t2"), started("codex", "t2")),
            (new(3, "t3"), started("agy", "t3")),
            (new(4, "t4"), started("claude", "t4")),
            (new(5, "t5"), json!([])),
            (
                entry("session.ended", "session/t2", 6, json!({})),
                started("codex", "t5"),
            ),
        ],
    );
    assert_eq!(state["running"], json!({"claude": 2, "codex": 1, "agy": 1}));
    assert_eq!(state["queue"], json!([]));
}

#[test]
fn t07_account_rotation_in_session_order() {
    let switch = |session: &str, account: &str| json!({"command": "session.switch@1", "args": {"session": session, "account": account}});
    let ask = |session: &str| json!({"command": "decision.ask@1", "args": {"question": format!("No account has room for {session}."), "choices": ["wait", "end"]}});
    let reset =
        |at, account: &str| entry("usage.reset", "mission/m1", at, json!({"account": account}));
    let started = |at, session: &str, account: &str| {
        entry("session.started", session, at, json!({"account": account}))
    };
    let limit =
        |at, account: &str| entry("usage.limit", "mission/m1", at, json!({"account": account}));
    let state = scenario(
        include_str!("../programs/tasks/t07_account_rotation.js"),
        &[
            (reset(1, "b"), json!([])),
            (reset(2, "a"), json!([])),
            (reset(3, "c"), json!([])),
            (started(4, "session/s2", "a"), json!([])),
            (started(5, "session/s1", "a"), json!([])),
            (started(6, "session/s3", "b"), json!([])),
            (
                limit(7, "a"),
                json!([switch("session/s1", "b"), switch("session/s2", "b")]),
            ),
            (
                limit(8, "b"),
                json!([
                    switch("session/s1", "c"),
                    switch("session/s2", "c"),
                    switch("session/s3", "c")
                ]),
            ),
            (
                limit(9, "c"),
                json!([ask("session/s1"), ask("session/s2"), ask("session/s3")]),
            ),
        ],
    );
    assert_eq!(
        state["accounts"],
        json!({"b": "limited", "a": "limited", "c": "limited"})
    );
}

#[test]
fn t08_fan_out_and_in_ignores_stale_and_duplicate_results() {
    let fan = |at, items: Value| entry("fanout.start", "mission/m1", at, json!({"items": items}));
    let result = |at, round: u32, item: &str, value: u32| {
        entry(
            "fanout.result",
            "mission/m1",
            at,
            json!({"round": round, "item": item, "value": value}),
        )
    };
    let state = scenario(
        include_str!("../programs/tasks/t08_fan_out_in.js"),
        &[
            (
                fan(1, json!(["x", "y", "z"])),
                json!([
                    start("x-r1", "Work on x.", "r1:x"),
                    start("y-r1", "Work on y.", "r1:y"),
                    start("z-r1", "Work on z.", "r1:z")
                ]),
            ),
            (result(2, 1, "x", 1), json!([])),
            (result(3, 1, "x", 5), json!([])),
            (
                fan(4, json!(["x", "y"])),
                json!([
                    start("x-r2", "Work on x.", "r2:x"),
                    start("y-r2", "Work on y.", "r2:y")
                ]),
            ),
            (result(5, 1, "y", 2), json!([])),
            (result(6, 2, "y", 3), json!([])),
            (result(7, 2, "q", 9), json!([])),
            (result(8, 2, "x", 4), json!([notify("x=4, y=3")])),
        ],
    );
    assert_eq!(state["ignored"], json!(3));
}

#[test]
fn t08_waits_for_every_key_and_reports_in_input_order() {
    // "constructor" is an item name. An inherited property is not a result.
    let items = ["z", "constructor", "a"];
    let result = |at, index: usize, value| {
        entry(
            "fanout.result",
            "mission/m1",
            at,
            json!({"round": 1, "item": items[index], "value": value}),
        )
    };
    for [a, b, c] in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        let state = scenario(
            include_str!("../programs/tasks/t08_fan_out_in.js"),
            &[
                (
                    entry("fanout.start", "mission/m1", 1, json!({"items": items})),
                    json!([
                        start("z-r1", "Work on z.", "r1:z"),
                        start("constructor-r1", "Work on constructor.", "r1:constructor"),
                        start("a-r1", "Work on a.", "r1:a")
                    ]),
                ),
                (result(2, a, a + 1), json!([])),
                (result(3, a, 99), json!([])),
                (result(4, b, b + 1), json!([])),
                (
                    result(5, c, c + 1),
                    json!([notify("z=1, constructor=2, a=3")]),
                ),
                (result(6, c, 99), json!([])),
            ],
        );
        assert_eq!(state["ignored"], json!(2));
        assert_eq!(state["results"], json!({"z": 1, "constructor": 2, "a": 3}));
    }
}

#[test]
fn t09_debounce_on_the_entry_clock() {
    let changed = |at| entry("file.changed", "mission/m1", at, json!({}));
    let fired = |at, due: u64| entry("timer.fired", "mission/m1", at, json!({"at": due}));
    let timer = |due: u64| json!([{"command": "timer.set@1", "args": {"at": due}, "once": format!("debounce:{due}")}]);
    let state = scenario(
        include_str!("../programs/tasks/t09_debounce.js"),
        &[
            (changed(1000), timer(6000)),
            (changed(3000), timer(8000)),
            (fired(6000, 6000), json!([])),
            (
                fired(8000, 8000),
                json!([{"command": "session.prompt@1", "args": {"session": "session/builder", "prompt": {"text": "Rebuild now."}}}]),
            ),
            (fired(8001, 8000), json!([])),
        ],
    );
    assert_eq!(state, json!({}));
}

#[test]
fn t10_phase_machine_with_retries_unknowns_and_rejections() {
    let ended = |at, session: &str, body: Value| entry("session.ended", session, at, body);
    let state = scenario(
        include_str!("../programs/tasks/t10_phase_machine.js"),
        &[
            (
                entry(
                    "mission.started",
                    "mission/m1",
                    1,
                    json!({"goal": "ship the parser"}),
                ),
                json!([start("plan-1", "Plan: ship the parser", "plan:1")]),
            ),
            (
                ended(2, "session/plan-1", json!({"exit_code": 0})),
                json!([start("build-2", "Build the plan.", "build:2")]),
            ),
            (
                ended(3, "session/build-2", json!({"exit_code": 1})),
                json!([start("build-3", "Build failed; retry 1.", "build:3")]),
            ),
            (
                entry(
                    "effect.unknown",
                    "mission/m1",
                    4,
                    json!({"command": "session.start@1"}),
                ),
                json!([{"command": "decision.ask@1", "args": {"kind": "uncertain_outcome", "question": "Did session.start@1 happen?", "choices": ["it_happened", "leave_unknown"]}}]),
            ),
            (
                ended(5, "session/build-3", json!({"exit_code": 0})),
                json!([start("review-4", "Review the build.", "review:4")]),
            ),
            (
                ended(
                    6,
                    "session/review-4",
                    json!({"exit_code": 0, "verdict": "rejected", "reasons": ["missing tests", "typo"]}),
                ),
                json!([start(
                    "build-5",
                    "Address the review: missing tests; typo",
                    "build:5"
                )]),
            ),
            (
                ended(7, "session/plan-1", json!({"exit_code": 0})),
                json!([]),
            ),
            (
                ended(8, "session/build-5", json!({"exit_code": 0})),
                json!([start("review-6", "Review the build.", "review:6")]),
            ),
            (
                ended(
                    9,
                    "session/review-6",
                    json!({"exit_code": 0, "verdict": "approved"}),
                ),
                json!([notify("Done after 6 sessions.")]),
            ),
        ],
    );
    assert_eq!(
        state,
        json!({"phase": "done", "attempt": 6, "retries": 0, "rejections": 1})
    );
}

#[test]
fn t11_budget_warns_stops_and_asks() {
    let usage = |at, fuel: u32| entry("usage", "mission/m1", at, json!({"fuel": fuel}));
    let stop = |session: &str| json!({"command": "session.stop@1", "args": {"session": session}});
    let state = scenario(
        include_str!("../programs/tasks/t11_budget.js"),
        &[
            (
                entry("session.started", "session/b", 1, json!({})),
                json!([]),
            ),
            (
                entry("session.started", "session/a", 2, json!({})),
                json!([]),
            ),
            (usage(3, 50), json!([])),
            (usage(4, 35), json!([notify("Spent 85 of 100 fuel.")])),
            (usage(5, 10), json!([])),
            (
                usage(6, 10),
                json!([stop("session/a"), stop("session/b"), {"command": "decision.ask@1", "args": {"question": "Spent 105 of 100 fuel.", "choices": ["raise", "end"]}}]),
            ),
            (usage(7, 5), json!([])),
            (
                entry(
                    "decision.answered",
                    "decision/d1",
                    8,
                    json!({"choice": "raise"}),
                ),
                json!([]),
            ),
            (usage(9, 60), json!([notify("Spent 165 of 200 fuel.")])),
        ],
    );
    assert_eq!(state["spent"], json!(165));
    assert_eq!(state["budget"], json!(200));
}

#[test]
fn t12_dependency_scheduler_with_cap_skips_and_cycles() {
    let source = include_str!("../programs/tasks/t12_scheduler.js");
    let run = |name: &str| start(name, &format!("Run task {name}."), &format!("task:{name}"));
    let done = |at, name: &str, ok: bool| {
        entry(
            "task.done",
            "mission/m1",
            at,
            json!({"name": name, "ok": ok}),
        )
    };
    let state = scenario(
        source,
        &[
            (
                entry(
                    "plan",
                    "mission/m1",
                    1,
                    json!({"tasks": {"a": [], "b": ["a"], "c": ["a"], "d": ["b", "c"], "e": ["d"]}}),
                ),
                json!([run("a")]),
            ),
            (done(2, "a", true), json!([run("b"), run("c")])),
            (done(3, "b", false), json!([])),
            (
                done(4, "c", true),
                json!([notify("a:ok b:failed c:ok d:skipped e:skipped")]),
            ),
        ],
    );
    assert_eq!(state["status"]["e"], json!("skipped"));
    scenario(
        source,
        &[(
            entry(
                "plan",
                "mission/m1",
                1,
                json!({"tasks": {"x": ["y"], "y": ["z"], "z": ["x"]}}),
            ),
            json!([{"command": "decision.ask@1", "args": {"question": "The plan has a cycle: x -> y -> z -> x.", "choices": ["fix", "end"]}}]),
        )],
    );
}

fn documented_example(heading: &str) -> String {
    let doc = include_str!("../../../../docs/programs.md").replace("\r\n", "\n");
    let section = doc
        .split_once(&format!("### {heading}\n"))
        .unwrap_or_else(|| panic!("missing example: {heading}"))
        .1
        .split("\n#")
        .next()
        .unwrap();
    let (_, body) = section.split_once("```js\n").expect("JavaScript example");
    body.split_once("\n```")
        .expect("end of example")
        .0
        .to_owned()
}

#[test]
fn the_documented_exit_status_example_runs_as_written() {
    check_exit_notifications(&documented_example("Report the exit status"));
}

#[test]
fn the_documented_example_runs_as_written() {
    let state = scenario(
        &documented_example("Count completed sessions"),
        &[
            (
                entry("session.started", "session/a", 1, json!({})),
                json!([]),
            ),
            (
                entry("session.ended", "session/a", 2, json!({"exit_code": 0})),
                json!([notify("Sessions ended so far: 1.")]),
            ),
            (
                entry("session.ended", "session/b", 3, json!({"exit_code": 2})),
                json!([notify("Sessions ended so far: 2.")]),
            ),
        ],
    );
    assert_eq!(state, json!({"ended": 2}));
}
