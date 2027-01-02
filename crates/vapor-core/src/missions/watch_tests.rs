// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.turn] A wake survives a restart and belongs to one version of a watch.
use super::*;
use vapor_proto::watches::Rule;

fn timer(key: &str, secs: Secs) -> Act {
    Act::Wait {
        rule: Box::new(Rule {
            key: key.into(),
            after_secs: secs,
            ..Default::default()
        }),
    }
}

#[test]
fn quiet_judgment_preserves_an_earlier_check_and_the_original_cadence() {
    let mut b = Bed::new();
    b.mission.run_at = Some(T0 + 120);
    b.mission.every_secs = Some(HOUR);
    b.manager.plan.judge = true;
    b.wait(120);
    assert!(b.manager.wake.judging);
    b.answer(b.now + 900, false, vec![]);
    assert_eq!(b.mission.check_at, Some(b.now + 900));
    assert_eq!(b.mission.run_at, Some(T0 + 120 + HOUR));
    b.wait(900);
    assert!(b.manager.wake.judging);
    assert_eq!(b.turn().model, Family::Sonnet);
}

#[test]
fn a_timer_survives_reload_and_prevents_premature_completion() {
    let mut b = Bed::new();
    b.mission.auto_stop = Some(Default::default());
    b.wait(120);
    b.answer(b.now + DAY, true, vec![timer("inspect", 120)]);
    assert!(!b.mission.done);
    assert_eq!(b.mission.check_at, Some(b.now + 120));
    assert!(b.manager.turn.is_none());
    assert!(b.manager.json().contains("\"watched\""));
    b.wait(119);
    assert!(b.manager.turn.is_none());
    b.wait(1);
    assert!(b.turn().why.contains("inspect"));
    b.answer(b.now + DAY, true, vec![]);
    assert_eq!(b.mission.status, Status::Paused);
}

use crate::contracts::Sample;
use vapor_proto::watches::{Kind, Source, Test, Watches};

fn watched(kind: Kind, test: Test, once: bool, rule: Rule) -> Bed {
    let mut b = Bed::new();
    let source = Source {
        kind,
        test,
        target: if kind == Kind::Signal {
            String::new()
        } else {
            "status".into()
        },
        value: String::new(),
        pointer: String::new(),
        sha256: String::new(),
    };
    let mut cfg = Watches {
        sources: BTreeMap::from([("build".into(), source)]),
        ..Watches::default()
    };
    if once {
        cfg.wait.push(rule)
    } else {
        cfg.watch.push(rule)
    }
    b.manager.plan.watches = Some(Box::new(cfg));
    b.look();
    b
}

fn on_build() -> Rule {
    Rule {
        key: "inspect".into(),
        any: vec!["build".into()],
        ..Default::default()
    }
}

fn observation(matched: Option<bool>, stamp: &str) -> Sample {
    Sample {
        matched,
        stamp: stamp.into(),
        summary: "Current state".into(),
        cursor: Some(stamp.into()),
    }
}

fn report(b: &mut Bed, seconds: Secs, sample: Sample) {
    b.now += seconds;
    let samples = BTreeMap::from([("build".into(), sample)]);
    let rev = b.mission.revision;
    let key = b.view().watch_due().unwrap();
    let step = b.view().sampled(rev, &key, &samples).unwrap();
    b.store(step);
    assert!(b.view().sampled(rev, &key, &samples).is_none());
    b.look();
}

#[test]
fn a_gap_restarts_the_hold_without_erasing_a_change_or_replaying_it_twice() {
    // [missions.wait] [missions.turn] A poll from before the gap cannot end the new hold.
    let mut b = watched(
        Kind::File,
        Test::Changed,
        false,
        Rule {
            for_secs: 120,
            debounce_secs: 60,
            cooldown_secs: 300,
            ..on_build()
        },
    );
    report(&mut b, 0, observation(Some(true), "a"));
    report(&mut b, 60, observation(Some(true), "b"));
    let revision = b.mission.revision;
    report(&mut b, 60, observation(None, ""));
    // Wait until the same rule is due again. The revision must be the
    // only reason for rejecting this batch.
    b.now += 60;
    let late = BTreeMap::from([("build".into(), observation(Some(true), "late"))]);
    assert_ne!(revision, b.mission.revision);
    assert!(
        b.view()
            .sampled(b.mission.revision, "inspect", &late)
            .is_some()
    );
    assert!(b.view().sampled(revision, "inspect", &late).is_none());
    for elapsed in [0, 60] {
        report(&mut b, elapsed, observation(Some(true), "b"));
        assert!(b.manager.turn.is_none());
    }
    report(&mut b, 60, observation(Some(true), "b"));
    assert!(b.turn().why.contains("inspect"));
    b.answer(b.now + DAY, false, vec![]);
    for _ in 0..4 {
        report(&mut b, 60, observation(Some(true), "c"));
        assert!(b.manager.turn.is_none());
    }
    report(&mut b, 60, observation(Some(true), "c"));
    assert!(b.turn().why.contains("inspect"));
    b.answer(b.now + DAY, false, vec![]);
    report(&mut b, 360, observation(Some(true), "c"));
    assert!(b.manager.turn.is_none());
}

#[test]
fn an_initial_watch_stays_quiet_then_fires_only_on_a_distinct_edge() {
    let mut b = watched(Kind::File, Test::Ready, false, on_build());
    report(&mut b, 0, observation(Some(false), "0"));
    report(&mut b, 180, observation(Some(false), "0"));
    assert!(b.manager.turn.is_none());
    report(&mut b, 60, observation(Some(true), "1"));
    assert!(b.turn().why.contains("inspect"));
    b.answer(b.now + DAY, false, vec![]);
    report(&mut b, 60, observation(None, ""));
    assert_eq!(b.manager.watches.cursor("inspect", "build"), Some("1"));
    report(&mut b, 60, observation(Some(true), "1"));
    assert!(b.manager.turn.is_none());
    report(&mut b, 60, observation(Some(false), "0"));
    report(&mut b, 60, observation(Some(true), "2"));
    assert!(b.turn().why.contains("inspect"));
}

#[test]
fn changed_requires_a_baseline_and_rebinding_fences_old_polls() {
    let mut b = watched(Kind::File, Test::Changed, true, on_build());
    report(&mut b, 0, observation(Some(true), "v1"));
    assert!(b.manager.turn.is_none());
    b.now += 60;
    let rev = b.mission.revision;
    b.act(Author::Chat, timer("inspect", 180)).unwrap();
    let batch = BTreeMap::from([("build".into(), observation(Some(true), "v2"))]);
    assert!(b.view().sampled(rev, "inspect", &batch).is_none());
    b.wait(120);
    assert!(b.manager.turn.is_none());
    b.act(
        Author::Chat,
        Act::Cancel {
            key: "inspect".into(),
        },
    )
    .unwrap();
    b.wait(120);
    assert!(b.manager.watches.rule("inspect").is_none());
}

#[test]
fn signals_cannot_come_from_the_manager_or_repeat_after_restart() {
    let mut b = watched(Kind::Signal, Test::Ready, false, on_build());
    let signal = Act::Signal {
        name: "build".into(),
        key: "job-a".into(),
    };
    assert!(b.act(Author::Manager, signal.clone()).is_err());
    assert!(b.act(Author::Worker, timer("wrong", 60)).is_err());
    b.act(Author::Worker, signal.clone()).unwrap();
    b.wait(WRITING);
    assert!(b.turn().why.contains("inspect"));
    b.answer(b.now + DAY, false, vec![]);
    b.wait(60);
    let _ = b.act(Author::Worker, signal);
    assert!(b.manager.turn.is_none());
    b.act(
        Author::Person,
        Act::Signal {
            name: "build".into(),
            key: "job-b".into(),
        },
    )
    .unwrap();
    b.wait(WRITING);
    assert!(b.manager.turn.is_some());
}

#[test]
fn reopening_a_watch_only_recovers_an_explicit_chat() {
    let mut b = watched(Kind::File, Test::Ready, true, on_build());
    b.mission.chat = None;
    b.set(Status::Archived);
    b.set(Status::Active);
    assert!(b.todo().is_empty());
    b.mission.chat = Some(CHAT.into());
    b.look();
    b.does(CHAT, crashed());
    b.look();
    assert_eq!(b.todo(), [open_chat("m-1-chat-2", Some(CHAT))]);
}

#[test]
fn a_wait_records_the_basis_for_a_match_without_a_private_cursor() {
    let mut b = watched(Kind::File, Test::Ready, true, on_build());
    report(&mut b, 0, observation(Some(true), "opaque-cursor"));
    assert!(b.manager.watches.rule("inspect").is_none());
    assert!(
        b.log
            .iter()
            .any(|e| e.text.contains("build") && e.text.contains("Current state"))
    );
    assert!(!b.log.iter().any(|e| e.text.contains("opaque-cursor")));
}

#[test]
fn a_pulse_survives_a_quiet_poll_during_debounce() {
    let mut b = watched(
        Kind::Event,
        Test::Ready,
        false,
        Rule {
            debounce_secs: 60,
            ..on_build()
        },
    );
    report(&mut b, 0, observation(Some(true), "42"));
    assert!(b.manager.turn.is_none());
    report(&mut b, MINUTE, observation(Some(false), "43"));
    assert!(b.turn().why.contains("inspect"));
    b.answer(b.now + DAY, false, vec![]);
    report(&mut b, MINUTE, observation(Some(true), "42"));
    assert!(b.manager.turn.is_none());
}

fn track(state: &str, evidence: &str) -> Act {
    Act::Track {
        key: "publish".into(),
        state: state.into(),
        evidence: evidence.into(),
        next: "Read the remote tag.".into(),
    }
}

// [missions.recover] A worker's obstacle belongs to the manager. An
// unrelated long timer must not postpone investigation for a year.
#[test]
fn mission_summary_keeps_responsibility_for_an_obstacle_with_the_manager() {
    for state in ["blocked", "uncertain", "working"] {
        let mut b = Bed::new();
        b.wait(120);
        b.answer(
            b.now + 90 * DAY,
            false,
            vec![
                timer("release", 120 * DAY),
                track(state, "Waiting for evidence."),
            ],
        );
        let review = if state == "working" { 90 * DAY } else { DAY };
        assert_eq!(b.mission.status, Status::Active);
        assert_eq!(b.mission.check_at, Some(b.now + review), "{state}");
        assert!(b.manager.turn.is_none());
        b.wait(review - 1);
        assert!(b.manager.turn.is_none());
        b.wait(1);
        assert!(b.manager.turn.is_some());
        assert!(b.manager.watches.rule("release").is_some());
    }
}

// [missions.recover] A scheduled worker and the manager can both be due.
#[test]
fn mission_summary_preserves_a_follow_up_at_the_exact_worker_tick() {
    for late in [0, 120] {
        let mut b = Bed::new();
        b.wait(120);
        let due = b.now + DAY;
        b.mission.run_at = Some(due);
        b.mission.every_secs = Some(14 * DAY);
        b.answer(
            b.now + 90 * DAY,
            false,
            vec![track("blocked", "Needs verification.")],
        );
        assert_eq!(b.manager.look_at, Some(due));
        b.wait(DAY + late);
        assert_eq!(b.mission.run_at, Some(due + 14 * DAY));
        assert_eq!(b.manager.workers.iter().filter(|w| w.scheduled).count(), 1);
        assert!(b.manager.turn.is_some(), "late by {late}");
    }
}

// [missions.recover] A persisted wait from an older release can extend
// beyond the current investigation limit. Keep healthy waits intact.
#[test]
fn mission_summary_preserves_long_healthy_waits_on_restore_only() {
    for state in ["blocked", "working"] {
        let mut b = Bed::new();
        b.wait(120);
        b.answer(
            b.now + 90 * DAY,
            false,
            vec![
                timer("later", 90 * DAY),
                track(state, "Verify the release."),
            ],
        );
        b.manager.look_at = Some(b.now + 90 * DAY);
        b.manager.watches.quiet = true;
        b.manager = Manager::decode(&b.manager.json()).unwrap();
        b.look();
        if state == "blocked" {
            assert_eq!(b.mission.check_at, Some(b.now + DAY));
            b.wait(DAY);
            assert!(b.manager.turn.is_some());
        } else {
            assert_eq!(b.mission.check_at, Some(b.now + 90 * DAY));
        }
    }
}

// [missions.wait] [missions.recover] An external wait can resolve an
// uncertain effect. Keep the automatic investigation bounded even when
// nothing matches, and never delay an explicit check or a fresh result.
#[test]
fn mission_summary_keeps_a_fixed_deadline_while_an_external_wait_collects_evidence() {
    for wake in ["check", "match", "timeout", "deadline"] {
        let mut rule = on_build();
        if wake == "timeout" {
            rule.after_secs = 2 * HOUR;
        }
        let mut b = watched(Kind::File, Test::Ready, true, rule);
        let by = b.now + DAY;
        b.act(Author::Chat, track("uncertain", "Verify the upload."))
            .unwrap();
        report(&mut b, 0, observation(Some(false), "start"));
        assert_eq!(b.manager.look_at, Some(by));
        report(&mut b, HOUR, observation(Some(false), "again"));
        b.act(
            Author::Chat,
            Act::Track {
                key: "second".into(),
                state: "blocked".into(),
                evidence: "Build unavailable.".into(),
                next: "Check the runner.".into(),
            },
        )
        .unwrap();
        b.manager = Manager::decode(&b.manager.json()).unwrap();
        b.wait(MINUTE);
        assert_eq!(b.manager.look_at, Some(by));
        assert_eq!(b.manager.turns, 0);
        match wake {
            "check" => {
                b.manager.request_check(&b.mission, b.now);
                b.mission.check_at = Some(b.now);
                b.mission.revision += 1;
                b.look();
            }
            "match" => report(&mut b, HOUR, observation(Some(true), "received")),
            "timeout" => b.wait(HOUR - MINUTE),
            _ => {
                let left = by - b.now;
                report(&mut b, left - 1, observation(Some(false), "still waiting"));
                assert_eq!(b.manager.turns, 0);
                assert_eq!(b.mission.check_at, Some(by));
                b.wait(1);
            }
        }
        assert_eq!(b.manager.turns, 1, "{wake}");
        assert!(b.manager.turn.is_some(), "{wake}");
        assert_eq!(
            b.manager.watches.rule("inspect").is_some(),
            matches!(wake, "check" | "deadline")
        );
    }
}

// [missions.wait] A timer can precede the first turn. It must not put an
// outstanding request to investigate back to sleep.
#[test]
fn mission_summary_preserves_a_chat_follow_up_beside_the_first_timer() {
    for first in [true, false] {
        let mut b = Bed::new();
        let mut actions = [
            track("uncertain", "Check the receipt."),
            timer("later", 90 * DAY),
        ];
        if !first {
            actions.reverse();
        }
        for act in actions {
            b.act(Author::Chat, act).unwrap();
        }
        assert_eq!(b.mission.check_at, Some(b.now + WRITING));
        b.wait(WRITING);
        assert!(b.manager.turn.is_some());
        assert!(b.manager.watches.rule("later").is_some());
    }
}

#[test]
fn mission_summary_distinguishes_a_stall_from_an_unrelated_edit() {
    let mut b = Bed::new();
    b.wait(120);
    b.answer(b.now + 300, false, vec![track("working", "Build queued.")]);
    for unchanged in 1..=2 {
        b.wait(300);
        b.answer(b.now + 300, false, vec![]);
        let shown = summary(&b.mission, &b.manager, MissionState::Resting, false, &[]);
        assert_eq!(
            shown.activity,
            (unchanged == 2).then_some(MissionActivity::ManagerReview)
        );
    }
    let due = b.manager.check_at;
    b.act(
        Author::Chat,
        Act::Track {
            key: "guide".into(),
            state: "open".into(),
            evidence: "Draft available.".into(),
            next: "Read it.".into(),
        },
    )
    .unwrap();
    assert_eq!(b.manager.check_at, due);
    b.act(Author::Chat, track("blocked", "Build failed."))
        .unwrap();
    // Group adjacent chat edits before starting the follow-up.
    assert_eq!(b.manager.check_at, Some(b.now + WRITING));
    b.wait(WRITING - 1);
    assert!(b.manager.turn.is_none());
    b.wait(1);
    assert!(b.manager.turn.is_some());
}

#[test]
fn mission_summary_a_quiet_judgment_rechecks_a_stall_without_moving_the_schedule() {
    let mut b = Bed::new();
    let first = T0 + 120;
    b.mission.run_at = Some(first);
    b.mission.every_secs = Some(14 * DAY);
    b.manager.plan.judge = true;
    b.wait(120);
    b.answer(
        b.now + 300,
        false,
        vec![track("blocked", "Build needs verification.")],
    );
    let run = first + 14 * DAY;
    assert_eq!(b.mission.run_at, Some(run));
    b.wait(300);
    assert!(b.manager.turn.is_some());
    b.answer(b.now + 90 * DAY, false, vec![]);
    assert_eq!(b.mission.run_at, Some(run));
    assert_eq!(b.mission.check_at, Some(b.now + DAY));
}

#[test]
fn uncertainty_survives_ignored_turns_and_requires_a_disposition() {
    let mut b = Bed::new();
    b.wait(120);
    b.answer(
        b.now + 300,
        true,
        vec![track("uncertain", "The reply was lost.")],
    );
    assert!(!b.mission.done);
    assert!(b.manager.json().contains("\"watched\""));
    for n in 1..=2 {
        b.wait(300);
        b.answer(b.now + 300, true, vec![]);
        assert!(!b.mission.done);
        assert_eq!(b.manager.watches.objectives["publish"].unchanged, n);
    }
    b.wait(300);
    b.answer(b.now + 300, true, vec![track("done", "Tag verified.")]);
    assert_eq!(b.manager.watches.objectives["publish"].unchanged, 0);
    assert!(b.mission.done);
}

#[test]
fn an_unchanged_event_is_not_consumed_again_on_a_rule_edit() {
    let mut b = watched(Kind::Event, Test::Ready, false, on_build());
    report(&mut b, 60, observation(Some(true), "55"));
    b.answer(b.now + DAY, false, vec![]);
    b.act(
        Author::Chat,
        Act::Watch {
            rule: Box::new(Rule {
                every_secs: 300,
                reason: "Track the new batch.".into(),
                ..on_build()
            }),
        },
    )
    .unwrap();
    assert_eq!(b.manager.watches.cursor("inspect", "build"), Some("55"));
    report(&mut b, 300, observation(Some(true), "55"));
    assert!(b.manager.turn.is_none());
}

#[test]
fn mixed_rules_retain_a_pulse_across_an_unknown_and_a_false_gate() {
    let mut b = watched(Kind::Event, Test::Ready, true, on_build());
    let sources = &mut b.manager.plan.watches.as_mut().unwrap().sources;
    let mut file = sources["build"].clone();
    file.kind = Kind::File;
    sources.insert("check".into(), file);
    b.act(
        Author::Chat,
        Act::Wait {
            rule: Box::new(Rule {
                all: vec!["check".into()],
                ..on_build()
            }),
        },
    )
    .unwrap();
    for (event, gate) in [(true, None), (false, Some(false)), (false, Some(true))] {
        b.now += MINUTE;
        assert!(b.manager.turn.is_none());
        let mut pulse = observation(Some(event), "56");
        pulse.summary = if event {
            "Tests passed."
        } else {
            "No new event."
        }
        .into();
        let samples = BTreeMap::from([
            ("build".into(), pulse),
            ("check".into(), observation(gate, "ok")),
        ]);
        let step = b
            .view()
            .sampled(b.mission.revision, "inspect", &samples)
            .unwrap();
        b.store(step);
        b.look();
    }
    let reason = &b.turn().why;
    assert!(
        reason.contains("Tests passed.") && !reason.contains(".."),
        "{reason}"
    );
    assert!(reason.contains("check (matched)"), "{reason}");
}

#[test]
fn a_long_timer_prevents_daily_model_calls() {
    let mut b = Bed::new();
    b.wait(120);
    b.answer(b.now + 29 * DAY, false, vec![timer("monthly", 28 * DAY)]);
    assert_eq!(b.mission.check_at, Some(b.now + 28 * DAY));
    b.wait(27 * DAY);
    assert!(b.manager.turn.is_none());
    b.wait(DAY);
    assert!(b.turn().why.contains("monthly"));
}

#[test]
fn deadline_pause_resume_and_a_late_result_cannot_change_a_wait() {
    let mut b = watched(Kind::File, Test::Ready, true, on_build());
    let rev = b.mission.revision;
    let samples = BTreeMap::from([("build".into(), observation(Some(true), "pass"))]);
    b.set(Status::Paused);
    assert!(b.view().watch_due().is_none());
    b.set(Status::Active);
    assert!(b.view().sampled(rev, "inspect", &samples).is_none());
    b.manager.plan.report_at = Some(b.now + 60);
    b.now += 60;
    assert!(
        b.view()
            .sampled(b.mission.revision, "inspect", &samples)
            .is_none()
    );
    b.look();
    assert_eq!(b.mission.status, Status::Paused);
    assert!(!b.mission.done);
    assert!(b.manager.watches.rule("inspect").is_some());
}

// [missions.reads-only]
#[test]
fn a_failed_connection_explains_the_wait_and_calls_the_manager_before_recovery() {
    for kind in [Kind::Http, Kind::Command] {
        let mut b = watched(kind, Test::Ready, true, on_build());
        let watches = b.manager.plan.watches.as_mut().unwrap();
        let source = watches.sources.get_mut("build").unwrap();
        if kind == Kind::Http {
            source.target = "https://example.org/check".into();
        } else {
            source.target = "check.sh".into();
            source.sha256 = "a".repeat(64);
        }
        source.check().unwrap();
        for count in 1..=3 {
            assert!(b.manager.turn.is_none());
            let mut failed = observation(None, "");
            failed.summary = "Could not connect through the HTTPS proxy.".into();
            report(&mut b, MINUTE, failed);
            let rule = &b.manager.watches.rules["inspect"];
            assert_eq!(rule.failures, count);
            assert_eq!(
                rule.message,
                "Waiting for build. Could not connect through the HTTPS proxy."
            );
        }
        assert!(b.turn().why.contains("needs diagnosis"));
        assert!(b.turn().why.contains("HTTPS proxy"));
        b.answer(b.now + DAY, false, vec![]);
        let mut ready = observation(Some(false), "v1");
        ready.summary = "private output".into();
        report(&mut b, MINUTE, ready);
        let rule = &b.manager.watches.rules["inspect"];
        assert_eq!(rule.failures, 0);
        assert!(!rule.message.contains("proxy") && !rule.message.contains("private output"));
        report(&mut b, MINUTE, observation(Some(true), "v2"));
        assert!(b.turn().why.contains("matched"));
        assert!(b.manager.watches.rule("inspect").is_none());
    }
}

#[test]
fn failures_can_call_for_diagnosis_without_consuming_a_wait() {
    let mut b = watched(Kind::Event, Test::Ready, true, on_build());
    for n in 1..=3 {
        assert!(b.manager.turn.is_none());
        report(&mut b, MINUTE, observation(None, &n.to_string()));
    }
    assert!(b.turn().why.contains("needs diagnosis"));
    assert_eq!(b.manager.watches.cursor("inspect", "build"), Some("3"));
    b.answer(b.now + DAY, false, vec![]);
    report(&mut b, MINUTE, observation(None, "4"));
    assert!(b.manager.turn.is_none());
    report(&mut b, MINUTE, observation(Some(true), "5"));
    assert!(b.turn().why.contains("matched"));
    assert!(b.manager.watches.rule("inspect").is_none());
}

#[test]
fn a_missing_check_cannot_prove_absence() {
    let mut b = watched(
        Kind::File,
        Test::Ready,
        false,
        Rule {
            absent_secs: 120,
            ..on_build()
        },
    );
    for found in [Some(true), Some(false), None, Some(false)] {
        report(&mut b, MINUTE, observation(found, "1"));
        assert!(b.manager.turn.is_none());
    }
    report(&mut b, MINUTE, observation(Some(false), "1"));
    assert!(b.turn().why.contains("missed its heartbeat"));
    b.answer(b.now + DAY, false, vec![]);
    report(&mut b, MINUTE, observation(Some(false), "1"));
    assert!(b.manager.turn.is_none());
}

#[test]
fn a_timeout_bypasses_a_false_gate_and_expiry_retires_a_recurring_rule() {
    let mut b = watched(
        Kind::File,
        Test::Ready,
        false,
        Rule {
            after_secs: 120,
            until: T0 + 180,
            ..on_build()
        },
    );
    report(&mut b, MINUTE, observation(Some(false), "n"));
    b.wait(MINUTE);
    assert!(b.turn().why.contains("timed out without a result"));
    assert!(b.turn().why.contains("build (no match)"));
    b.answer(b.now + DAY, false, vec![]);
    b.wait(MINUTE);
    assert!(b.turn().why.contains("expired without a result"));
    assert!(b.manager.watches.rule("inspect").is_none());
}

#[test]
fn a_changed_stamp_survives_cooldown_and_a_missing_sample() {
    let mut b = watched(
        Kind::File,
        Test::Changed,
        false,
        Rule {
            cooldown_secs: 180,
            ..on_build()
        },
    );
    report(&mut b, MINUTE, observation(Some(false), "first"));
    assert!(b.manager.turn.is_none());
    report(&mut b, MINUTE, observation(Some(true), "second"));
    assert!(b.turn().why.contains("matched"));
    b.answer(b.now + DAY, false, vec![]);
    report(&mut b, MINUTE, observation(Some(true), "third"));
    assert!(b.manager.turn.is_none());
    report(&mut b, MINUTE, observation(None, ""));
    assert!(b.manager.turn.is_none());
    report(&mut b, MINUTE, observation(Some(true), "third"));
    assert!(b.turn().why.contains("matched"));
}

#[test]
fn maintain_continues_after_a_repair_and_an_unknown_source_is_rejected() {
    let mut b = watched(Kind::File, Test::Ready, false, on_build());
    b.manager.plan.watches.as_mut().unwrap().maintain = true;
    report(&mut b, 60, observation(Some(true), "pass"));
    b.answer(b.now + DAY, true, vec![]);
    assert!(!b.mission.done);
    assert!(b.mission.status_line.contains("continues monitoring"));
    assert!(
        b.act(
            Author::Chat,
            Act::Watch {
                rule: Box::new(Rule {
                    any: vec!["other".into()],
                    ..on_build()
                })
            }
        )
        .is_err()
    );
    assert_eq!(b.manager.watches.rule("inspect"), Some(&on_build()));
    assert!(b.act(Author::Person, timer("a", 59)).is_err());
    assert!(b.act(Author::Person, track("assumed", "probably")).is_err());
    assert!(
        b.act(Author::Worker, track("done", "worker report"))
            .is_err()
    );
    assert!(
        b.act(
            Author::Mission("other".into()),
            Act::Signal {
                name: "build".into(),
                key: "key".into()
            }
        )
        .is_err()
    );
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(48))]
    #[test]
    fn no_level_matching_twice_without_a_known_false_in_between(
        reports in proptest::collection::vec(proptest::option::of(proptest::bool::ANY),1..8)
    ) {
        let mut b=watched(Kind::File,Test::Ready,false,on_build());
        let mut ready=false;
        for matched in reports {
            let expected=matches!(matched,Some(true)) && !ready;
            if let Some(level)=matched {ready=level;}
            let before=b.log.len();
            report(&mut b, MINUTE, observation(matched,"stable"));
            let matched=b.log[before..].iter().any(|e|e.text.starts_with("Watch inspect matched."));
            proptest::prop_assert_eq!(matched,expected);
            if b.manager.turn.is_some() { b.answer(b.now+DAY,false,vec![]); }
        }
    }
}

#[test]
fn a_signal_delivered_before_the_final_answer_wins_even_before_the_next_poll() {
    let mut b = watched(Kind::Signal, Test::Ready, false, on_build());
    b.mission.auto_stop = Some(Default::default());
    b.write(Author::Person, EntryKind::Message, "Check the queue.");
    b.wait(WRITING);
    let old = b.turn().id;
    let (step, _) = b
        .view()
        .act(
            &Author::Worker,
            &Act::Signal {
                name: "build".into(),
                key: "job-3".into(),
            },
        )
        .unwrap();
    b.store(step);
    let obsolete = ManagerAnswer {
        totals: Some(Default::default()),
        done: true,
        status: "No report received.".into(),
        next_check: String::new(),
        actions: vec![],
    };
    if let Some(step) = b.view().ended(old, Outcome::Answer(obsolete, b.now + DAY)) {
        b.store(step);
    }
    b.seen.turn = None;
    b.look();
    assert_eq!(b.mission.status, Status::Active);
    assert!(!b.mission.done);
    assert_ne!(b.turn().id, old);
    assert!(b.turn().why.contains("inspect"));
}

#[test]
fn an_early_timer_on_an_unplanned_mission_defers_the_first_review() {
    let mut b = Bed::new();
    b.act(Author::Person, timer("review", 3600)).unwrap();
    b.wait(1800);
    assert!(b.manager.turn.is_none());
    assert_eq!(b.mission.check_at, Some(T0 + 3600));
    b.wait(1800);
    assert!(b.turn().why.contains("review"));
}

// [missions.stop] A saved progress report is not a worker finishing a task.
#[test]
fn resume_after_report_keeps_a_quiet_wait_until_the_timer_or_a_worker_result() {
    for worker in [false, true] {
        let mut b = Bed::new();
        b.manager.plan.watches = Some(Box::new(Watches {
            wait: vec![Rule {
                key: "inspect".into(),
                after_secs: HOUR,
                ..Default::default()
            }],
            ..Default::default()
        }));
        b.manager.plan.report_at = Some(T0 + 5 * MINUTE);
        b.wait(MINUTE);
        b.wait(4 * MINUTE);
        assert_eq!(b.mission.status, Status::Paused);
        assert_eq!(b.count(EntryKind::Result), 1);
        b.manager.plan.report_at = None;
        b.manager.wake.reported_at = None;
        b.manager.look_at = None;
        b.now += MINUTE;
        if worker {
            b.write_about(
                Author::Worker,
                EntryKind::Result,
                "Build passed.",
                Some(W1.into()),
            );
        }
        b.set(Status::Active);
        if worker {
            // The person's resume note gets the usual writing interval.
            assert_eq!(b.mission.check_at, Some(b.now + WRITING));
            b.wait(WRITING);
            assert_eq!(b.manager.turns, 1);
        } else {
            assert_eq!(b.manager.turns, 0);
            assert_eq!(b.mission.check_at, Some(T0 + HOUR));
            b.wait(HOUR - 6 * MINUTE);
            assert!(b.turn().why.contains("inspect"));
        }
    }
}

// [missions.chat] Check now moves the check without writing a log entry.
#[test]
fn check_now_wakes_a_quiet_mission_without_moving_its_timer() {
    let mut b = Bed::new();
    b.manager.plan.watches = Some(Box::new(Watches {
        watch: vec![Rule {
            key: "hourly".into(),
            after_secs: HOUR,
            ..Default::default()
        }],
        ..Default::default()
    }));
    b.mission.read_to = b.mission.last_line;
    b.wait(MINUTE);
    assert!(b.manager.turn.is_none());
    assert_eq!(b.mission.check_at, Some(T0 + HOUR));
    b.manager.request_check(&b.mission, b.now);
    b.mission.check_at = Some(b.now);
    b.mission.revision += 1;
    b.look();
    assert_eq!(b.manager.turns, 1);
    b.answer(b.now + DAY, false, vec![]);
    assert_eq!(b.mission.check_at, Some(T0 + HOUR));
    b.wait(HOUR - MINUTE);
    assert!(b.turn().why.contains("hourly"));
}

// [missions.stop] A chat can accept a finding before the first timer poll.
// The initial poll must not put the requested review back to sleep.
#[test]
fn a_finding_before_the_first_poll_wakes_the_owner_and_keeps_the_timer() {
    use vapor_proto::missions::{Disposition, Priority};
    let finding = |state| Act::Finding {
        key: "upload".into(),
        priority: Some(Priority::P1),
        title: Some("Two uploads".into()),
        state,
        detail: "Check a lost reply.".into(),
    };
    for handed_off in [false, true] {
        let mut b = Bed::new();
        b.manager.plan.watches = Some(Box::new(Watches {
            watch: vec![Rule {
                key: "hourly".into(),
                after_secs: HOUR,
                ..Default::default()
            }],
            ..Default::default()
        }));
        b.mission.read_to = b.mission.last_line;
        b.now += MINUTE;
        if handed_off {
            let mut report = Bed::new();
            report.mission.id = "m-report".into();
            report
                .act(Author::Person, finding(Disposition::Reported))
                .unwrap();
            report.mission.status = Status::Paused;
            findings::take(
                &mut report.manager,
                &report.mission,
                &mut b.manager,
                &b.mission,
                None,
                &["upload".into()],
                b.now,
            )
            .unwrap();
            b.mission.check_at = Some(b.now);
            b.write(Author::Chat, EntryKind::Decision, "Accepted the upload.");
            b.look();
        } else {
            b.act(Author::Chat, finding(Disposition::Open)).unwrap();
        }
        assert_eq!(b.mission.check_at, Some(b.now + WRITING));
        b.wait(WRITING);
        assert_eq!(b.manager.turns, 1);
        b.answer(b.now + DAY, false, vec![]);
        assert_eq!(b.mission.check_at, Some(T0 + HOUR));
        b.wait(HOUR - MINUTE - WRITING);
        assert!(b.turn().why.contains("hourly"));
    }
}

#[test]
fn a_quiet_watch_leaves_the_periodic_worker_or_judgment_on_its_schedule() {
    for judge in [false, true] {
        let mut b = Bed::new();
        b.mission.run_at = Some(T0 + 600);
        b.mission.every_secs = Some(HOUR);
        b.mission.check_at = b.mission.run_at;
        b.manager.look_at = b.mission.run_at;
        b.manager.plan.judge = judge;
        b.manager.plan.watches = Some(Box::new(Watches {
            wait: vec![Rule {
                key: "later".into(),
                after_secs: DAY,
                ..Default::default()
            }],
            ..Default::default()
        }));
        b.wait(300);
        assert!(b.manager.turn.is_none());
        assert!(b.manager.workers.is_empty());
        b.wait(300);
        assert_eq!(b.mission.run_at, Some(T0 + 600 + HOUR));
        assert_eq!(b.manager.turn.is_some(), judge);
        assert_eq!(b.manager.workers.is_empty(), judge);
        assert_eq!(b.manager.wake.judging, judge);
    }
}

#[test]
fn a_chat_rebind_during_a_turn_survives_an_older_answer() {
    let mut b = Bed::new();
    b.wait(120);
    let old = b.turn().id;
    let (step, _) = b.view().act(&Author::Chat, &timer("review", 900)).unwrap();
    b.store(step);
    let obsolete = ManagerAnswer {
        totals: Some(Default::default()),
        done: false,
        status: "Earlier review.".into(),
        next_check: String::new(),
        actions: vec![timer("review", 60)],
    };
    if let Some(step) = b.view().ended(old, Outcome::Answer(obsolete, b.now + DAY)) {
        b.store(step);
    }
    assert_eq!(b.manager.watches.rule("review").unwrap().after_secs, 900);
}

#[test]
fn a_second_pulse_during_a_partial_batch_wakes_once_when_the_gate_returns() {
    let mut b = watched(Kind::Event, Test::Ready, false, on_build());
    let sources = &mut b.manager.plan.watches.as_mut().unwrap().sources;
    let mut gate = sources["build"].clone();
    gate.kind = Kind::File;
    sources.insert("check".into(), gate);
    b.act(
        Author::Chat,
        Act::Watch {
            rule: Box::new(Rule {
                all: vec!["check".into()],
                ..on_build()
            }),
        },
    )
    .unwrap();
    for (stamp, gate, fire) in [
        ("1", Some(true), true),
        ("2", None, false),
        ("", Some(true), true),
        ("", Some(true), false),
    ] {
        b.now += MINUTE;
        let samples = BTreeMap::from([
            ("build".into(), observation(Some(!stamp.is_empty()), stamp)),
            ("check".into(), observation(gate, "ok")),
        ]);
        let step = b
            .view()
            .sampled(b.mission.revision, "inspect", &samples)
            .unwrap();
        b.store(step);
        b.look();
        assert_eq!(b.manager.turn.is_some(), fire);
        if fire {
            b.answer(b.now + DAY, false, vec![]);
        }
    }
}

// [missions.stop] The daemon can reach a bound between two reads of one batch.
#[test]
fn a_late_read_cannot_cross_a_rule_timeout_expiry_or_mission_stop() {
    for (after_secs, until, stop) in [
        (MINUTE, 0, None),
        (0, T0 + MINUTE, None),
        (0, 0, Some(T0 + MINUTE)),
    ] {
        let mut b = watched(
            Kind::File,
            Test::Ready,
            true,
            Rule {
                after_secs,
                until,
                ..on_build()
            },
        );
        b.mission.auto_stop = Some(vapor_proto::missions::StopPolicy {
            max_checks: None,
            until: stop,
        });
        let revision = b.mission.revision;
        let samples = BTreeMap::from([("build".into(), observation(Some(true), "ok"))]);
        b.now += MINUTE - 1;
        assert!(b.manager.watches.accepts_sample("inspect", b.now));
        assert_eq!(b.view().watch_due().as_deref(), Some("inspect"));
        b.now += 1;
        assert_eq!(
            b.manager.watches.accepts_sample("inspect", b.now),
            stop.is_some()
        );
        assert!(b.view().watch_due().is_none());
        assert!(b.view().sampled(revision, "inspect", &samples).is_none());
        assert!(b.manager.watches.rule("inspect").is_some());
        assert!(!b.manager.watches.accepts_sample("removed", b.now));
    }
}

// [missions.stop] Local timers and remote reads share the same stop boundary.
#[test]
fn a_mission_stop_precedes_a_timer_due_at_the_same_instant() {
    let mut b = Bed::new();
    b.mission.auto_stop = Some(vapor_proto::missions::StopPolicy {
        max_checks: None,
        until: Some(T0 + MINUTE),
    });
    b.act(Author::Person, timer("review", MINUTE)).unwrap();
    b.wait(MINUTE);
    assert_eq!(b.mission.status, Status::Paused);
    assert!(b.manager.watches.rule("review").is_some());
    assert_eq!(b.manager.turns, 0);
}

// [missions.turn] If a timeout is as short as the polling interval, waiting
// another interval after every timeout would starve the observer forever.
#[test]
fn a_recurring_timeout_rearms_the_observer_immediately() {
    for every_secs in [MINUTE, 10 * MINUTE] {
        let mut b = watched(
            Kind::File,
            Test::Ready,
            false,
            Rule {
                key: "inspect".into(),
                all: vec!["build".into()],
                every_secs,
                after_secs: MINUTE,
                ..Default::default()
            },
        );
        report(&mut b, 0, observation(Some(false), "pending"));
        for ready in [false, true] {
            b.wait(MINUTE);
            assert!(b.turn().why.contains("timed out"));
            assert_eq!(b.view().watch_due().as_deref(), Some("inspect"));
            report(&mut b, 0, observation(Some(ready), "result"));
            if ready {
                assert!(b.turn().why.contains("matched"));
            }
            b.answer(b.now + DAY, false, vec![]);
            assert!(b.view().watch_due().is_none());
        }
    }
}

#[test]
fn a_repeating_timer_never_requests_a_source_read() {
    let mut b = Bed::new();
    b.act(
        Author::Person,
        Act::Watch {
            rule: Box::new(Rule {
                key: "pulse".into(),
                after_secs: 5 * MINUTE,
                ..Default::default()
            }),
        },
    )
    .unwrap();
    for _ in 0..2 {
        b.wait(5 * MINUTE);
        assert!(b.turn().why.contains("timer elapsed"));
        b.answer(b.now + DAY, false, vec![]);
        assert!(b.view().watch_due().is_none());
        assert_eq!(b.mission.check_at, Some(b.now + 5 * MINUTE));
    }
}

// [missions.turn] A completed read from the old scope is history. The key can be reused.
#[test]
fn a_prior_watch_result_cannot_wake_the_replacement_or_name_its_result() {
    let mut b = watched(Kind::File, Test::Ready, true, on_build());
    b.write(
        Author::Vapor,
        EntryKind::Message,
        "Watch inspect matched. Old run passed.",
    );
    b.manager.watches.ignore_through = b.mission.last_line;
    b.wait(120);
    assert!(b.manager.turn.is_none());
    report(&mut b, 0, observation(Some(true), "run-2"));
    assert!(b.turn().why.contains("Current state"));
    assert!(!b.turn().why.contains("Old run"));
    b.answer(b.now + DAY, false, vec![]);
    assert!(b.mission.read_to >= b.manager.watches.ignore_through);
}

#[test]
fn exact_chat_retries_are_quiet_and_controls_cannot_count_as_evidence() {
    let mut b = Bed::checked();
    for act in [
        track("done", "\x00\x1b"),
        Act::Track {
            key: "status".into(),
            state: "open".into(),
            evidence: "Needs inspection.".into(),
            next: "\x01\x02".into(),
        },
    ] {
        assert!(b.act(Author::Chat, act).is_err());
    }
    let update = track("uncertain", "Awaiting reply.");
    b.act(Author::Chat, update.clone()).unwrap();
    b.wait(MINUTE);
    let rev = b.mission.revision;
    assert_eq!(b.act(Author::Chat, update).unwrap_err(), NO_CHANGE);
    assert_eq!(b.mission.revision, rev);
    assert_eq!(b.manager.watches.objectives["publish"].unchanged, 0);
}

// [missions.reads-only] A verified SHA-256 digest can look like a token when
// separated from its label by a JSON quote. Only the script digest is exempt.
#[test]
fn a_digest_is_expected_only_in_the_dedicated_script_field() {
    let digest = "4caef3b29081713daf18a56f7a61b9ac65171e3929f890988f50e8d0e123e740";
    let mut plan: vapor_proto::watches::Watches = serde_json::from_value(serde_json::json!({
        "sources":{"probe":{"kind":"command","target":"probe.sh","sha256":digest}}
    }))
    .unwrap();
    assert!(super::super::watches::check_inputs(&plan).is_ok());
    let source = plan.sources.get_mut("probe").unwrap();
    source.test = vapor_proto::watches::Test::Eq;
    source.value = digest.into();
    assert!(super::super::watches::check_inputs(&plan).is_err());
}

// [missions.turn] Heartbeats are evidence, not edits or manager instructions.
#[test]
fn a_healthy_heartbeat_never_blocks_repairs_or_schedules_a_paid_review() {
    let mut b = watched(
        Kind::Signal,
        Test::Ready,
        false,
        Rule {
            absent_secs: 600,
            ..on_build()
        },
    );
    let beat = |i| Act::Signal {
        name: "build".into(),
        key: format!("receipt-{i}"),
    };
    let end = b.mission.last_line;
    for i in 0..120 {
        b.act(Author::Person, beat(i)).unwrap();
        b.wait(15);
        assert!(b.manager.turn.is_none());
    }
    assert_eq!(end, b.mission.last_line);
    b.write(Author::Person, EntryKind::Message, "Fix the queue.");
    b.wait(WRITING);
    let turn = b.turn().id;
    for i in 120..124 {
        b.act(Author::Person, beat(i)).unwrap();
        b.wait(15);
        assert_eq!(b.turn().id, turn);
    }
    b.answer(b.now + DAY, false, vec![]);
    b.wait(600);
    assert!(b.turn().why.contains("missed its heartbeat"));
}

// A drained plan carries only a log boundary. No authority survives.
#[test]
fn removing_a_plan_serializes_the_observation_cutoff_without_authority() {
    let mut b = Bed::new();
    b.manager.watches.ignore_through = 42;
    let value = serde_json::to_value(&b.manager).unwrap();
    assert_eq!(value["watches"]["ignore_through"], 42);
    assert_eq!(value["turns"], b.manager.turns);
    let read = Manager::decode(&value.to_string()).unwrap();
    assert_eq!(read.watches.ignore_through, 42);
}
