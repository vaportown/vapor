// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use observer::WriteKind;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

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
        clock: None,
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

// spec[verify health.development.revisions]
// spec[verify health.measurement.content]
#[test]
fn codex_turn_clocks_keep_the_exact_v1_sample_and_their_own_denominator() {
    let fixture = Fixture::new();
    let host = fixture.health();
    host.configure(true).unwrap();
    let legacy = r#"{"generation":{"output_tokens":40,"generation_ms":800}}"#;
    let old = serde_json::from_str::<Sample>(legacy).unwrap();
    let extra = legacy.replace("800", "800,\"clock\":{}");
    assert!(serde_json::from_str::<Sample>(&extra).is_err());
    let writer = host.writer().unwrap().unwrap();
    writer
        .append(context(), &old, Some("first"), "v1", 1)
        .unwrap();
    writer
        .db
        .exec_batch("ALTER TABLE samples DROP COLUMN turn_clock;")
        .unwrap();
    drop(writer);

    let writer = host.writer().unwrap().unwrap();
    let fresh = Sample::Generation {
        output_tokens: 40,
        generation_ms: 800,
        clock: Some(TurnClock {
            tool_ms: 1200,
            overlap_ms: 550,
            turn_ms: 2350,
        }),
    };
    let put = |sample, key| {
        writer
            .append(context(), sample, Some(key), "v2", 2)
            .unwrap()
    };
    assert!(put(&fresh, "new"));
    assert!(!put(&fresh, "new"));
    assert!(put(&old, "without"));
    let rows = writer
        .db
        .query("SELECT data, turn_clock FROM samples ORDER BY seq", &[])
        .unwrap();
    assert_eq!(rows.len(), 3);
    for row in &rows {
        assert_eq!(row.get_string(0), legacy);
        assert_eq!(row.json::<Sample>(0).unwrap(), old);
    }
    assert_eq!(
        rows[1].get_string(1),
        r#"{"tool_ms":1200,"overlap_ms":550,"turn_ms":2350}"#
    );
    assert!(rows[0].get_opt_string(1).is_none() && rows[2].get_opt_string(1).is_none());
    let report = host.read(context(), "v2", 3).unwrap();
    assert!(report.previous.unwrap().output.codex_turns.is_none());
    assert_eq!(report.current.observations, 2);
    assert_eq!(report.current.output.tokens_per_second.count, 2);
    let clock = report.current.output.codex_turns.unwrap();
    assert_eq!(clock.count, 1);
    assert_eq!(
        (
            clock.tool_only_ms,
            clock.message_only_ms,
            clock.overlap_ms,
            clock.other_ms
        ),
        (650, 250, 550, 900)
    );

    // A malformed optional reading must not invalidate the original rate.
    for bad in [
        "{}",
        r#"{"tool_ms":4,"overlap_ms":5,"turn_ms":901}"#,
        r#"{"tool_ms":300,"overlap_ms":0,"turn_ms":1099}"#,
    ] {
        writer
            .db
            .execute(
                "UPDATE samples SET turn_clock=? WHERE turn_clock IS NOT NULL",
                &[bad.into()],
            )
            .unwrap();
        let output = host.read(context(), "v2", 3).unwrap().current.output;
        assert_eq!(output.tokens_per_second.count, 2);
        assert!(output.codex_turns.is_none());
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
        details: SwitchDetails::default(),
    }
}

// spec[verify health.development.revisions]
// spec[verify health.measurement.content]
#[test]
fn switch_details_survive_upgrade_and_late_confirmation_without_changing_v1() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let writer = health.writer().unwrap().unwrap();
    let old = switch(SwitchOutcome::Continued, 20);
    writer.append(context(), &old, None, "v", 100).unwrap();
    writer
        .db
        .exec_batch("ALTER TABLE samples DROP COLUMN switch_details;")
        .unwrap();
    drop(writer);

    let writer = health.writer().unwrap().unwrap();
    for (time, id, outcome, change) in [
        (
            101,
            "exit",
            SwitchOutcome::Unconfirmed,
            OriginalChange::FailedAtLimit,
        ),
        (
            102,
            "exit",
            SwitchOutcome::Continued,
            OriginalChange::FailedAtLimit,
        ),
        (
            103,
            "edit",
            SwitchOutcome::Withdrawn,
            OriginalChange::Rewritten,
        ),
    ] {
        let mut sample = switch(outcome, 20);
        let Sample::Switch { details, .. } = &mut sample else {
            unreachable!()
        };
        details.startup_retry = id == "exit";
        details.original = Some(change);
        assert!(
            writer
                .append(context(), &sample, Some(id), "v", time)
                .unwrap()
        );
    }
    let rows = writer
        .db
        .query("SELECT data,switch_details FROM samples ORDER BY seq", &[])
        .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].get_string(0), rows[1].get_string(0));
    assert!(rows[0].get_opt_string(1).is_none());
    assert_eq!(
        rows[1].get_string(1),
        r#"{"startup_retry":true,"original":"failed_at_limit"}"#
    );
    assert_eq!(
        rows[2].get_string(1),
        r#"{"startup_retry":false,"original":"rewritten"}"#
    );
    assert!(
        serde_json::from_str::<SwitchDetails>(r#"{"startup_retry":true,"original":"user text"}"#)
            .is_err()
    );
    let totals = health.read(context(), "v", 110).unwrap().current.switches;
    assert_eq!(
        (totals.continued, totals.unconfirmed, totals.withdrawn),
        (2, 0, 1)
    );
    assert_eq!(totals.stopped_on_rewrite, 1);
    assert_eq!(
        (totals.original_exits, totals.continued_after_original_exit),
        (1, 1)
    );
    assert_eq!(
        (totals.startup_retries, totals.continued_after_startup_retry),
        (1, 1)
    );
}

#[test]
fn startup_retries_preserve_the_first_miss_and_accept_old_switch_records() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let writer = health.writer().unwrap().unwrap();
    for (time, outcome, retry) in [
        (100, SwitchOutcome::Failed, false),
        (101, SwitchOutcome::Continued, true),
        (102, SwitchOutcome::Failed, true),
        (103, SwitchOutcome::Continued, false),
    ] {
        let mut sample = switch(outcome, 20);
        if let Sample::Switch { details, .. } = &mut sample {
            details.startup_retry = retry;
        }
        assert_eq!(
            serde_json::to_string(&sample).unwrap(),
            serde_json::to_string(&switch(outcome, 20)).unwrap(),
            "a retry must remain readable by the strict v1 decoder"
        );
        assert!(writer.append(context(), &sample, None, "v", time).unwrap());
    }
    let totals = health.read(context(), "v", 110).unwrap().current.switches;
    assert_eq!((totals.failed, totals.continued), (2, 2));
    assert_eq!(
        (totals.startup_retries, totals.continued_after_startup_retry),
        (2, 1)
    );
    assert_eq!(
        (totals.failure.numerator, totals.failure.denominator),
        (2, 4)
    );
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
            timing: None,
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
            clock: None,
        },
        Sample::Generation {
            output_tokens: 250,
            generation_ms: 1_000,
            clock: None,
        },
        Sample::Generation {
            output_tokens: 123,
            generation_ms: 0,
            clock: None,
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

// spec[verify health.fuel.purpose]
// spec[verify health.development.revisions]
#[test]
fn filtering_out_mission_debits_cannot_turn_a_summary_into_all_spending() {
    let fixture = Fixture::new();
    let host = fixture.health();
    host.configure(true).unwrap();
    let writer = host.writer().unwrap().unwrap();
    let mission = Scope {
        mission: Some("example"),
        ..Scope::default()
    };
    // Settlement records the run. Digests record the provider conversation.
    let run = Scope {
        session: Some("mission-0123456789abcdef0123456789abcdef"),
        ..mission
    };
    let digest = Scope {
        session: Some("codex:0123456789abcdef01234567"),
        harness: Some("helper"),
        model: Some("summary"),
        ..mission
    };
    for build in ["old", "new"] {
        for (scope, purpose, microfuel) in
            [(run, Purpose::User, 9900), (digest, Purpose::System, 100)]
        {
            writer
                .append(scope, &Sample::Fuel { purpose, microfuel }, None, build, 10)
                .unwrap();
        }
    }
    for scope in [Scope::default(), mission] {
        let report = host.read(scope, "new", 11).unwrap();
        for window in [report.previous.unwrap(), report.current] {
            let fuel = window.fuel;
            assert_eq!(fuel.system_share_of_classified.percent, Some(1.0));
            assert_eq!(fuel.coverage.percent, Some(100.0));
            assert!(
                serde_json::to_value(fuel)
                    .unwrap()
                    .get("ratios_unavailable")
                    .is_none()
            );
        }
    }
    let all = Scope::default();
    let run_only = Scope {
        session: run.session,
        ..all
    };
    let conversation = Scope {
        session: digest.session,
        ..all
    };
    let harness = Scope {
        harness: digest.harness,
        ..all
    };
    let model = Scope {
        model: digest.model,
        ..all
    };
    for (scope, amounts) in [
        (run_only, (9900, 0)),
        (conversation, (0, 100)),
        (harness, (0, 100)),
        (model, (0, 100)),
        (digest, (0, 100)),
    ] {
        let report = host.read(scope, "new", 11).unwrap();
        for window in [report.previous.unwrap(), report.current] {
            let fuel = window.fuel;
            assert_eq!((fuel.user_microfuel, fuel.system_microfuel), amounts);
            for share in [&fuel.system_share_of_classified, &fuel.coverage] {
                assert_eq!(share.percent, None, "filtered amounts {amounts:?}");
                // Mac also derives the percentage from the two integers.
                assert_eq!((share.numerator, share.denominator), (0, 0));
            }
            assert_eq!(
                serde_json::to_value(fuel).unwrap()["ratios_unavailable"],
                if scope.session.is_some() {
                    "different_session_ids"
                } else {
                    "mission_work_untagged"
                }
            );
        }
    }
}

// spec[verify health.development.local] spec[verify health.sample.evidence]
#[test]
fn session_observer_retries_only_temporary_contention_before_capture() {
    use crate::sqlite_ffi::{Fault, error_for_tests};
    use std::cell::Cell;
    use std::time::Duration;
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let elapsed = Cell::new(Duration::ZERO);
    let mut attempts = 0;
    let writer = observer::open_for_session(
        || {
            attempts += 1;
            if attempts < 3 {
                return Err(error_for_tests(Fault::Busy));
            }
            health.writer()
        },
        || elapsed.get(),
        |step| elapsed.set(elapsed.get() + step),
    )
    .unwrap();
    assert_eq!(attempts, 3);
    assert_eq!(elapsed.get(), Duration::from_millis(3));
    assert!(
        writer
            .append(
                context(),
                &switch(SwitchOutcome::Continued, 5),
                None,
                "v",
                10
            )
            .unwrap()
    );
    assert_eq!(
        health
            .read(context(), "v", 11)
            .unwrap()
            .current
            .switches
            .continued,
        1
    );

    // The successful open still belongs to one opt-in interval.
    health.configure(false).unwrap();
    health.configure(true).unwrap();
    assert!(
        !writer
            .append(context(), &switch(SwitchOutcome::Failed, 4), None, "v", 12)
            .unwrap()
    );
    let mut opening = true;
    let revoked = observer::open_for_session(
        || {
            if std::mem::take(&mut opening) {
                return Err(error_for_tests(Fault::Busy));
            }
            health.writer()
        },
        || Duration::ZERO,
        |_| health.configure(false).unwrap(),
    );
    assert!(revoked.is_none());
    assert!(
        observer::open_for_session(|| health.writer(), || Duration::ZERO, |_| panic!("opt-out"))
            .is_none()
    );
}

#[test]
fn a_missing_or_busy_health_store_cannot_hold_a_session_open() {
    use crate::sqlite_ffi::{Fault, error_for_tests};
    use std::cell::Cell;
    use std::time::Duration;
    let elapsed = Cell::new(Duration::ZERO);
    let result = observer::open_for_session::<()>(
        || Err(error_for_tests(Fault::Busy)),
        || elapsed.get(),
        |step| {
            assert!(step > Duration::ZERO && elapsed.get() < Duration::from_millis(15));
            elapsed.set(elapsed.get() + step);
        },
    );
    assert!(result.is_none());
    assert_eq!(elapsed.get(), Duration::from_millis(15));
    for fault in [
        Fault::Io,
        Fault::ReadOnly,
        Fault::Locked,
        Fault::CannotOpen,
        Fault::Corrupt,
    ] {
        assert!(
            observer::open_for_session::<()>(
                || Err(error_for_tests(fault)),
                || Duration::ZERO,
                |_| panic!("non-busy error")
            )
            .is_none()
        );
    }
    assert!(
        observer::open_for_session::<()>(
            || Err("database is locked".into()),
            || Duration::ZERO,
            |_| panic!("message alone")
        )
        .is_none()
    );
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

fn approval_sample(outcome: ReviewOutcome) -> Sample {
    Sample::Approval {
        mode: ReviewMode::Auto,
        outcome,
        reached_person: false,
        cause: None,
        review_ms: (outcome == ReviewOutcome::Approved).then_some(17),
        person_ms: None,
        timing: None,
    }
}

// spec[verify health.local.bounded-records]
// spec[verify health.review.outcomes]
#[test]
fn busy_work_cannot_displace_the_last_approval_or_expand_the_window() {
    let fixture = Fixture::new();
    let host = fixture.health();
    host.configure(true).unwrap();
    let writer = host.writer().unwrap().unwrap();
    let approval = |outcome, at| {
        writer
            .append(
                context(),
                &approval_sample(outcome),
                Some("request"),
                "v",
                at,
            )
            .unwrap()
    };
    assert!(approval(ReviewOutcome::Reviewing, 1));
    // Fill the rest of the window in one transaction, then exercise the real writer.
    writer
        .db
        .execute(
            r#"WITH RECURSIVE fill(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM fill WHERE n < ?)
           INSERT INTO samples(at_secs,build,stage,data)
           SELECT 2,'v',1,'{"work":{"tool_ms":1,"model_ms":0,"unknown_ms":0}}' FROM fill"#,
            &[(MAX_ROWS - 1).into()],
        )
        .unwrap();
    let busy = |at| {
        writer
            .append(
                Scope::default(),
                &Sample::Work {
                    tool_ms: 1,
                    model_ms: 0,
                    unknown_ms: 0,
                },
                None,
                "v",
                at,
            )
            .unwrap()
    };
    assert!(busy(3));
    assert_eq!(
        host.read(context(), "v", 3)
            .unwrap()
            .current
            .approvals
            .reviewing,
        1
    );
    assert!(approval(ReviewOutcome::Approved, 4));
    assert!(!approval(ReviewOutcome::Reviewing, 5));
    assert!(busy(6));
    let report = host.read(context(), "v", 6).unwrap().current;
    assert_eq!((report.observations, report.approvals.approved), (1, 1));
    assert_eq!(
        writer
            .db
            .query("SELECT COUNT(*) FROM samples", &[])
            .unwrap()[0]
            .get_u64(0),
        MAX_ROWS
    );
    assert_eq!(
        host.read(context(), "v", 5 + WINDOW_SECS)
            .unwrap()
            .current
            .observations,
        0
    );
}

// spec[verify health.development.revisions]
// spec[verify health.sample.evidence]
#[test]
fn recovery_keeps_one_outcome_across_retries_and_compares_matching_attempts() {
    let fixture = Fixture::new();
    let host = fixture.health();
    host.configure(true).unwrap();
    let writer = host.writer().unwrap().unwrap();
    let old = r#"{"kind":"recap","outcome":"started","retried":false,"elapsed_ms":125}"#;
    let previous: Recovery = serde_json::from_str(old).unwrap();
    assert!(!previous.confirmed_late);
    assert_eq!(
        serde_json::to_value(previous).unwrap(),
        serde_json::from_str::<serde_json::Value>(old).unwrap()
    );
    let recovery = |outcome, retried| {
        Sample::Recovery(Recovery {
            kind: RecoveryKind::RecapReview,
            evidence: None,
            outcome,
            retried,
            confirmed_late: false,
            elapsed_ms: 125,
        })
    };
    use RecoveryOutcome::*;
    for (build, result) in [("old", Started), ("new", Unavailable)] {
        for n in 0..21 {
            let operation = format!("attempt-{n}");
            let append = |outcome, retry| {
                writer
                    .append(
                        context(),
                        &recovery(outcome, retry),
                        Some(&operation),
                        build,
                        200,
                    )
                    .unwrap()
            };
            assert!(append(Waiting, false));
            assert!(append(Retrying, true));
            assert!(append(result, true));
            assert!(!append(Waiting, false));
            assert!(!append(Started, true));
        }
    }
    for outcome in [
        Withdrawn,
        Capped,
        Limited,
        Withheld,
        AnswersTooLong,
        Submitted,
    ] {
        writer
            .append(context(), &recovery(outcome, false), None, "new", 202)
            .unwrap();
    }
    let report = host.read(context(), "new", 205).unwrap();
    let record = &report.current.recovery[&RecoveryKind::RecapReview];
    assert_eq!(
        (
            record.attempts,
            record.retried,
            record.recovered_after_retry
        ),
        (27, 21, 0)
    );
    assert_eq!(
        (record.problem.numerator, record.problem.denominator),
        (21, 21)
    );
    assert_eq!(record.confirmed_ms.p95, None);
    let old = &report.previous.unwrap().recovery[&RecoveryKind::RecapReview];
    assert_eq!(old.confirmed_ms.p95, Some(125));
    assert_eq!(old.recovered_after_retry, 21);
    assert_eq!(report.comparisons.len(), 1);
    let comparison = &report.comparisons[0];
    assert_eq!(comparison.metric, Metric::RecapReviewProblem);
    assert_eq!(comparison.signal, Signal::Review);
    assert_eq!(comparison.per_build, 21);
    // Legacy payloads must remain readable and have no duration. Neither
    // the operational key nor any of the lookup dimensions can appear here.
    for row in writer
        .db
        .query("SELECT data,recovery FROM samples", &[])
        .unwrap()
    {
        assert_eq!(
            row.json::<Sample>(0).unwrap(),
            Sample::Work {
                tool_ms: 0,
                model_ms: 0,
                unknown_ms: 0
            }
        );
        let payload = row.get_string(1);
        assert!(!payload.contains("attempt-"));
        assert!(serde_json::from_str::<Recovery>(&payload).is_ok());
    }
    host.configure(false).unwrap();
    host.configure(true).unwrap();
    assert!(
        !writer
            .append(context(), &recovery(Done, false), None, "new", 206)
            .unwrap()
    );
    assert!(
        host.read(context(), "new", 210)
            .unwrap()
            .current
            .recovery
            .is_empty()
    );
}

// spec[verify health.local.bounded-records]
// spec[verify health.sample.evidence]
#[test]
fn busy_work_keeps_switch_outcomes_even_across_a_rolling_update() {
    let fixture = Fixture::new();
    let host = fixture.health();
    host.configure(true).unwrap();
    let writer = host.writer().unwrap().unwrap();
    let work = Sample::Work {
        tool_ms: 1,
        model_ms: 0,
        unknown_ms: 0,
    };
    writer
        .append(
            context(),
            &switch(SwitchOutcome::Failed, 500),
            Some("attempt"),
            "v",
            1,
        )
        .unwrap();
    writer
        .db
        .execute(
            "WITH RECURSIVE fill(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM fill WHERE n < ?)
         INSERT INTO samples(at_secs,build,stage,data)
         SELECT 2,'v',1,? FROM fill",
            &[
                (MAX_ROWS - 1).into(),
                serde_json::to_string(&work).unwrap().into(),
            ],
        )
        .unwrap();
    writer
        .append(Scope::default(), &work, None, "v", 3)
        .unwrap();
    assert_eq!(
        host.read(context(), "v", 3)
            .unwrap()
            .current
            .switches
            .failed,
        1
    );
    // An already running wrapper inserts with the previous list of columns.
    writer
        .db
        .execute(
            "INSERT INTO samples(at_secs,build,stage,data) VALUES (4,'v',1,?)",
            &[serde_json::to_string(&work).unwrap().into()],
        )
        .unwrap();
    let counts = writer
        .db
        .query("SELECT COUNT(*), MIN(at_secs) FROM samples", &[])
        .unwrap();
    assert_eq!((counts[0].get_u64(0), counts[0].get_u64(1)), (MAX_ROWS, 1));
    // A delayed older sample can be its own first victim. It must not
    // reserve an ordinal for a build with zero retained observations.
    writer
        .db
        .execute(
            "INSERT INTO samples(at_secs,build,stage,data) VALUES (1,'late',1,?)",
            &[serde_json::to_string(&work).unwrap().into()],
        )
        .unwrap();
    assert!(
        writer
            .db
            .query("SELECT ordinal FROM build_order WHERE build='late'", &[])
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        host.read(context(), "v", 2 + WINDOW_SECS)
            .unwrap()
            .current
            .observations,
        0
    );
}

// spec[verify health.local.bounded-records]
#[test]
fn switches_and_recovery_share_unused_capacity_and_retain_their_newest_samples() {
    let fixture = Fixture::new();
    let host = fixture.health();
    host.configure(true).unwrap();
    let writer = host.writer().unwrap().unwrap();
    let work = Sample::Work {
        tool_ms: 1,
        model_ms: 0,
        unknown_ms: 0,
    };
    let measurement = Recovery {
        kind: RecoveryKind::Resume,
        evidence: None,
        outcome: RecoveryOutcome::Started,
        retried: false,
        confirmed_late: false,
        elapsed_ms: 10,
    };
    writer
        .db
        .execute(
            "WITH RECURSIVE fill(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM fill WHERE n < ?)
         INSERT INTO samples(at_secs,build,stage,data,recovery)
         SELECT n,'v',1,CASE WHEN n<=513 THEN ? ELSE ? END,
                CASE WHEN n>513 AND n<=1026 THEN ? END FROM fill",
            &[
                MAX_ROWS.into(),
                serde_json::to_string(&switch(SwitchOutcome::Failed, 1))
                    .unwrap()
                    .into(),
                serde_json::to_string(&work).unwrap().into(),
                serde_json::to_string(&measurement).unwrap().into(),
            ],
        )
        .unwrap();
    for n in 1..=3 {
        writer
            .append(Scope::default(), &work, None, "v", MAX_ROWS + n)
            .unwrap();
    }
    let window = host
        .read(Scope::default(), "v", MAX_ROWS + 3)
        .unwrap()
        .current;
    assert_eq!(window.observations as u64, MAX_ROWS);
    assert_eq!(window.switches.failed, 512);
    assert_eq!(window.recovery[&RecoveryKind::Resume].attempts, 512);
    assert!(
        writer
            .db
            .query("SELECT 1 FROM samples WHERE at_secs IN (1,514,1027)", &[])
            .unwrap()
            .is_empty()
    );
}

// spec[verify health.local.bounded-records]
#[test]
fn the_reserve_protects_the_newest_1024_approvals_within_the_total() {
    let fixture = Fixture::new();
    let host = fixture.health();
    host.configure(true).unwrap();
    let writer = host.writer().unwrap().unwrap();
    let approval = approval_sample(ReviewOutcome::Approved);
    let work = Sample::Work {
        tool_ms: 1,
        model_ms: 0,
        unknown_ms: 0,
    };
    // The first work row is newer than every approval. The first two
    // evictions must remove one approval, then one work row.
    writer
        .db
        .execute(
            "WITH RECURSIVE fill(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM fill WHERE n < ?)
         INSERT INTO samples(at_secs,build,stage,data)
         SELECT n,'v',1,CASE WHEN n <= 1025 THEN ? ELSE ? END FROM fill",
            &[
                MAX_ROWS.into(),
                serde_json::to_string(&approval).unwrap().into(),
                serde_json::to_string(&work).unwrap().into(),
            ],
        )
        .unwrap();
    for (i, row) in [&work, &work, &approval].into_iter().enumerate() {
        assert!(
            writer
                .append(Scope::default(), row, None, "v", MAX_ROWS + i as u64 + 1)
                .unwrap()
        );
        let rows = writer
            .db
            .query(
                "SELECT COUNT(*), MIN(at_secs), SUM(at_secs=1026) FROM samples",
                &[],
            )
            .unwrap();
        let (oldest, first_work) = [(2, 1), (2, 0), (3, 0)][i];
        assert_eq!(
            (rows[0].get_u64(0), rows[0].get_u64(1), rows[0].get_u64(2)),
            (MAX_ROWS, oldest, first_work)
        );
    }
}

// spec[verify health.review.outcomes] spec[verify health.sample.evidence]
#[test]
fn auto_interruptions_count_only_technical_handoffs_and_name_their_denominator() {
    use ReviewCause::*;
    use ReviewOutcome::*;
    let row = |outcome, cause, handoff, mode| {
        (
            10,
            Sample::Approval {
                mode,
                outcome,
                cause,
                reached_person: handoff,
                review_ms: None,
                person_ms: None,
                timing: None,
            },
        )
    };
    let auto = ReviewMode::Auto;
    let rows = [
        row(Approved, None, false, auto),
        row(Answered, Some(JudgeAsked), true, auto),
        row(Escalated, Some(JudgeUnavailable), true, auto),
        row(Withdrawn, Some(JudgeTimeout), true, auto),
        row(Answered, Some(ClientIgnored), true, auto),
        row(Answered, Some(DeliveryFailed), true, auto),
        row(Reviewing, None, false, auto),
        row(Withdrawn, None, false, auto),
        row(Answered, Some(FixedRule), true, auto),
        row(Answered, Some(Unreadable), true, auto),
        row(Answered, Some(RepeatedRequest), true, auto),
        row(Answered, Some(PersonTookOver), true, auto),
        row(Answered, Some(JudgeTimeout), true, ReviewMode::Review),
        row(Answered, Some(Disabled), true, ReviewMode::Off),
    ];
    let report = |rows: &[(u64, Sample)]| {
        serde_json::to_value(Window::from_rows("v", rows.iter().copied()).approvals).unwrap()
    };
    let a = report(&rows);
    assert_eq!(a["technical_handoffs"]["numerator"], 4);
    assert_eq!(a["technical_handoffs"]["denominator"], 6);
    assert_eq!(a["technical_handoffs"]["per_thousand"], 4000.0 / 6.0);
    let excluded = report(&rows[6..]);
    assert_eq!(excluded["technical_handoffs"]["denominator"], 0);
    assert!(excluded["technical_handoffs"]["per_thousand"].is_null());
}

// spec[verify health.review.outcomes]
// spec[verify health.development.local]
#[test]
fn session_writer_finishes_a_contended_approval_in_the_same_consent_interval() {
    use std::time::Duration;
    let fixture = Fixture::new();
    let host = fixture.health();
    host.configure(true).unwrap();
    let writer = host.writer().unwrap().unwrap();
    let other = fixture.health().writer().unwrap().unwrap();
    let closing = OnceLock::new();
    let send = |outcome| {
        writer.append(
            context(),
            &approval_sample(outcome),
            Some("request"),
            "v",
            10,
        )
    };
    assert!(send(ReviewOutcome::Reviewing).unwrap());
    other.db.exec_batch("BEGIN IMMEDIATE").unwrap();
    observer::write_queued(
        || send(ReviewOutcome::Approved),
        || Duration::ZERO,
        |_| other.db.exec_batch("ROLLBACK").unwrap(),
        WriteKind::SessionDecision {
            queued: Instant::now(),
            closing: &closing,
        },
    );
    let stats = host.read(context(), "v", 11).unwrap().current.approvals;
    assert_eq!((stats.auto, stats.approved, stats.reviewing), (1, 1, 0));
    assert_eq!(stats.review_ms.p95, Some(17));

    other.db.exec_batch("BEGIN IMMEDIATE").unwrap();
    observer::write_queued(
        || {
            writer.append(
                context(),
                &approval_sample(ReviewOutcome::Approved),
                Some("late"),
                "v",
                12,
            )
        },
        || Duration::ZERO,
        |_| {
            other.db.exec_batch("ROLLBACK").unwrap();
            host.configure(false).unwrap();
            host.configure(true).unwrap();
        },
        WriteKind::SessionDecision {
            queued: Instant::now(),
            closing: &closing,
        },
    );
    assert_eq!(
        host.read(context(), "v", 13).unwrap().current.observations,
        0
    );
}

// spec[verify health.review.outcomes]
// spec[verify health.development.local]
#[test]
fn busy_approval_from_a_native_hook_keeps_its_consent_and_identity() {
    use std::time::Duration;
    let fixture = Fixture::new();
    let host = fixture.health();
    host.configure(true).unwrap();
    let permit = host.permit().unwrap();
    let other = fixture.health().writer().unwrap().unwrap();
    other.db.exec_batch("BEGIN IMMEDIATE").unwrap();
    permit.record_with(
        context(),
        switch(SwitchOutcome::Continued, 21),
        None,
        || Duration::ZERO,
        |_| panic!("a synchronous measurement cannot wait for SQLite"),
    );
    permit.record_with(
        context(),
        approval_sample(ReviewOutcome::Approved),
        Some("first"),
        || Duration::ZERO,
        |_| {
            other.db.exec_batch("ROLLBACK").unwrap();
            // This completion uses the same host mutex as the approval.
            permit.record(context(), switch(SwitchOutcome::Continued, 21), None);
        },
    );
    let report = host.report(context()).unwrap().current;
    assert_eq!(report.observations, 2);
    let stats = report.approvals;
    assert_eq!((stats.approved, stats.review_ms.p95), (1, Some(17)));
    permit.record(
        context(),
        approval_sample(ReviewOutcome::Approved),
        Some("first"),
    );
    assert_eq!(host.report(context()).unwrap().current.approvals.auto, 1);

    other.db.exec_batch("BEGIN IMMEDIATE").unwrap();
    permit.record_with(
        context(),
        approval_sample(ReviewOutcome::Approved),
        Some("next"),
        || Duration::ZERO,
        |_| {
            other.db.exec_batch("ROLLBACK").unwrap();
            host.configure(false).unwrap();
            host.configure(true).unwrap();
        },
    );
    assert_eq!(host.report(context()).unwrap().current.observations, 0);
}

// spec[verify health.review.outcomes]
#[test]
fn busy_approval_in_a_running_session_outlasts_the_shutdown_window() {
    use std::cell::Cell;
    use std::time::Duration;
    let fixture = Fixture::new();
    let host = fixture.health();
    host.configure(true).unwrap();
    let writer = host.writer().unwrap().unwrap();
    let other = fixture.health().writer().unwrap().unwrap();
    let elapsed = Cell::new(Duration::ZERO);
    other.db.exec_batch("BEGIN IMMEDIATE").unwrap();
    observer::write_queued(
        || {
            writer.append(
                context(),
                &approval_sample(ReviewOutcome::Approved),
                Some("request"),
                "v",
                10,
            )
        },
        || elapsed.get(),
        |step| {
            elapsed.set(elapsed.get() + step);
            if elapsed.get() >= Duration::from_millis(320) {
                other.db.exec_batch("ROLLBACK").unwrap();
            }
        },
        WriteKind::SessionDecision {
            queued: Instant::now(),
            closing: &OnceLock::new(),
        },
    );
    let stats = host.read(context(), "v", 11).unwrap().current.approvals;
    assert_eq!((stats.approved, stats.review_ms.p95), (1, Some(17)));
}

// spec[verify health.review.outcomes]
#[test]
fn shutdown_gives_pending_approvals_one_shared_drain_window_within_the_live_limit() {
    use crate::sqlite_ffi::{Fault, error_for_tests};
    use std::cell::Cell;
    use std::time::Duration;
    let elapsed = Cell::new(Duration::ZERO);
    let wait = |kind: WriteKind<'_>| {
        observer::write_queued(
            || Err(error_for_tests(Fault::Busy)),
            || elapsed.get(),
            |step| {
                elapsed.set(elapsed.get() + step);
                assert!(elapsed.get() <= Duration::from_millis(500));
            },
            kind,
        );
    };
    wait(WriteKind::NativeApproval);
    assert_eq!(elapsed.get().as_millis(), 500);
    for (age, deadline) in [(0, 150), (200, 350), (450, 500)] {
        let queued = Instant::now();
        let closing = OnceLock::new();
        elapsed.set(Duration::from_millis(age));
        closing.set(queued + elapsed.get()).unwrap();
        for _ in 0..64 {
            wait(WriteKind::SessionDecision {
                queued,
                closing: &closing,
            });
        }
        assert_eq!(elapsed.get().as_millis(), deadline);
    }
}

#[test]
fn session_writer_shares_one_lock_wait_across_a_backlog_and_skips_other_errors() {
    use std::cell::Cell;
    use std::time::Duration;
    let fixture = Fixture::new();
    let host = fixture.health();
    host.configure(true).unwrap();
    let writer = host.writer().unwrap().unwrap();
    let other = host.writer().unwrap().unwrap();
    other.db.exec_batch("BEGIN IMMEDIATE").unwrap();
    let elapsed = Cell::new(Duration::ZERO);
    let send = || {
        writer.append(
            context(),
            &switch(SwitchOutcome::Continued, 8),
            None,
            "v",
            10,
        )
    };
    for _ in 0..64 {
        observer::write_queued(
            send,
            || elapsed.get(),
            |step| {
                assert!(!step.is_zero());
                elapsed.set(elapsed.get() + step);
                assert!(elapsed.get() <= Duration::from_millis(150));
            },
            WriteKind::Other,
        );
    }
    assert_eq!(elapsed.get(), Duration::from_millis(150));
    other.db.exec_batch("ROLLBACK").unwrap();
    observer::write_queued(
        send,
        || elapsed.get(),
        |_| panic!("expired"),
        WriteKind::Other,
    );
    assert_eq!(
        host.read(context(), "v", 11).unwrap().current.observations,
        1
    );
    observer::write_queued(
        || Err("database is locked".into()),
        || Duration::ZERO,
        |_| panic!("a message cannot identify a SQLite error"),
        WriteKind::NativeApproval,
    );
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
            codex_review: false,
            first_token_at_ms: None,
            first_token_ms: Some(17),
            api_ms: None,
            output_tokens: None,
        },
        Sample::ClientTurn {
            codex_review: false,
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

// spec[verify health.lifecycle.stages]
// spec[verify health.development.revisions]
#[test]
fn each_failed_sign_in_has_one_last_measured_stage_in_its_own_build() {
    use AccountOutcome::*;
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let writer = health.writer().unwrap().unwrap();
    let target = Scope {
        harness: Some("target"),
        ..Scope::default()
    };
    for (build, outcome, check_ms, authentication_ms, verification_ms) in [
        ("old", Verified, Some(1), Some(2), Some(3)),
        ("new", Failed, Some(0), None, None),
        ("new", Failed, Some(1), Some(0), None),
        ("new", WrongAccount, Some(1), Some(2), Some(0)),
        ("new", Failed, Some(1), Some(2), Some(3)),
        ("new", Failed, None, None, None),
        ("new", Verified, Some(1), Some(2), Some(3)),
        ("new", Refused, Some(1), None, None),
        ("new", Unconfirmed, Some(1), Some(2), Some(3)),
    ] {
        let sample = Sample::AccountChange {
            outcome,
            elapsed_ms: 6,
            check_ms,
            authentication_ms,
            verification_ms,
        };
        writer.append(target, &sample, None, build, 10).unwrap();
    }
    let report = health.read(target, "new", 11).unwrap();
    let changes = &report.current.account_changes;
    assert_eq!(
        (changes.failure.numerator, changes.failure.denominator),
        (5, 6)
    );
    let data = serde_json::to_value(report).unwrap();
    assert_eq!(
        data["current"]["account_changes"]["last_stage_on_failure"],
        serde_json::json!({"check":1,"authentication":1,"verification":2,"unmeasured":1}),
    );
    assert_eq!(data["previous"]["account_changes"]["verified"], 1);
    assert!(
        data["previous"]["account_changes"]
            .get("last_stage_on_failure")
            .is_none()
    );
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
                timing: None,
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
                timing: None,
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

// spec[verify health.delivery.outcomes] spec[verify health.sample.evidence]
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
    let mission = Scope {
        mission: Some("weekly-review"),
        ..Scope::default()
    };
    let harness = Scope {
        harness: Some("profile"),
        ..mission
    };
    for (build, successes) in [("a", 40), ("b", 20)] {
        for i in 0..40 {
            let (scope, sample) = if i < successes {
                (harness, attached(100))
            } else {
                (mission, failed)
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
    let by_mission = health.read(mission, "b", 11).unwrap();
    assert_eq!(by_mission.current.dispatches.failure.percent, Some(50.0));
    assert_eq!(
        by_mission.previous.unwrap().dispatches.failure.percent,
        Some(0.0)
    );
    let filtered = health.read(harness, "b", 11).unwrap();
    for (window, count) in [
        (&filtered.current, 20),
        (filtered.previous.as_ref().unwrap(), 40),
    ] {
        let d = &window.dispatches;
        assert_eq!(d.attached, count);
        assert_eq!(d.wrapper_ms.count, count as usize);
        assert_eq!(d.failure.percent, None);
        assert_eq!(d.failure.denominator, 0);
    }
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
        assert_eq!(window.dispatches.failure.percent, None);
        let unfiltered = health.report(Scope::default()).unwrap().current.dispatches;
        assert_eq!(unfiltered.failure.denominator, 1);
        assert_eq!(unfiltered.failure.percent, Some(0.0));
        for filter in [
            Scope {
                session: scope.session,
                ..Scope::default()
            },
            Scope {
                harness: scope.harness,
                ..Scope::default()
            },
            Scope {
                model: scope.model,
                ..Scope::default()
            },
            Scope {
                client: scope.client,
                ..Scope::default()
            },
        ] {
            let d = health.report(filter).unwrap().current.dispatches;
            assert_eq!(d.output, 1);
            assert_eq!(d.failure.percent, None);
            assert_eq!(d.failure.denominator, 0);
        }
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

// spec[verify health.sample.evidence]
// spec[verify health.measurement.content]
#[test]
fn invalid_joined_timing_keeps_the_attachment_but_invalid_observations_fail() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health.configure(true).unwrap();
    let permit = health.permit().unwrap();
    permit.record(context(), attached(1000), Some("launch"));
    permit.record_native(
        context(),
        "turn",
        100,
        Some((
            "launch",
            Interval {
                lower: 1100,
                upper: 1180,
            },
        )),
    );
    let writer = health.writer().unwrap().unwrap();
    // The Mission sees the launch with its optional timing. An unfiltered
    // report also decodes that timing row as a required observation.
    let valid = r#"{"cl\u0069ent_turn":{"first_token_at_ms":{"lower":1100,"upper":1180},"first_token_ms":100}}"#;
    for (data, accepted) in [
        (valid.to_owned(), true),
        (
            valid.replace("100}}", "100,\"first_token_ms\":100}}"),
            false,
        ),
        (valid.replace("100}}", "100,\"é\":0}}"), false),
        (valid.replace(r"\u0069", r"\ud800"), false),
        (valid.trim_end_matches('}').to_owned(), false),
    ] {
        assert_eq!(
            writer
                .db
                .execute(
                    "UPDATE samples SET mission=NULL, data=?1 WHERE origin IS NOT NULL",
                    &[data.into()],
                )
                .unwrap(),
            1
        );
        let dispatches = health.report(context()).unwrap().current.dispatches;
        assert_eq!(dispatches.output, if accepted { 1 } else { 0 });
        assert_eq!(dispatches.attached, if accepted { 0 } else { 1 });
        assert_eq!(health.report(Scope::default()).is_ok(), accepted);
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

// spec[verify health.review.outcomes]
#[test]
fn a_withdrawn_request_preserves_its_fault_but_never_adds_a_success() {
    let samples = [
        ReviewCause::JudgeAsked,
        ReviewCause::ReviewOnly,
        ReviewCause::DeliveryFailed,
    ]
    .into_iter()
    .map(|cause| {
        (
            0,
            Sample::Approval {
                mode: ReviewMode::Auto,
                outcome: ReviewOutcome::Withdrawn,
                reached_person: true,
                cause: Some(cause),
                review_ms: Some(9),
                person_ms: None,
                timing: None,
            },
        )
    });
    let a = Window::from_rows("build", samples).approvals;
    assert_eq!((a.failed, a.withdrawn), (1, 3));
    assert_eq!(a.technical_failure.denominator, 1);
    assert_eq!(a.technical_failure.percent, Some(100.0));
    assert_eq!(a.causes[&ReviewCause::JudgeAsked], 1);
}

// spec[verify health.review.outcomes]
#[test]
fn a_withdrawal_records_the_last_observed_stage_once_without_inventing_a_decision() {
    let mut timing = ReviewTiming {
        withdrawn_ms: Some(100),
        ..ReviewTiming::default()
    };
    let row = |timing, reached_person| {
        (
            0,
            Sample::Approval {
                outcome: ReviewOutcome::Withdrawn,
                mode: ReviewMode::Auto,
                reached_person,
                cause: reached_person.then_some(ReviewCause::ClientIgnored),
                review_ms: None,
                person_ms: None,
                timing,
            },
        )
    };
    let mut samples = vec![row(None, false), row(Some(timing), false)];
    timing.queue_ms = Some(0);
    samples.push(row(Some(timing), false));
    timing.lookup_ms = Some(3);
    samples.push(row(Some(timing), false));
    timing.judge_ms = Some(20);
    samples.push(row(Some(timing), false));
    timing.verdict_delivery_ms = Some(0);
    samples.push(row(Some(timing), false));
    timing.request_to_write_ms = Some(50);
    samples.push(row(Some(timing), false));
    samples.push(row(Some(timing), true));
    let a = Window::from_rows("build", samples.into_iter()).approvals;
    assert_eq!(
        (a.withdrawn, a.approved, a.reached_person, a.failed),
        (8, 0, 1, 1)
    );
    assert_eq!(a.intervention.denominator, 1);
    assert_eq!(a.technical_failure.denominator, 1);
    assert_eq!(a.auto_review_ms.count, 0);
    let data = serde_json::to_value(a).unwrap();
    assert_eq!(data["withdrawn_on"], serde_json::json!({"unmeasured": 8}));
    assert_eq!(
        data["withdrawn_at"],
        serde_json::json!({
            "unmeasured": 1, "before_lookup": 1, "in_review": 2,
            "after_verdict": 2, "after_write": 1, "after_handoff": 1,
        })
    );
}

// spec[verify health.review.outcomes]
#[test]
fn unreadable_requests_without_a_display_reason_are_unmeasured() {
    let fixture = Fixture::new();
    let host = fixture.health();
    host.configure(true).unwrap();
    let sample = Sample::Approval {
        mode: ReviewMode::Auto,
        outcome: ReviewOutcome::Escalated,
        reached_person: true,
        cause: Some(ReviewCause::Unreadable),
        review_ms: Some(1),
        person_ms: None,
        timing: None,
    };
    let writer = host.writer().unwrap().unwrap();
    writer
        .append(context(), &sample, Some("prior"), "v", 1)
        .unwrap();
    let report = host.read(context(), "v", 10).unwrap().current.approvals;
    let json = serde_json::to_value(report).unwrap();
    assert_eq!(json["causes"]["unreadable"], 1);
    assert_eq!(
        json["unreadable_by_reason"],
        serde_json::json!({"unmeasured": 1})
    );
}

// spec[verify health.sample.evidence]
// spec[verify health.development.local]
// spec[verify health.review.outcomes]
#[test]
fn unreadable_requests_keep_one_reason_across_upgrade_and_withdrawal() {
    use UnreadableReason::{HiddenLines, Other, Unmeasured, WrapLimit};
    let fixture = Fixture::new();
    let host = fixture.health();
    host.configure(true).unwrap();
    let sample = |cause, outcome, unreadable_reason| Sample::Approval {
        mode: ReviewMode::Auto,
        outcome,
        reached_person: true,
        cause: Some(cause),
        review_ms: Some(0),
        person_ms: None,
        timing: Some(ReviewTiming {
            unreadable_reason,
            ..ReviewTiming::default()
        }),
    };
    let writer = host.writer().unwrap().unwrap();
    let prior = sample(ReviewCause::Unreadable, ReviewOutcome::Escalated, None);
    writer
        .append(context(), &prior, Some("prior"), "v", 1)
        .unwrap();
    writer
        .db
        .exec_batch("ALTER TABLE samples DROP COLUMN review_display;")
        .unwrap();
    drop(writer);

    let writer = host.writer().unwrap().unwrap();
    let append = |id, cause, outcome, reason| {
        writer
            .append(
                context(),
                &sample(cause, outcome, Some(reason)),
                Some(id),
                "v",
                2,
            )
            .unwrap()
    };
    for (key, reason) in [("a", WrapLimit), ("b", HiddenLines), ("c", Other)] {
        assert!(append(
            key,
            ReviewCause::Unreadable,
            ReviewOutcome::Escalated,
            reason
        ));
    }
    let rows = writer
        .db
        .query("SELECT data, review_timing FROM samples ORDER BY seq", &[])
        .unwrap();
    assert_eq!(rows.len(), 4);
    for row in &rows[1..] {
        for column in 0..2 {
            assert_eq!(rows[0].get_string(column), row.get_string(column));
        }
        assert!(row.json::<Sample>(0).is_ok());
        assert_eq!(row.json::<ReviewTiming>(1).unwrap().unreadable_reason, None);
    }
    assert!(append(
        "a",
        ReviewCause::Unreadable,
        ReviewOutcome::Withdrawn,
        WrapLimit
    ));
    assert!(!append(
        "a",
        ReviewCause::Unreadable,
        ReviewOutcome::Escalated,
        HiddenLines
    ));
    assert!(append(
        "b",
        ReviewCause::Unreadable,
        ReviewOutcome::Answered,
        HiddenLines
    ));
    assert!(append(
        "d",
        ReviewCause::JudgeAsked,
        ReviewOutcome::Answered,
        HiddenLines
    ));
    let report = || host.read(context(), "v", 10).unwrap().current.approvals;
    let a = report();
    assert_eq!(a.causes[&ReviewCause::Unreadable], 4);
    assert_eq!(a.unreadable_by_reason.values().sum::<u64>(), 4);
    for reason in [WrapLimit, HiddenLines, Other, Unmeasured] {
        assert_eq!(a.unreadable_by_reason[&reason], 1);
    }
    assert_eq!((a.withdrawn, a.answered, a.waiting), (1, 2, 2));
    assert_eq!(a.failed, 0);
    writer
        .db
        .exec_batch(r#"UPDATE samples SET review_display='"future"'"#)
        .unwrap();
    assert_eq!(report().unreadable_by_reason[&Unmeasured], 4);
    host.configure(false).unwrap();
    assert!(report().unreadable_by_reason.is_empty());
}

// spec[verify health.sample.evidence]
// spec[verify health.development.local]
// spec[verify health.review.outcomes]
#[test]
fn withdrawal_events_survive_upgrades_without_changing_either_strict_payload() {
    let fixture = Fixture::new();
    let host = fixture.health();
    host.configure(true).unwrap();
    let sample = |outcome, withdrawn_on| Sample::Approval {
        mode: ReviewMode::Auto,
        outcome,
        reached_person: false,
        cause: None,
        review_ms: None,
        person_ms: None,
        timing: Some(ReviewTiming {
            request_to_write_ms: Some(0),
            withdrawn_ms: (outcome == ReviewOutcome::Withdrawn).then_some(17),
            withdrawn_on,
            ..ReviewTiming::default()
        }),
    };
    let legacy = sample(ReviewOutcome::Withdrawn, None);
    let writer = host.writer().unwrap().unwrap();
    writer
        .append(context(), &legacy, Some("legacy"), "v", 1)
        .unwrap();
    writer
        .db
        .exec_batch("ALTER TABLE samples DROP COLUMN review_end;")
        .unwrap();
    drop(writer);

    let writer = host.writer().unwrap().unwrap();
    let event = WithdrawalEvent::ClientExited;
    let current = sample(ReviewOutcome::Withdrawn, Some(event));
    let open = sample(ReviewOutcome::Reviewing, None);
    let append = |record, key, time| {
        writer
            .append(context(), record, Some(key), "v", time)
            .unwrap()
    };
    assert!(append(&open, "new", 2));
    assert!(append(&current, "new", 3));
    assert!(!append(&open, "new", 4));
    assert!(!append(&current, "new", 5));
    let rows = writer
        .db
        .query("SELECT data, review_timing FROM samples ORDER BY seq", &[])
        .unwrap();
    assert_eq!(rows.len(), 2);
    for column in 0..2 {
        assert_eq!(rows[0].get_string(column), rows[1].get_string(column));
    }
    assert!(rows[1].json::<Sample>(0).is_ok());
    assert_eq!(rows[1].json::<ReviewTiming>(1).unwrap().withdrawn_on, None);
    let report = || host.read(context(), "v", 10).unwrap().current.approvals;
    let a = report();
    assert_eq!(
        (a.withdrawn, a.approved, a.reached_person, a.failed),
        (2, 0, 0, 0)
    );
    assert_eq!(a.withdrawn_at[&WithdrawalStage::AfterWrite], 2);
    assert_eq!(a.withdrawn_on[&event], 1);
    assert_eq!(a.withdrawn_on[&WithdrawalEvent::Unmeasured], 1);
    assert_eq!(a.withdrawn_on.values().sum::<u64>(), a.withdrawn);

    // Future categories cannot become arbitrary strings in a report.
    writer
        .db
        .exec_batch(r#"UPDATE samples SET review_end='"future_event"'"#)
        .unwrap();
    let a = report();
    assert_eq!(a.withdrawn_on[&WithdrawalEvent::Unmeasured], 2);
    assert!(!serde_json::to_string(&a).unwrap().contains("future_event"));
    host.configure(false).unwrap();
    host.configure(true).unwrap();
    assert!(!append(&current, "stale", 6));
    assert!(report().withdrawn_on.is_empty());
}

// spec[verify health.sample.evidence]
#[test]
fn pending_ages_start_at_the_latest_state_and_leave_the_window_on_completion() {
    let fixture = Fixture::new();
    let host = fixture.health();
    host.configure(true).unwrap();
    let writer = host.writer().unwrap().unwrap();
    let emit = |key, outcome, time| {
        let sample = Sample::Approval {
            outcome,
            mode: ReviewMode::Auto,
            cause: None,
            reached_person: outcome == ReviewOutcome::Escalated,
            review_ms: None,
            person_ms: None,
            timing: None,
        };
        writer
            .append(context(), &sample, Some(key), "build", time)
            .unwrap();
    };
    emit("one", ReviewOutcome::Reviewing, 60);
    emit("two", ReviewOutcome::Reviewing, 62);
    emit("two", ReviewOutcome::Escalated, 90);
    emit("three", ReviewOutcome::Reviewing, 100);
    let report = || {
        serde_json::to_value(
            host.read(context(), "build", 100)
                .unwrap()
                .current
                .approvals,
        )
        .unwrap()
    };
    let a = report();
    assert_eq!(a["oldest_review_age_secs"], 40);
    assert_eq!(a["oldest_wait_age_secs"], 10);
    assert_eq!(a["review_ms"]["count"], 0);
    emit("two", ReviewOutcome::Answered, 100);
    emit("one", ReviewOutcome::Withdrawn, 100);
    assert!(report()["oldest_wait_age_secs"].is_null());
    assert_eq!(report()["oldest_review_age_secs"], 0);
    emit("three", ReviewOutcome::Approved, 100);
    assert!(report()["oldest_review_age_secs"].is_null());
}

// spec[verify health.review.outcomes] spec[verify health.development.revisions]
#[test]
fn only_closed_auto_requests_set_the_withdrawal_rate() {
    use ReviewMode::{Auto, Off, Review};
    use ReviewOutcome::{Answered, Approved, Declined, Escalated, Failed, Reviewing, Withdrawn};
    let request = |mode, outcome, reached_person| Sample::Approval {
        mode,
        outcome,
        reached_person,
        cause: None,
        review_ms: None,
        person_ms: None,
        timing: None,
    };
    let excluded = [
        request(Review, Withdrawn, true),
        request(Off, Withdrawn, true),
        request(Auto, Reviewing, false),
        request(Auto, Escalated, true),
        request(Auto, Failed, false),
    ];
    let closed = [
        request(Auto, Withdrawn, true),
        request(Auto, Withdrawn, false),
        request(Auto, Answered, true),
        request(Auto, Declined, true),
        request(Auto, Approved, false),
    ];
    let rows = excluded.into_iter().chain(closed).map(|s| (0, s));
    let a = Window::from_rows("build", rows).approvals;
    assert_eq!(a.withdrawn, 4);
    let rate = &serde_json::to_value(a).unwrap()["withdrawal"];
    assert_eq!(
        rate,
        &serde_json::json!({"numerator":2, "denominator":5, "percent":40.0})
    );
    for (n, reverse, signal) in [
        (19, false, "too_few"),
        (20, false, "review"),
        (20, true, "improved"),
    ] {
        let mut comparisons = compare::Comparisons::default();
        for current in [false, true] {
            for sample in excluded {
                comparisons.observe(current, Default::default(), sample);
            }
            for i in 0..n {
                let sample = if current != reverse {
                    request(Auto, Withdrawn, i % 2 == 0)
                } else {
                    request(Auto, Approved, false)
                };
                comparisons.observe(current, Default::default(), sample);
            }
        }
        comparisons.observe(true, [vec![1], vec![], vec![]], closed[0]);
        let changes = serde_json::to_value(comparisons.finish(Scope::default())).unwrap();
        let rate = changes
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["metric"] == "auto_review_withdrawal")
            .unwrap();
        assert_eq!(rate["unit"], "withdrawal_percent");
        assert_eq!(rate["groups"], 1);
        assert_eq!(rate["per_build"], n);
        assert_eq!(rate["signal"], signal);
        assert_eq!(rate["previous"], if reverse { 100.0 } else { 0.0 });
        assert_eq!(rate["current"], if reverse { 0.0 } else { 100.0 });
    }
}

// spec[verify health.development.revisions] spec[verify health.review.outcomes]
#[test]
fn matched_auto_interventions_include_handoffs_without_judging_them_as_faults() {
    use ReviewMode::{Auto, Off, Review};
    use ReviewOutcome::{Answered, Approved, Escalated, Reviewing, Withdrawn};
    let request = |mode, outcome, reached_person| Sample::Approval {
        mode,
        outcome,
        reached_person,
        cause: reached_person.then_some(ReviewCause::JudgeAsked),
        review_ms: None,
        person_ms: None,
        timing: None,
    };
    for (n, reverse, signal) in [
        (19, false, "too_few"),
        (20, false, "review"),
        (20, true, "improved"),
    ] {
        let mut comparison = compare::Comparisons::default();
        let group = [vec![1], vec![2], vec![3]];
        for current in [false, true] {
            for ignored in [
                request(Review, Answered, true),
                request(Off, Escalated, true),
                request(Auto, Reviewing, false),
                request(Auto, Withdrawn, false),
            ] {
                comparison.observe(current, group.clone(), ignored);
            }
            for i in 0..n {
                let sample = if current != reverse {
                    request(Auto, [Answered, Escalated, Withdrawn][i % 3], true)
                } else {
                    request(Auto, Approved, false)
                };
                comparison.observe(current, group.clone(), sample);
            }
        }
        // A group represented in one build alone must not lower its rate.
        comparison.observe(true, Default::default(), request(Auto, Approved, false));
        let changes = comparison.finish(Scope::default());
        let json = serde_json::to_value(&changes).unwrap();
        let rate = json
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["metric"] == "auto_review_intervention")
            .expect("Auto handoffs need a separate build comparison");
        assert_eq!(rate["unit"], "intervention_percent");
        assert_eq!(rate["groups"], 1);
        assert_eq!(rate["per_build"], n);
        assert_eq!(rate["signal"], signal);
        assert_eq!(rate["previous"], if reverse { 100.0 } else { 0.0 });
        assert_eq!(rate["current"], if reverse { 0.0 } else { 100.0 });
        let failures = changes
            .iter()
            .find(|c| c.metric == Metric::AutoReviewFailure)
            .unwrap();
        assert_eq!((failures.previous, failures.current), (0.0, 0.0));
        assert!(
            changes
                .iter()
                .any(|c| c.metric == Metric::AutoReviewWithdrawal)
        );
        assert_eq!(changes.len(), 3);
    }
}

// spec[verify health.review.outcomes]
#[test]
fn a_handoff_followed_by_approval_counts_once_and_cannot_lower_the_auto_median() {
    let approvals = [false, true].into_iter().map(|reached_person| {
        (
            0,
            Sample::Approval {
                mode: ReviewMode::Auto,
                outcome: ReviewOutcome::Approved,
                cause: None,
                reached_person,
                review_ms: Some(if reached_person { 1 } else { 200 }),
                person_ms: None,
                timing: None,
            },
        )
    });
    let report = Window::from_rows("build", approvals).approvals;
    assert_eq!(report.auto, 2);
    assert_eq!(report.intervention.denominator, 2);
    assert_eq!(report.intervention.percent, Some(50.0));
    assert_eq!(report.autonomy.percent, Some(50.0));
    assert_eq!(report.auto_review_ms.count, 1);
    assert_eq!(report.auto_review_ms.p50, Some(200));
}

// spec[verify health.development.revisions]
#[test]
fn only_matched_automatic_completions_can_move_the_review_latency_signal() {
    let fixture = Fixture::new();
    let host = fixture.health();
    host.configure(true).unwrap();
    let writer = host.writer().unwrap().unwrap();
    let approved = |ms| Sample::Approval {
        mode: ReviewMode::Auto,
        outcome: ReviewOutcome::Approved,
        cause: None,
        reached_person: false,
        review_ms: Some(ms),
        person_ms: None,
        timing: None,
    };
    for (build, ms) in [("a", 10), ("b", 500)] {
        for at in [100; 19].into_iter().chain([101]) {
            writer
                .append(context(), &approved(ms), None, build, at)
                .unwrap();
        }
        let withdrawn = Sample::Approval {
            mode: ReviewMode::Auto,
            outcome: ReviewOutcome::Withdrawn,
            cause: None,
            reached_person: false,
            review_ms: Some(ms),
            person_ms: None,
            timing: None,
        };
        writer
            .append(context(), &withdrawn, None, build, 100)
            .unwrap();
    }
    writer
        .append(
            Scope {
                model: Some("other"),
                ..context()
            },
            &approved(0),
            None,
            "b",
            100,
        )
        .unwrap();
    for (time, per_build, signal) in [(100, 19, "too_few"), (101, 20, "review")] {
        let report = host.read(Scope::default(), "b", time).unwrap();
        assert_eq!(report.current.approvals.auto_review_ms.count, per_build + 1);
        let values = serde_json::to_value(report.comparisons).unwrap();
        let change = values
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["metric"] == "auto_review_latency")
            .unwrap();
        assert_eq!(change["groups"], 1);
        assert_eq!(change["per_build"], per_build);
        assert_eq!(change["signal"], signal);
    }
}

// spec[verify health.review.outcomes] spec[verify health.development.local]
#[test]
fn upgrading_health_keeps_partial_review_evidence_in_the_original_opt_in_window() {
    let fixture = Fixture::new();
    let host = fixture.health();
    host.configure(true).unwrap();
    let writer = host.writer().unwrap().unwrap();
    let event = |outcome, timing| Sample::Approval {
        mode: ReviewMode::Auto,
        outcome,
        reached_person: outcome == ReviewOutcome::Escalated,
        cause: (outcome == ReviewOutcome::Escalated).then_some(ReviewCause::JudgeUnavailable),
        review_ms: None,
        person_ms: None,
        timing,
    };
    let waiting = event(ReviewOutcome::Reviewing, None);
    writer
        .append(context(), &waiting, Some("old"), "v", 0)
        .unwrap();
    writer
        .db
        .exec_batch(
            "DROP INDEX sample_class;
            ALTER TABLE samples DROP COLUMN review_details;
            ALTER TABLE samples DROP COLUMN codex_review;
            ALTER TABLE samples DROP COLUMN review_timing;",
        )
        .unwrap();
    drop(writer);

    // An upgraded writer keeps older samples and can store a partial review.
    let writer = host.writer().unwrap().unwrap();
    let timing = ReviewTiming {
        lookup_ms: Some(0),
        judge_ms: Some(17),
        details: ReviewDetails {
            source: ReviewSource::Terminal,
            startup: Some(vapor_proto::session_approval::ReviewerStartup::Failed { spawn_ms: 13 }),
        },
        ..ReviewTiming::default()
    };
    let failed = event(ReviewOutcome::Escalated, Some(timing));
    assert!(
        writer
            .append(context(), &failed, Some("new"), "v", 20)
            .unwrap()
    );
    assert!(
        !writer
            .append(context(), &waiting, Some("new"), "v", 24)
            .unwrap()
    );
    let rows = writer
        .db
        .query("SELECT data FROM samples ORDER BY seq", &[])
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].json::<Sample>(0).unwrap(), waiting);
    assert_eq!(
        rows[1].json::<Sample>(0).unwrap(),
        event(ReviewOutcome::Escalated, None)
    );
    let a = host.read(context(), "v", 25).unwrap().current.approvals;
    assert_eq!(
        (a.oldest_review_age_secs, a.oldest_wait_age_secs),
        (Some(25), Some(5))
    );
    assert_eq!((a.untimed, a.failed, a.waiting), (2, 1, 1));
    assert_eq!(a.sources[&ReviewSource::Unmeasured], 1);
    assert_eq!(a.sources[&ReviewSource::Terminal], 1);
    assert_eq!(a.reviewer_starts.failed, 1);
    assert_eq!(a.reviewer_starts.spawn_ms.p95, Some(13));
    assert_eq!(a.reviewer_starts.first_output_ms.count, 0);
    assert_eq!(a.codex_review_turns, None);
    assert_eq!(a.causes[&ReviewCause::JudgeUnavailable], 1);
    assert_eq!(a.lookup_ms.p50, Some(0));
    assert_eq!(a.judge_ms.p95, Some(17));
    assert_eq!(a.verdict_delivery_ms.count, 0);
    assert_eq!(a.intervention.percent, Some(100.0));
    assert!(
        serde_json::from_str::<ReviewTiming>(r#"{"answer_expired":false,"command":"example"}"#)
            .is_err()
    );
    host.configure(false).unwrap();
    host.configure(true).unwrap();
    assert!(
        !writer
            .append(context(), &failed, Some("stale"), "v", 26)
            .unwrap()
    );
    assert_eq!(
        host.read(context(), "v", 26).unwrap().current.observations,
        0
    );
}
