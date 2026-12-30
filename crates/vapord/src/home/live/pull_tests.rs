// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Every pull request here is made up.

use super::*;
use crate::home::sessions::tests::task;
use crate::landing::{Forge, ForgeFuture, HeadAndChecks, MergeFailure, MergeFuture};
use serde_json::json;
use std::sync::{Arc, Mutex};
use vapor_core::RoutingPolicy;
use vapor_core::landing::Bucket::{Fail, Pass, Pending};
use vapor_core::landing::{Bucket, Check, CommitChecks, LandingState, PrState, PrView};
use vapor_proto::SessionId;
use vapor_store::landings::{LandingSave, NewLanding};

const URL: &str = "https://github.com/o/r/pull/7";

// [sessions.live] A held workflow can have zero checks or an earlier merge request.
#[test]
fn workflow_action_takes_precedence_over_check_and_merge_progress() {
    let check = format!("{}Cloud Build", vapor_core::landing::CHECK_ACTION);
    for detail in [vapor_core::landing::WORKFLOW_ACTION, &check] {
        for (phase, queued) in [
            (LandingPhase::Checking, false),
            (LandingPhase::Merging, false),
            (LandingPhase::Merging, true),
        ] {
            let mut watch = watch(phase, detail);
            watch.queued = queued;
            assert_eq!(
                landing_line(&watch).as_deref(),
                Some("CI needs action on o/r#7")
            );
            watch.cancelling = true;
            assert_eq!(landing_line(&watch).as_deref(), Some("o/r#7 cancelling"));
        }
    }
}

fn watch(phase: LandingPhase, detail: &str) -> vapor_store::landings::SessionLanding {
    vapor_store::landings::SessionLanding {
        session: "one".into(),
        repo: "o/r".into(),
        pr: 7,
        phase,
        queued: false,
        cancelling: false,
        state_json: json!({"detail": detail}).to_string(),
    }
}

// [sessions.live] A failed watch can stay open during a successful rerun.
#[test]
fn a_rerun_reports_its_latest_checks_without_copying_forge_text() {
    use vapor_core::landing::{RERUN_CONFLICT, RERUN_INCOMPLETE, RERUN_PASSED, RERUN_PENDING};
    for (detail, expected) in [
        (RERUN_CONFLICT, "checks passed, merge conflicts"),
        (RERUN_INCOMPLETE, "rerun incomplete"),
        (RERUN_PASSED, "rerun passed"),
        (RERUN_PENDING, "rerunning checks"),
        ("an untrusted job name", "checks failed"),
    ] {
        let line = landing_line(&watch(LandingPhase::Failed, detail));
        assert_eq!(line, Some(format!("o/r#7 {expected}")));
    }
    // What a check asks for is the work left after a failure that passed on retry.
    let asks = format!("{}an untrusted job name", vapor_core::landing::CHECK_ACTION);
    assert_eq!(
        landing_line(&watch(LandingPhase::Failed, &asks)).as_deref(),
        Some("CI needs action on o/r#7")
    );
}

/// A forge with one pull request and its checks.
struct OnePull(Mutex<(PrView, Vec<Bucket>)>);

impl Forge for OnePull {
    fn pr<'a>(&'a self, _: &'a str, _: u64) -> ForgeFuture<'a, PrView> {
        let pull = self.0.lock().unwrap().0.clone();
        Box::pin(async { Ok(pull) })
    }

    fn reviewed_pr_for_url<'a>(
        &'a self,
        _: &'a str,
        repo: &'a str,
        pr: u64,
    ) -> ForgeFuture<'a, PrView> {
        self.pr(repo, pr)
    }

    fn head_and_checks<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: u64,
    ) -> ForgeFuture<'a, HeadAndChecks> {
        let (pull, buckets) = self.0.lock().unwrap().clone();
        let check = |(number, bucket)| Check {
            name: format!("Check {number}"),
            bucket,
            workflow: String::new(),
            link: String::new(),
        };
        let checks: Vec<_> = buckets.into_iter().enumerate().map(check).collect();
        let checks = CommitChecks {
            sha: pull.head_sha.clone(),
            required: checks.iter().map(|check| check.name.clone()).collect(),
            checks,
        };
        Box::pin(async { Ok((pull, Ok(checks))) })
    }

    fn run_head<'a>(&'a self, _: &'a str, _: u64) -> ForgeFuture<'a, String> {
        Box::pin(async { Err("no run".into()) })
    }

    fn failed_log<'a>(&'a self, _: &'a str, _: u64) -> ForgeFuture<'a, String> {
        Box::pin(async { Err("no log".into()) })
    }

    fn queue_merge<'a>(&'a self, _: &'a str, _: u64, _: &'a str) -> MergeFuture<'a> {
        Box::pin(async { Err(MergeFailure::Refused("nobody asked".into())) })
    }

    fn recall_merge<'a>(&'a self, _: &'a str, _: u64) -> ForgeFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

/// A daemon with the session "a", which landed something before.
fn daemon() -> DaemonState {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let mut task = task("a");
    task.facets.insert(LANDING_FACET.into(), json!({}));
    state.hold_tasks().upsert(task);
    state
}

/// The session "a" lands a pull request from now on.
fn lands(state: &DaemonState, id: &str, pr: u64, stored: &str, now: Secs) {
    let landing = NewLanding {
        id,
        host: &state.host_id().0,
        repo: "o/r",
        pr,
        url: URL,
        merge: false,
        merge_method: "squash",
        upgrade_merge: false,
        preserve_merge: false,
        phase: "checking",
        state_json: stored,
        session: Some(("a", None)),
    };
    let store = state.vapor_store().unwrap();
    store.landing_register(&landing, now).unwrap();
}

/// A landing takes a step.
fn step(state: &DaemonState, id: &str, phase: &str, stored: &str, now: Secs) {
    let save = LandingSave {
        id,
        phase,
        head_sha: None,
        merge_sha: None,
        state_json: stored,
        next_poll: None,
    };
    let store = state.vapor_store().unwrap();
    store.landing_save(&save, now).unwrap();
    state.landing_notes().bump_changed();
}

#[tokio::test]
async fn a_line_follows_the_pull_request_from_its_first_check_to_its_end() {
    use PullState::*;
    let home = tempfile::tempdir().unwrap();
    let state = daemon().with_home_dir(home.path().to_owned());
    let pull = PrView {
        base_ref: "main".into(),
        state: PrState::Open,
        draft: false,
        merge_commit: None,
        head_sha: "aaa1".into(),
        labels: Vec::new(),
        auto_merge: false,
        in_merge_queue: false,
        conflicting: Some(false),
        action_required: Some(false),
        review: None,
    };
    let forge = Arc::new(OnePull(Mutex::new((pull, Vec::new()))));
    state.set_forge(forge.clone());
    let mut now = 1_800_000_000;
    let stored = LandingState::new("o/r", 7, URL, false, now);
    lands(
        &state,
        "l1",
        7,
        &serde_json::to_string(&stored).unwrap(),
        now,
    );

    let line = |state, passed, checks| {
        Some(Live::Pull {
            repo: matches!(state, Merged | ClosedUnmerged).then(|| "o/r".into()),
            number: 7,
            state,
            passed,
            checks,
        })
    };
    let mut pulls = Pulls::default();
    let first = &pulls.read(&state, "a")[0];
    assert_eq!(first.live(now), line(Checking, 0, 0));

    let same: fn(&mut PrView) = |_| {};
    for (change, checks, shown) in [
        (same, [Pass, Pending], line(Checking, 1, 2)),
        (same, [Pass, Pass], line(Ready, 2, 2)),
        // The first sight of a failure without a log can be wrong.
        (same, [Pass, Fail], line(Checking, 1, 2)),
        (same, [Pass, Fail], line(Failed, 1, 2)),
        // Another commit, and somebody asks the forge to merge it once its checks pass.
        (
            |pull| (pull.head_sha, pull.auto_merge) = ("bbb2".into(), true),
            [Pending, Pending],
            line(Checking, 0, 2),
        ),
        (
            |pull| pull.conflicting = Some(true),
            [Pass, Pending],
            line(Conflicting, 1, 2),
        ),
        (
            |pull| pull.conflicting = Some(false),
            [Pass, Pending],
            line(Checking, 1, 2),
        ),
        (same, [Pass, Pass], line(Ready, 2, 2)),
        (
            |pull| pull.state = PrState::Closed,
            [Pass, Pass],
            line(ClosedUnmerged, 2, 2),
        ),
    ] {
        {
            let mut forge = forge.0.lock().unwrap();
            change(&mut forge.0);
            forge.1 = checks.to_vec();
        }
        now += 600;
        state.landing_tick(now).await.unwrap();
        let pull = &pulls.read(&state, "a")[0];
        assert_eq!(pull.live(now), shown);
    }
    let pull = &pulls.read(&state, "a")[0];
    assert!(pull.live(now + AFTER - 1).is_some());
    assert_eq!(pull.live(now + AFTER * 2), None);
}

// [sessions.live] A person can come back to the same answer after a night away.
#[test]
fn a_result_newer_than_the_idle_turn_outlives_the_recent_activity_window() {
    let state = daemon();
    let mut a = task("a");
    a.state = vapor_proto::TaskState::Idle;
    a.facets.insert(LANDING_FACET.into(), json!({}));
    state.hold_tasks().upsert(a.clone());
    let mut pulls = Pulls::default();
    let later = 130 + 12 * 3600;
    lands(&state, "l1", 7, "{}", 100);
    step(&state, "l1", "merged", r#"{"merged_at":130}"#, 130);
    assert!(matches!(
        pulls.read(&state, "a")[0].live(later),
        Some(Live::Pull {
            repo: Some(ref repo),
            number: 7,
            state: PullState::Merged,
            ..
        }) if repo == "o/r"
    ));
    a.updated_at_secs = later;
    state.hold_tasks().upsert(a);
    assert!(pulls.read(&state, "a").is_empty());
}

// [sessions.live] A second result cannot displace the first. A new answer
// leaves both behind, even inside the ordinary recent-activity window.
#[test]
fn every_result_since_the_answer_survives_a_fresh_read() {
    let state = daemon();
    let mut a = task("a");
    a.state = vapor_proto::TaskState::Idle;
    a.updated_at_secs = 100;
    a.facets.insert(LANDING_FACET.into(), json!({}));
    state.hold_tasks().upsert(a.clone());
    lands(&state, "old", 6, "{}", 80);
    step(&state, "old", "merged", r#"{"merged_at":90}"#, 150);
    lands(&state, "one", 7, "{}", 91);
    lands(&state, "two", 8, "{}", 92);
    step(&state, "one", "merged", r#"{"merged_at":120}"#, 120);
    let mut pulls = Pulls::default();
    for cache in [&mut pulls, &mut Pulls::default()] {
        let mixed = cache.read(&state, "a");
        assert_eq!(mixed.len(), 2);
        assert_eq!((mixed[0].number, mixed[0].state), (8, PullState::Checking));
        assert_eq!((mixed[1].number, mixed[1].state), (7, PullState::Merged));
        assert!(mixed[1].live(120 + 12 * 3600).is_some());
    }
    step(
        &state,
        "two",
        "abandoned",
        r#"{"detail":"closed without merging"}"#,
        130,
    );
    for cache in [&mut pulls, &mut Pulls::default()] {
        let results = cache.read(&state, "a");
        assert_eq!(results.len(), 2);
        assert_eq!(
            (results[0].number, results[0].state),
            (8, PullState::ClosedUnmerged)
        );
        assert_eq!(
            (results[1].number, results[1].state),
            (7, PullState::Merged)
        );
        assert!(
            results
                .iter()
                .all(|pull| pull.live(130 + 12 * 3600).is_some())
        );
    }
    a.updated_at_secs = 131;
    state.hold_tasks().upsert(a);
    assert!(pulls.read(&state, "a").is_empty());
}

#[test]
fn one_that_goes_on_comes_before_one_that_ended() {
    let state = daemon();
    let mut pulls = Pulls::default();
    let mut shown = || {
        pulls
            .read(&state, "a")
            .first()
            .map(|pull| (pull.number, pull.state))
    };
    assert_eq!(shown(), None);
    lands(&state, "l1", 1, "{}", 100);
    lands(&state, "l2", 2, "{}", 110);
    lands(&state, "l3", 3, "{}", 120);
    step(&state, "l3", "merged", r#"{"merged_at":130}"#, 900);
    assert_eq!(shown(), Some((2, PullState::Checking)));
    step(&state, "l1", "advisory", r#"{"merged_at":200}"#, 200);
    assert_eq!(shown(), Some((2, PullState::Checking)));
    // Vapor stopped watching it. The one that ended last says more.
    step(&state, "l2", "abandoned", r#"{"detail":"cancelled"}"#, 300);
    assert_eq!(shown(), Some((1, PullState::Merged)));
}

#[tokio::test]
async fn a_new_conversation_leaves_the_pull_request_of_the_one_before() {
    let state = daemon();
    let mut a = task("a");
    a.session_id = Some(SessionId("wrapper".into()));
    a.facets.insert(LANDING_FACET.into(), json!({}));
    state.hold_tasks().upsert(a);
    lands(&state, "l1", 1, "{}", 100);
    let mut pulls = Pulls::default();
    assert!(!pulls.read(&state, "a").is_empty());
    state.reset_session_inbox("wrapper").unwrap();
    assert!(pulls.read(&state, "a").is_empty());
}

#[test]
fn the_store_is_read_when_it_has_the_step() {
    let state = daemon();
    lands(&state, "l1", 1, "{}", 100);
    let mut pulls = Pulls::default();
    let mut shown = || pulls.read(&state, "a").first().map(|pull| pull.state);
    assert_eq!(shown(), Some(PullState::Checking));
    // The session's record has it first.
    state.set_task_facet("a", LANDING_FACET, json!({"phase": "failed"}));
    assert_eq!(shown(), Some(PullState::Checking));
    step(&state, "l1", "failed", "{}", 110);
    assert_eq!(shown(), Some(PullState::Failed));

    // A session that landed nothing asks for nothing.
    state.hold_tasks().upsert(task("a"));
    assert_eq!(shown(), None);
}
