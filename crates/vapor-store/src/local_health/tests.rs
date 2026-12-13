// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture(std::path::PathBuf);

impl Fixture {
    fn new() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        Self(std::env::temp_dir().join(format!(
            "vapor-health-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        )))
    }
    fn health(&self) -> Development {
        Development::in_state(&self.0)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// spec[verify health.measurement.content]
#[test]
fn sample_tag_precedes_the_numbers_and_unknown_content_is_rejected() {
    let sample = Sample::Generation {
        output_tokens: 17,
        generation_ms: 920,
    };
    let encoded = serde_json::to_string(&sample).unwrap();
    assert_eq!(
        encoded,
        r#"{"generation":{"output_tokens":17,"generation_ms":920}}"#
    );
    assert_eq!(serde_json::from_str::<Sample>(&encoded).unwrap(), sample);
    for invalid in [
        r#"{"generation":{"output_tokens":17,"generation_ms":920,"reply":"private"}}"#,
        r#"{"generation":{"output_tokens":17,"generation_ms":920},"unknown":{"value":0}}"#,
        r#"{"unknown":{}}"#,
    ] {
        assert!(serde_json::from_str::<Sample>(invalid).is_err());
    }
}

// spec[verify health.sample.evidence]
#[test]
fn simultaneous_completions_from_one_host_keep_each_result() {
    let fixture = Fixture::new();
    let host = fixture.health();
    host.configure(true).unwrap();
    let permit = host.permit().unwrap();
    let start = std::sync::Barrier::new(8);
    std::thread::scope(|threads| {
        for _ in 0..8 {
            threads.spawn(|| {
                start.wait();
                permit.record(context(), switch(SwitchOutcome::Continued, 21), None);
            });
        }
    });
    assert_eq!(host.report(context()).unwrap().current.observations, 8);
}

fn context() -> Scope<'static> {
    Scope {
        session: Some("personal-session"),
        mission: Some("personal-mission"),
        harness: Some("personal-account"),
        model: Some("personal-model"),
        ..Scope::default()
    }
}

fn switch(outcome: SwitchOutcome, ms: u64) -> Sample {
    Sample::Switch {
        outcome,
        elapsed_ms: ms,
        selection_ms: Some(4),
        preparation_ms: None,
        admission_ms: Some(13),
        attempts: 1,
    }
}

#[test]
fn disabled_capture_and_report_leave_no_file_and_disable_closes_open_writers() {
    let fixture = Fixture::new();
    let health = fixture.health();
    assert!(!health.report(context()).unwrap().enabled);
    assert!(health.writer().unwrap().is_none());
    assert!(!fixture.0.exists());
    health.configure(true).unwrap();
    let writer = health.writer().unwrap().unwrap();
    let sample = switch(SwitchOutcome::Continued, 21);
    assert!(writer.append(context(), &sample, None, "1", 100).unwrap());
    health.configure(true).unwrap();
    assert_eq!(
        health
            .read(context(), "1", 110)
            .unwrap()
            .current
            .observations,
        1
    );
    health.configure(false).unwrap();
    assert!(!writer.append(context(), &sample, None, "1", 120).unwrap());
    health.configure(true).unwrap();
    assert!(!writer.append(context(), &sample, None, "1", 125).unwrap());
    assert_eq!(
        health
            .read(context(), "1", 130)
            .unwrap()
            .current
            .observations,
        0
    );
}

#[test]
fn local_ids_are_scoped_and_never_written_or_printed() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let writer = health.writer().unwrap().unwrap();
    writer
        .append(
            context(),
            &switch(SwitchOutcome::Failed, 6),
            Some("private-operation"),
            "dev",
            100,
        )
        .unwrap();
    let all = health.read(Scope::default(), "dev", 101).unwrap();
    assert_eq!(all.current.observations, 1);
    for missing in [
        Scope {
            session: Some("else"),
            ..context()
        },
        Scope {
            mission: Some("else"),
            ..context()
        },
        Scope {
            harness: Some("else"),
            ..context()
        },
        Scope {
            model: Some("else"),
            ..context()
        },
        Scope {
            client: Some("else"),
            ..context()
        },
    ] {
        assert_eq!(
            health
                .read(missing, "dev", 101)
                .unwrap()
                .current
                .observations,
            0
        );
    }
    let json = serde_json::to_string(&all).unwrap();
    assert!(!json.contains("personal-"));
    for entry in std::fs::read_dir(&health.directory).unwrap() {
        let bytes = std::fs::read(entry.unwrap().path()).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("personal-") && !text.contains("private-operation"));
    }
}

#[test]
fn new_build_separates_old_writers_and_excludes_future_and_expired_samples() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let writer = health.writer().unwrap().unwrap();
    for (build, at) in [
        ("old", 1),
        ("v1", WINDOW_SECS),
        ("v2", WINDOW_SECS + 1),
        ("v1", WINDOW_SECS + 2),
        ("clock-jump", WINDOW_SECS + 20),
    ] {
        writer
            .append(
                context(),
                &switch(SwitchOutcome::Continued, 60),
                None,
                build,
                at,
            )
            .unwrap();
    }
    let report = health.read(context(), "v2", WINDOW_SECS + 3).unwrap();
    assert_eq!(report.current.observations, 1);
    let prior = report.previous.unwrap();
    assert_eq!((prior.build.as_str(), prior.observations), ("v1", 2));
    assert_eq!(
        health
            .read(context(), "v3", WINDOW_SECS + 3)
            .unwrap()
            .current
            .observations,
        0
    );
}

#[test]
fn one_request_can_escalate_and_be_answered_without_becoming_a_denial() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let writer = health.writer().unwrap().unwrap();
    for (key, state) in [
        ("a", ReviewOutcome::Reviewing),
        ("a", ReviewOutcome::Escalated),
        ("a", ReviewOutcome::Answered),
        ("a", ReviewOutcome::Escalated),
        ("b", ReviewOutcome::Approved),
    ] {
        let review = Sample::Approval {
            outcome: state,
            mode: ReviewMode::Auto,
            cause: None,
            reached_person: matches!(state, ReviewOutcome::Escalated | ReviewOutcome::Answered),
            review_ms: Some(10),
            person_ms: None,
        };
        writer
            .append(context(), &review, Some(key), "v", 100)
            .unwrap();
    }
    let report = health.read(context(), "v", 101).unwrap();
    assert_eq!(report.current.observations, 2);
    let approvals = report.current.approvals;
    assert_eq!(approvals.answered, 1);
    assert_eq!(approvals.waiting, 0);
    assert_eq!(approvals.autonomy.percent, Some(50.0));
    assert_eq!(approvals.declined, 0);
}

#[test]
fn percentiles_and_rates_use_only_matching_evidence_and_merge_counts() {
    let mut samples = vec![
        switch(SwitchOutcome::Failed, 9_000),
        switch(SwitchOutcome::Unconfirmed, 3_000),
        switch(SwitchOutcome::Exhausted, 4),
    ];
    for i in 1..=20 {
        samples.push(switch(SwitchOutcome::Continued, i * 100));
    }
    samples.extend([
        Sample::Work {
            tool_ms: 400,
            model_ms: 0,
            unknown_ms: 400,
        },
        Sample::Work {
            tool_ms: 100,
            model_ms: 100,
            unknown_ms: 0,
        },
        Sample::Generation {
            output_tokens: 100,
            generation_ms: 2_000,
        },
        Sample::Generation {
            output_tokens: 250,
            generation_ms: 1_000,
        },
        Sample::Generation {
            output_tokens: 123,
            generation_ms: 0,
        },
        Sample::Fuel {
            purpose: Purpose::User,
            microfuel: 6,
        },
        Sample::Fuel {
            purpose: Purpose::System,
            microfuel: 2,
        },
        Sample::Fuel {
            purpose: Purpose::Unknown,
            microfuel: 2,
        },
    ]);
    let report = Window::from_rows("v", samples.into_iter().map(|sample| (5, sample)));
    assert_eq!(report.switches.continued_ms.p95, Some(1900));
    assert_eq!(report.switches.failed_ms.p50, Some(9000));
    assert_eq!(report.switches.failure.denominator, 21);
    assert_eq!(report.switches.unconfirmed, 1);
    assert_eq!(report.switches.exhausted, 1);
    assert_eq!(report.work.tool_share.percent, Some(50.0));
    assert_eq!(report.output.tokens_per_second.min, Some(50));
    assert_eq!(report.output.tokens_per_second.max, Some(250));
    assert_eq!(report.output.tokens_per_second.count, 2);
    assert_eq!(report.fuel.system_share_of_classified.percent, Some(25.0));
    assert_eq!(report.fuel.coverage.percent, Some(80.0));
    assert_eq!(report.dispatches.first_model_output_lower_ms.p95, None);
    assert_eq!(report.approvals.autonomy.percent, None);
}

// spec[verify health.sample.evidence]
#[test]
fn concurrent_starts_share_one_opt_in_without_losing_a_permit_on_last_close() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let start = std::sync::Barrier::new(4);
    let permits = std::thread::scope(|scope| {
        let jobs: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    (0..4).filter_map(|_| health.permit()).collect::<Vec<_>>()
                })
            })
            .collect();
        jobs.into_iter()
            .flat_map(|job| job.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(permits.len(), 16);
    // A different process changes the generation while the reader stays alive.
    let installer = fixture.health();
    installer.configure(false).unwrap();
    assert!(health.permit().is_none());
    installer.configure(true).unwrap();
    assert!(health.permit().unwrap().active());
    assert!(permits.iter().all(|p| !p.active()));
}

#[test]
fn observers_do_not_wait_for_a_busy_writer() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let writer = health.writer().unwrap().unwrap();
    let busy = health.writer().unwrap().unwrap();
    busy.db.exec_batch("BEGIN IMMEDIATE").unwrap();
    assert!(
        writer
            .append(context(), &switch(SwitchOutcome::Failed, 9), None, "v", 10)
            .is_err()
    );
    busy.db.exec_batch("ROLLBACK").unwrap();
    assert_eq!(
        health
            .read(context(), "v", 11)
            .unwrap()
            .current
            .observations,
        0
    );
}

#[test]
fn only_an_admitted_run_adds_subsequent_session_samples_to_the_mission() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let writer = health.writer().unwrap().unwrap();
    let scope = Scope {
        session: Some("run"),
        ..Scope::default()
    };
    let mission = Scope {
        mission: Some("mission"),
        ..Scope::default()
    };
    writer
        .append(scope, &switch(SwitchOutcome::Failed, 1), None, "v", 10)
        .unwrap();
    writer.join("run", "mission", 11).unwrap();
    writer.join("run", "wrong", 11).unwrap();
    writer
        .append(scope, &switch(SwitchOutcome::Failed, 2), None, "v", 12)
        .unwrap();
    assert_eq!(
        health.read(mission, "v", 13).unwrap().current.observations,
        1
    );
    assert_eq!(health.read(scope, "v", 13).unwrap().current.observations, 2);
}

#[test]
fn reading_the_window_expires_inactive_memberships_and_samples() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let writer = health.writer().unwrap().unwrap();
    for at in [10, 11] {
        writer.join(&format!("run-{at}"), "mission", at).unwrap();
        writer
            .append(
                context(),
                &switch(SwitchOutcome::Continued, 7),
                None,
                "v",
                at,
            )
            .unwrap();
    }
    let window = health
        .read(Scope::default(), "v", WINDOW_SECS + 11)
        .unwrap();
    assert_eq!(window.current.observations, 1);
    let counts = writer
        .db
        .query(
            "SELECT (SELECT count(*) FROM membership), (SELECT count(*) FROM samples)",
            &[],
        )
        .unwrap();
    assert_eq!((counts[0].get_u64(0), counts[0].get_u64(1)), (1, 1));
}

#[test]
fn expired_membership_cannot_label_new_work_or_block_a_fresh_join() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let writer = health.writer().unwrap().unwrap();
    let later = WINDOW_SECS + 11;
    writer.join("run", "retired", 10).unwrap();
    writer.join("other", "retired", 10).unwrap();
    let record = |session| {
        let scope = Scope {
            session: Some(session),
            ..Scope::default()
        };
        writer
            .append(scope, &switch(SwitchOutcome::Failed, 8), None, "v", later)
            .unwrap();
    };
    record("run");
    writer.join("other", "fresh", later).unwrap();
    record("other");
    let count = |mission| {
        health
            .read(
                Scope {
                    mission: Some(mission),
                    ..Scope::default()
                },
                "v",
                later,
            )
            .unwrap()
            .current
            .observations
    };
    assert_eq!((count("retired"), count("fresh")), (0, 1));
}

#[test]
fn expired_keys_cannot_hide_fresh_observations_with_the_same_id() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let writer = health.writer().unwrap().unwrap();
    for at in [1, WINDOW_SECS + 2] {
        assert!(
            writer
                .append(
                    context(),
                    &switch(SwitchOutcome::Failed, 2),
                    Some("key"),
                    "v",
                    at
                )
                .unwrap()
        );
    }
}

#[test]
fn a_writer_from_a_prior_opt_in_cannot_expire_a_new_run() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let old = health.writer().unwrap().unwrap();
    health.configure(false).unwrap();
    health.configure(true).unwrap();
    let writer = health.writer().unwrap().unwrap();
    writer.join("run", "mission", 10).unwrap();
    let event = switch(SwitchOutcome::Continued, 9);
    writer.append(context(), &event, None, "v", 10).unwrap();
    old.join("other", "wrong", WINDOW_SECS + 11).unwrap();
    assert!(
        !old.append(context(), &event, None, "v", WINDOW_SECS + 11)
            .unwrap()
    );
    assert_eq!(
        health
            .read(context(), "v", 11)
            .unwrap()
            .current
            .observations,
        1
    );
    writer
        .append(
            Scope {
                session: Some("run"),
                ..Scope::default()
            },
            &switch(SwitchOutcome::Continued, 9),
            None,
            "v",
            11,
        )
        .unwrap();
    let scope = Scope {
        mission: Some("mission"),
        ..Scope::default()
    };
    assert_eq!(health.read(scope, "v", 11).unwrap().current.observations, 1);
}

#[test]
fn a_busy_cleanup_defers_deletion_but_keeps_the_read_window_bounded() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let writer = health.writer().unwrap().unwrap();
    let sample = switch(SwitchOutcome::Continued, 10);
    for at in [1, 2] {
        writer.append(context(), &sample, None, "v", at).unwrap();
    }
    writer.db.exec_batch("BEGIN IMMEDIATE").unwrap();
    let report = health.read(context(), "v", WINDOW_SECS + 2).unwrap();
    writer.db.exec_batch("ROLLBACK").unwrap();
    assert_eq!(report.current.observations, 1);
    assert_eq!(report.current.oldest_at_secs, Some(2));
    assert_eq!(
        health
            .read(context(), "v", WINDOW_SECS + 3)
            .unwrap()
            .current
            .observations,
        0
    );
    assert!(
        writer
            .db
            .query("SELECT 1 FROM samples", &[])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn the_observer_flushes_at_session_end_and_coalesces_an_unconfirmed_switch() {
    let fixture = Fixture::new();
    let health = fixture.health();
    assert!(health.observe("s".into()).is_none());
    health.configure(true).unwrap();
    let observer = health.observe("s".into()).unwrap();
    observer.record(
        Scope::default(),
        switch(SwitchOutcome::Unconfirmed, 55),
        Some("s/1"),
    );
    observer.record(
        Scope::default(),
        switch(SwitchOutcome::Continued, 80),
        Some("s/1"),
    );
    drop(observer);
    let current = health
        .report(Scope {
            session: Some("s"),
            ..Scope::default()
        })
        .unwrap()
        .current;
    assert_eq!(current.observations, 1);
    assert_eq!(current.switches.continued_ms.p95, Some(80));
}

#[test]
fn account_verification_and_provider_latency_use_separate_outcomes_and_endpoints() {
    let outcomes = [
        AccountOutcome::Verified,
        AccountOutcome::Failed,
        AccountOutcome::WrongAccount,
        AccountOutcome::Refused,
        AccountOutcome::Unconfirmed,
    ];
    let accounts = outcomes.into_iter().map(|outcome| Sample::AccountChange {
        outcome,
        elapsed_ms: 20,
        check_ms: Some(3),
        authentication_ms: None,
        verification_ms: None,
    });
    let client = [
        Sample::ClientTurn {
            first_token_at_ms: None,
            first_token_ms: Some(17),
            api_ms: None,
            output_tokens: None,
        },
        Sample::ClientTurn {
            first_token_at_ms: None,
            first_token_ms: None,
            api_ms: Some(200),
            output_tokens: Some(15),
        },
    ];
    let window = Window::from_rows("local", accounts.chain(client).map(|s| (5, s)));
    assert_eq!(window.account_changes.failure.denominator, 3);
    assert_eq!(window.account_changes.failure.numerator, 2);
    assert_eq!(window.output.first_token_ms.min, Some(17));
    assert_eq!(window.dispatches.first_model_output_lower_ms.min, None);
    assert_eq!(
        window.output.effective_api_tokens_per_second.mean,
        Some(75.0)
    );
    assert_eq!(window.output.tokens_per_second.count, 0);
}

#[test]
fn earlier_permission_is_invalid_after_an_opt_out_and_a_later_opt_in() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let permit = health.permit().unwrap();
    health.configure(false).unwrap();
    health.configure(true).unwrap();
    permit.record(context(), switch(SwitchOutcome::Continued, 1), None);
    assert_eq!(health.report(context()).unwrap().current.observations, 0);
}

#[test]
fn a_late_writer_cannot_displace_the_previous_build_or_compare_a_rollback_to_its_future() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let writer = health.writer().unwrap().unwrap();
    for (build, at) in [("a", 100), ("b", 101), ("c", 102), ("a", 103)] {
        writer
            .append(
                context(),
                &switch(SwitchOutcome::Continued, 25),
                None,
                build,
                at,
            )
            .unwrap();
    }
    let report = health.read(context(), "c", 110).unwrap();
    assert_eq!(report.previous.unwrap().build, "b");
    assert_eq!(report.other_build_observations, 2);
    let rollback = health.read(context(), "a", 110).unwrap();
    assert!(rollback.previous.is_none());
    assert_eq!(rollback.other_build_observations, 2);
    let next = health.read(context(), "d", 110).unwrap();
    assert_eq!(next.previous.unwrap().build, "c");
}

#[test]
fn expiring_the_first_sample_preserves_the_order_of_draining_builds() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let writer = health.writer().unwrap().unwrap();
    for (build, at) in [("a", 1), ("b", 2), ("a", 3)] {
        writer
            .append(
                context(),
                &switch(SwitchOutcome::Continued, 5),
                None,
                build,
                at,
            )
            .unwrap();
    }
    let time = WINDOW_SECS + 2;
    let b = health.read(context(), "b", time).unwrap();
    assert_eq!(b.previous.as_ref().map(|w| w.build.as_str()), Some("a"));
    assert_eq!(b.previous.unwrap().observations, 1);
    assert!(
        health
            .read(context(), "a", time)
            .unwrap()
            .previous
            .is_none()
    );
    health.read(context(), "a", time + 2).unwrap();
    assert!(
        writer
            .db
            .query("SELECT ordinal FROM build_order", &[])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn enabled_capture_backfills_the_order_of_builds_present_before_the_index() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let writer = health.writer().unwrap().unwrap();
    let event = switch(SwitchOutcome::Continued, 9);
    for (build, at) in [("z", 1), ("a", 2), ("z", 3)] {
        writer.append(context(), &event, None, build, at).unwrap();
    }
    writer
        .db
        .exec_batch(
            "DROP TRIGGER remember_build; DROP TRIGGER forget_build; DROP TABLE build_order;",
        )
        .unwrap();
    let report = health.read(context(), "a", 4).unwrap();
    assert_eq!(report.previous.unwrap().build, "z");
    writer.append(context(), &event, None, "c", 5).unwrap();
    assert_eq!(
        health
            .read(context(), "c", 6)
            .unwrap()
            .previous
            .unwrap()
            .build,
        "a"
    );
    health.configure(false).unwrap();
    assert!(
        writer
            .db
            .query("SELECT ordinal FROM build_order", &[])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn comparisons_balance_like_groups_and_withhold_small_samples() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let writer = health.writer().unwrap().unwrap();
    let push = |build, client, n, outcome, ms| {
        for _ in 0..n {
            let event = switch(outcome, ms);
            writer
                .append(
                    Scope {
                        client: Some(client),
                        ..context()
                    },
                    &event,
                    None,
                    build,
                    100,
                )
                .unwrap();
        }
    };
    push("a", "1", 30, SwitchOutcome::Continued, 100);
    push("a", "retired", 50, SwitchOutcome::Failed, 10);
    push("b", "1", 3, SwitchOutcome::Continued, 300);
    push("b", "2", 50, SwitchOutcome::Continued, 400);
    let sparse = health.read(context(), "b", 100).unwrap();
    assert!(
        sparse
            .comparisons
            .iter()
            .all(|pair| pair.signal == Signal::TooFew && pair.per_build == 3)
    );
    push("b", "1", 17, SwitchOutcome::Continued, 300);
    push("b", "1", 30, SwitchOutcome::Failed, 30);
    push("b", "1", 10, SwitchOutcome::Exhausted, 20);
    let report = health.read(context(), "b", 100).unwrap();
    assert_eq!(report.comparisons.len(), 2);
    let latency = report
        .comparisons
        .iter()
        .find(|c| c.metric == Metric::SwitchLatency)
        .unwrap();
    assert_eq!(
        (latency.per_build, latency.groups, latency.signal),
        (20, 1, Signal::Review)
    );
    assert_eq!((latency.previous, latency.current), (100., 300.));
    let failure = report
        .comparisons
        .iter()
        .find(|c| c.metric == Metric::SwitchFailure)
        .unwrap();
    assert_eq!((failure.previous, failure.current), (0., 100.));
    assert_eq!(failure.per_build, 30);
    assert_eq!(failure.signal, Signal::Review);
    assert_eq!(report.current.switches.continued, 70);
    let other = health
        .read(
            Scope {
                client: Some("2"),
                ..context()
            },
            "b",
            100,
        )
        .unwrap();
    assert!(other.comparisons.is_empty());
}

#[test]
fn a_persons_decision_when_review_is_off_is_not_a_technical_success() {
    let observation = |mode, outcome| {
        (
            500,
            Sample::Approval {
                mode,
                outcome,
                cause: None,
                reached_person: true,
                review_ms: None,
                person_ms: None,
            },
        )
    };
    let window = Window::from_rows(
        "fixture",
        [
            observation(ReviewMode::Off, ReviewOutcome::Answered),
            observation(ReviewMode::Auto, ReviewOutcome::Failed),
        ]
        .into_iter(),
    );
    let a = window.approvals;
    assert_eq!(a.technical_failure.denominator, 1);
    assert_eq!(a.technical_failure.percent, Some(100.0));
    assert_eq!(a.answered, 1);
    assert_eq!(a.declined, 0);
}

#[test]
fn a_technical_interruption_survives_a_manual_answer_but_policy_is_not_a_failure() {
    use ReviewCause::*;
    let rows = [
        JudgeAsked,
        FixedRule,
        JudgeUnavailable,
        JudgeTimeout,
        DeliveryFailed,
        ClientIgnored,
        PersonTookOver,
        Unreadable,
    ]
    .into_iter()
    .map(|cause| {
        (
            100,
            Sample::Approval {
                mode: ReviewMode::Auto,
                outcome: ReviewOutcome::Answered,
                reached_person: true,
                cause: Some(cause),
                review_ms: Some(8),
                person_ms: Some(900),
            },
        )
    });
    let a = Window::from_rows("v", rows).approvals;
    assert_eq!(a.answered, 8);
    assert_eq!(a.reached_person, 8);
    assert_eq!(a.technical_failure.percent, Some(80.0));
    assert_eq!(a.failed, 4);
    assert_eq!(a.declined, 0);
    assert_eq!(a.causes[&FixedRule], 1);
    assert_eq!(a.causes[&JudgeAsked], 1);
    assert_eq!(a.causes[&JudgeTimeout], 1);
}

fn attached(arrival: u64) -> Sample {
    Sample::Dispatch {
        outcome: DispatchOutcome::Attached,
        received_at_ms: Some(arrival),
        client_to_host_ms: None,
        admission_ms: Some(20),
        pane_ms: Some(300),
        wrapper_ms: Some(280),
        first_model_output_ms: None,
    }
}

// spec[verify health.sample.evidence]
#[test]
fn a_late_unconfirmed_response_cannot_erase_a_wrapper_attachment() {
    let fixture = Fixture::new();
    let host = fixture.health();
    host.configure(true).unwrap();
    let permit = host.permit().unwrap();
    let mut early = attached(1000);
    permit.record(context(), early, Some("task"));
    if let Sample::Dispatch {
        ref mut outcome,
        ref mut wrapper_ms,
        ..
    } = early
    {
        *outcome = DispatchOutcome::Unconfirmed;
        *wrapper_ms = None;
    }
    permit.record(Scope::default(), early, Some("task"));
    let result = host.report(context()).unwrap().current;
    assert_eq!(result.observations, 1);
    assert_eq!(result.dispatches.attached, 1);
    assert_eq!(result.dispatches.unconfirmed, 0);
    assert_eq!(result.dispatches.wrapper_ms.count, 1);
}

#[test]
fn launch_failures_count_even_when_only_an_attachment_can_name_the_harness() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let writer = health.writer().unwrap().unwrap();
    let failed = Sample::Dispatch {
        outcome: DispatchOutcome::Failed,
        received_at_ms: Some(100),
        client_to_host_ms: None,
        admission_ms: Some(20),
        pane_ms: None,
        wrapper_ms: None,
        first_model_output_ms: None,
    };
    let harness = Scope {
        harness: Some("profile"),
        ..Scope::default()
    };
    for (build, successes) in [("a", 40), ("b", 20)] {
        for i in 0..40 {
            let (scope, sample) = if i < successes {
                (harness, attached(100))
            } else {
                (Scope::default(), failed)
            };
            writer.append(scope, &sample, None, build, 10).unwrap();
        }
    }
    let all = health.read(Scope::default(), "b", 11).unwrap();
    let failure = all
        .comparisons
        .iter()
        .find(|c| c.metric == Metric::DispatchFailure)
        .unwrap();
    assert_eq!(
        (failure.per_build, failure.previous, failure.current),
        (40, 0., 50.)
    );
    assert_eq!(failure.signal, Signal::Review);
    let filtered = health.read(harness, "b", 11).unwrap();
    assert!(
        !filtered
            .comparisons
            .iter()
            .any(|c| c.metric == Metric::DispatchFailure)
    );
    assert!(
        filtered
            .comparisons
            .iter()
            .any(|c| c.metric == Metric::DispatchWrapper && c.per_build == 20)
    );
}

// spec[verify health.sample.evidence]
// spec[verify health.measurement.content]
#[test]
fn arrival_to_output_is_a_bounded_join_even_when_the_wrapper_reports_first() {
    for reversed in [false, true] {
        let root = Fixture::new();
        let health = root.health();
        health.configure(true).unwrap();
        let permit = health.permit().unwrap();
        let scope = Scope {
            client: Some("private-version"),
            ..context()
        };
        let launch = Scope {
            model: None,
            client: None,
            ..scope
        };
        let native = || {
            permit.record_native(
                scope,
                "private-turn",
                213,
                Some((
                    "private-task",
                    Interval {
                        lower: 10_213,
                        upper: 11_162,
                    },
                )),
            )
        };
        let dispatch = || permit.record(launch, attached(9_700), Some("private-task"));
        if reversed {
            native();
            dispatch();
        } else {
            dispatch();
            native();
        }
        native();
        // A confirmation adds context to a request. A delayed recheck does
        // not become a second request or change the initial clock.
        permit.record_submission("private-task", 9_610);
        permit.record_submission("private-task", 10_000);
        let window = health.report(scope).unwrap().current;
        assert_eq!(window.dispatches.client_to_host_ms.min, Some(90));
        assert_eq!(window.dispatches.submit_to_output_lower_ms.p50, Some(603));
        assert_eq!(window.dispatches.submit_to_output_upper_ms.p50, Some(1552));
        assert_eq!(window.output.first_token_ms.count, 1);
        assert_eq!(window.dispatches.output, 1);
        assert_eq!(window.dispatches.attached, 0);
        assert_eq!(window.dispatches.wrapper_ms.min, Some(280));
        assert_eq!(window.dispatches.first_model_output_lower_ms.p50, Some(513));
        assert_eq!(
            window.dispatches.first_model_output_upper_ms.p50,
            Some(1462)
        );
        assert_eq!(window.dispatches.failure.denominator, 1);
        let json = serde_json::to_string(&window).unwrap();
        assert!(!json.contains("private-") && !json.contains("personal-"));
        assert!(!json.contains("10213") && !json.contains("11162"));
        permit.record_native(
            scope,
            "another-turn",
            213,
            Some((
                "private-task",
                Interval {
                    lower: 10_213,
                    upper: 11_162,
                },
            )),
        );
        let summary = health.report(Scope::default()).unwrap().current;
        assert_eq!(summary.dispatches.output, 0);
        assert_eq!(summary.dispatches.attached, 1);
    }
}

#[test]
fn do_not_match_crossed_launches_bad_clocks_or_different_builds() {
    let root = Fixture::new();
    let h = root.health();
    h.configure(true).unwrap();
    let permit = h.permit().unwrap();
    let scope = context();
    let writer = h.writer().unwrap().unwrap();
    let interval = Interval {
        lower: 10_213,
        upper: 11_162,
    };
    writer
        .append(
            scope,
            &attached(10_000),
            Some("build"),
            "older",
            super::capture::now(),
        )
        .unwrap();
    let mut n = 0;
    for (who, arrival, when) in [
        (
            Scope {
                session: Some("x"),
                ..scope
            },
            10_000,
            interval,
        ),
        (
            Scope {
                harness: Some("x"),
                ..scope
            },
            10_000,
            interval,
        ),
        (scope, 11_000, interval),
        (
            scope,
            10_000,
            Interval {
                lower: 11_201,
                upper: 11_200,
            },
        ),
        (
            scope,
            10_000,
            Interval {
                lower: 10_213,
                upper: 11_213,
            },
        ),
        (
            scope,
            10_000,
            Interval {
                lower: 910_000,
                upper: 910_001,
            },
        ),
    ] {
        n += 1;
        let key = format!("launch-{n}");
        permit.record(scope, attached(arrival), Some(&key));
        permit.record_native(who, &key, 213, Some((&key, when)));
    }
    permit.record_native(scope, "build", 213, Some(("build", interval)));
    permit.record(scope, attached(10_000), Some("different"));
    permit.record_native(scope, "disjoint", 213, Some(("other", interval)));
    let report = h.report(scope).unwrap();
    assert_eq!(report.current.dispatches.attached, n + 1);
    assert_eq!(report.current.dispatches.output, 0);
    assert_eq!(report.previous.unwrap().dispatches.output, 0);
}

// spec[verify health.development.local]
// spec[verify health.delivery.outcomes]
#[test]
fn submission_latency_uses_one_same_installation_receipt_and_survives_late_attachment() {
    let root = Fixture::new();
    let h = root.health();
    h.configure(true).unwrap();
    let permit = h.permit().unwrap();
    let mut waiting = attached(125_000);
    if let Sample::Dispatch {
        outcome,
        wrapper_ms,
        ..
    } = &mut waiting
    {
        *outcome = DispatchOutcome::Unconfirmed;
        *wrapper_ms = None;
    }
    permit.record(Scope::default(), waiting, Some("job"));
    permit.record_submission("job", 124_980);
    permit.record(context(), attached(125_000), Some("job"));
    for (key, stamp) in [("future", 125_001), ("late", 1), ("missing", 124_990)] {
        if key != "missing" {
            permit.record(context(), attached(125_000), Some(key));
        }
        permit.record_submission(key, stamp);
    }
    let d = h.report(context()).unwrap().current.dispatches;
    assert_eq!(d.attached, 3);
    assert_eq!(
        (d.client_to_host_ms.count, d.client_to_host_ms.min),
        (1, Some(20))
    );
    assert_eq!(d.submit_to_output_lower_ms.count, 0);
    h.configure(false).unwrap();
    h.configure(true).unwrap();
    let next = h.permit().unwrap();
    next.record(context(), attached(125_000), Some("job"));
    permit.record_submission("job", 124_980);
    let d = h.report(context()).unwrap().current.dispatches;
    assert_eq!(d.client_to_host_ms.count, 0);
}
