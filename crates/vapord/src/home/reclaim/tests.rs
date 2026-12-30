// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use std::fs;
use std::process::Command;

const CACHE_TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n";

fn git(dir: &Path, args: &[&str]) {
    assert!(
        Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "core.hooksPath=/dev/null"
            ])
            .args(args)
            .status()
            .unwrap()
            .success()
    );
}

fn daemon(home: &Path) -> DaemonState {
    DaemonState::new(Default::default(), Some(home.join("pool.json")), None)
        .with_home_dir(home.into())
}

#[test]
fn invalid_request_or_cancellation_leaves_schedules_off() {
    let home = tempfile::tempdir().unwrap();
    let state = daemon(home.path());
    for (path, days) in [
        ("/", 1),
        ("project", 7),
        ("/project", 0),
        ("/project", 366),
        ("/project\n", 1),
    ] {
        let project = Project {
            directory: path.into(),
            idle_days: days,
        };
        assert!(Checkout::open(&project).is_err());
    }
    assert_eq!(settings(&state), Ok(Settings::default()));
    assert_eq!(pause(&state, None), Ok(status(Settings::default())));
}

#[tokio::test]
async fn slow_scans_exclude_each_other_but_the_person_can_pause() {
    let home = tempfile::tempdir().unwrap();
    let state = daemon(home.path());
    let _permit = state.home_signal().reclaim.busy.lock().await;
    assert!(worker(&state, |_, _| Ok(())).await.is_err());
    for action in [Action::Pause { directory: None }, Action::Status] {
        assert_eq!(
            act(&state, action).await.unwrap(),
            HomeReply::Reclaim {
                report: Box::new(status(Settings::default())),
            }
        );
    }
}

// [shepherd.disk] Exercise Git's ignore and index semantics, then restart
// with the same database. Recent fixtures never need the host's lsof.
#[test]
#[ignore = "starts Git processes"]
fn schedule_binds_the_reviewed_paths_and_stops_after_a_pause_or_replacement() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().canonicalize().unwrap().join("project");
    let cache = dir.join("target/debug/incremental");
    let source = cache.join("work.bin");
    fs::create_dir_all(&cache).unwrap();
    fs::write(dir.join("Cargo.toml"), "").unwrap();
    fs::write(dir.join("target/CACHEDIR.TAG"), CACHE_TAG).unwrap();
    fs::write(&source, "warm cache").unwrap();
    fs::write(dir.join(".gitignore"), "/target/\n/.next/\n/.test/\n").unwrap();
    git(&dir, &["init", "-q"]);
    git(&dir, &["add", ".gitignore", "Cargo.toml"]);
    git(&dir, &["commit", "-qm", "fixture"]);

    let state = daemon(home.path());
    let project = Project {
        directory: dir.to_str().unwrap().into(),
        idle_days: 7,
    };
    let preview = || {
        manual(
            &state,
            Action::Preview {
                project: project.clone(),
            },
            &|| Ok(()),
        )
        .unwrap()
    };
    let Report::Preview {
        run,
        plan: Some(plan),
    } = preview()
    else {
        panic!()
    };
    assert_eq!(run.caches.len(), 1);
    assert_eq!(run.caches[0].outcome, Outcome::Skipped);
    assert!(run.caches[0].reason.as_ref().unwrap().contains("recent"));
    assert_eq!(settings(&state).unwrap(), Settings::default());
    let apply = Action::Apply {
        project: project.clone(),
        plan: plan.clone(),
    };
    assert!(manual(&state, apply, &|| Ok(())).is_err());

    let enroll = Action::Schedule {
        project: project.clone(),
        plan: plan.clone(),
        below_bytes: u64::MAX,
    };
    assert_eq!(
        manual(&state, enroll.clone(), &|| Err(STOPPED)),
        Err(STOPPED)
    );
    assert_eq!(settings(&state).unwrap(), Settings::default());
    manual(&state, enroll.clone(), &|| Ok(())).unwrap();
    let before = settings(&state).unwrap();
    assert_eq!(before.jobs[0].schedule.caches, ["target/debug/incremental"]);
    let due = before.jobs[0].schedule.next_check_secs;
    drop(state);

    let state = daemon(home.path());
    assert_eq!(settings(&state).unwrap(), before);
    let test = dir.join(".test/cache");
    fs::create_dir_all(&test).unwrap();
    fs::write(test.join("CACHEDIR.TAG"), CACHE_TAG).unwrap();
    fs::create_dir_all(dir.join(".next/cache")).unwrap();
    fs::write(dir.join("package.json"), "{}").unwrap();
    fs::write(dir.join("bun.lock"), "").unwrap();
    assert_eq!(manual(&state, enroll, &|| Ok(())), Err(CHANGED));
    scheduled(&state, before.clone(), due - 1, &|| Ok(())).unwrap();
    assert_eq!(settings(&state).unwrap(), before);
    scheduled(&state, before, due, &|| Ok(())).unwrap();
    let checked = settings(&state).unwrap();
    let schedule = &checked.jobs[0].schedule;
    assert_eq!(schedule.next_check_secs, due + HOUR);
    let rows = &schedule.last.as_ref().unwrap().caches;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].relative, "target/debug/incremental");
    assert_eq!(rows[0].outcome, Outcome::Skipped);
    assert!(source.is_file());

    let mut ample = checked.clone();
    ample.jobs[0].schedule.below_bytes = 1;
    save(&state, &checked, &ample).unwrap();
    scheduled(&state, ample, due + HOUR, &|| Ok(())).unwrap();
    let before = settings(&state).unwrap();
    assert_eq!(
        before.jobs[0]
            .schedule
            .last
            .as_ref()
            .unwrap()
            .reason
            .as_deref(),
        Some(ENOUGH)
    );

    git(&dir, &["add", "-f", "target/debug/incremental/work.bin"]);
    let Report::Preview { run, .. } = manual(
        &state,
        Action::Preview {
            project: project.clone(),
        },
        &|| Ok(()),
    )
    .unwrap() else {
        panic!()
    };
    assert!(!run.caches[0].can_schedule);
    assert!(run.caches[0].reason.as_ref().unwrap().contains("tracks"));

    let moved = home.path().join("old");
    fs::rename(&dir, &moved).unwrap();
    fs::create_dir(&dir).unwrap();
    fs::rename(moved.join(".git"), dir.join(".git")).unwrap();
    scheduled(&state, before, due + 2 * HOUR, &|| Ok(())).unwrap();
    let stale = settings(&state).unwrap();
    assert!(
        stale.jobs[0]
            .schedule
            .last
            .as_ref()
            .unwrap()
            .reason
            .as_ref()
            .unwrap()
            .contains("changed")
    );
    pause(&state, Some(&project.directory)).unwrap();
    assert_eq!(
        scheduled(&state, stale, due + 3 * HOUR, &|| Ok(())),
        Err(PAUSED)
    );
    assert!(settings(&state).unwrap().jobs.is_empty());
    assert!(moved.join("target/debug/incremental/work.bin").is_file());
}

// [shepherd.disk] A test run can leave both disposable files and the only
// copy of a report. Never infer permission from an ignored parent.
#[test]
#[ignore = "starts Git processes"]
fn test_output_needs_a_dedicated_ignored_cache_with_its_own_tag() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().canonicalize().unwrap().join("project");
    let output = dir.join(".test");
    let cache = output.join("cache");
    let report = output.join("results.json");
    let marker = cache.join("CACHEDIR.TAG");
    fs::create_dir_all(&output).unwrap();
    fs::write(&report, "only copy").unwrap();
    fs::write(output.join("CACHEDIR.TAG"), CACHE_TAG).unwrap();
    fs::write(dir.join(".gitignore"), "/.test/\n").unwrap();
    git(&dir, &["init", "-q"]);
    git(&dir, &["add", ".gitignore"]);
    git(&dir, &["commit", "-qm", "fixture"]);

    let state = daemon(home.path());
    let project = Project {
        directory: dir.to_str().unwrap().into(),
        idle_days: 7,
    };
    let preview = || {
        scan(
            &state,
            project.clone(),
            DaemonState::now_secs(),
            None,
            &|| Ok(()),
        )
        .unwrap()
    };
    let skipped = || {
        let plan = preview();
        assert!(plan.ready.is_empty());
        assert!(plan.id("host").unwrap().is_none());
        assert_eq!(plan.run.caches.len(), 1);
        assert_eq!(plan.run.caches[0].outcome, Outcome::Skipped);
    };
    skipped();
    fs::create_dir(&cache).unwrap();
    skipped();
    fs::write(&marker, "test report").unwrap();
    skipped();
    fs::write(&marker, CACHE_TAG).unwrap();
    let reviewed = preview();
    let row = &reviewed.run.caches[0];
    assert_eq!(row.relative, ".test/cache");
    assert!(row.can_schedule);
    assert!(row.reason.as_ref().unwrap().contains("recent"));
    reviewed
        .enroll(&state, &Settings::default(), u64::MAX)
        .unwrap();
    let jobs = settings(&state).unwrap();
    let schedule = &jobs.jobs[0].schedule;
    assert_eq!(schedule.caches, [".test/cache"]);

    let rule = CACHES.iter().find(|rule| rule.0 == ".test/cache").unwrap();
    let staged = output.join(".vapor-reclaim-cache");
    fs::rename(&cache, &staged).unwrap();
    rule.confirm(&dir).unwrap();
    skipped();
    fs::remove_file(staged.join("CACHEDIR.TAG")).unwrap();
    assert!(rule.confirm(&dir).is_err());
    fs::rename(&staged, &cache).unwrap();
    scheduled(&state, jobs.clone(), schedule.next_check_secs, &|| Ok(())).unwrap();
    let saved = settings(&state).unwrap();
    let last = saved.jobs[0].schedule.last.as_ref().unwrap();
    assert!(!last.caches[0].can_schedule);
    assert!(cache.is_dir());

    fs::write(&marker, CACHE_TAG).unwrap();
    fs::write(dir.join(".gitignore"), "").unwrap();
    skipped();
    fs::write(dir.join(".gitignore"), "/.test/\n").unwrap();
    git(&dir, &["add", "-f", ".test/cache/CACHEDIR.TAG"]);
    skipped();
    assert_eq!(fs::read_to_string(report).unwrap(), "only copy");
}

fn fixture_plan() -> Plan {
    let project = Project {
        directory: "/checkout".into(),
        idle_days: 7,
    };
    let mut run = empty(project, 1);
    run.caches.push(Cache {
        relative: ".next/cache".into(),
        outcome: Outcome::Skipped,
        can_schedule: true,
        reason: Some("Recent changes.".into()),
        estimated_bytes: None,
    });
    Plan {
        run,
        checkout: Checkout {
            root: "/checkout".into(),
            repository: "/checkout/.git".into(),
            identity: (1, 2),
            shared: (1, 3),
        },
        ready: vec![],
    }
}

// [shepherd.disk]
#[test]
fn a_pause_during_the_first_scan_prevents_a_late_enrollment() {
    let home = tempfile::tempdir().unwrap();
    let state = daemon(home.path());
    let before = settings(&state).unwrap();
    let plan = fixture_plan();
    assert_ne!(plan.id("first").unwrap(), plan.id("second").unwrap());
    let mut edited = fixture_plan();
    edited.run.project.idle_days = 1;
    assert_ne!(plan.id("first").unwrap(), edited.id("first").unwrap());
    pause(&state, None).unwrap();
    assert_eq!(plan.enroll(&state, &before, 1), Err(PAUSED));
    assert!(settings(&state).unwrap().jobs.is_empty());
}

#[test]
fn an_interrupted_removal_survives_restart_and_is_never_replayed() {
    let home = tempfile::tempdir().unwrap();
    let state = daemon(home.path());
    fixture_plan()
        .enroll(&state, &settings(&state).unwrap(), 1)
        .unwrap();
    let mut current = settings(&state).unwrap();
    let mut run = fixture_plan().run;
    run.caches[0].outcome = Outcome::Removing;
    record(&state, &mut current, Some(0), &run).unwrap();
    drop(state);
    let state = daemon(home.path());
    let current = settings(&state).unwrap();
    assert!(current.jobs[0].schedule.suspended());
    scheduled(&state, current.clone(), 10 * HOUR, &|| panic!()).unwrap();
    assert_eq!(settings(&state).unwrap(), current);
    pause(&state, None).unwrap();
    assert_eq!(settings(&state).unwrap().last_apply, Some(run));
}

#[test]
fn missing_startup_inventory_blocks_scans_but_leaves_status_and_pause_available() {
    let home = tempfile::tempdir().unwrap();
    let state = daemon(home.path());
    let plan = fixture_plan();
    let project = plan.run.project.clone();
    plan.enroll(&state, &settings(&state).unwrap(), 1).unwrap();
    missing_wrappers(&state);
    assert!(matches!(
        manual(&state, Action::Preview { project }, &|| Ok(())),
        Err(INCOMPLETE)
    ));
    let Report::Status { schedules, .. } = manual(&state, Action::Status, &|| Ok(())).unwrap()
    else {
        panic!()
    };
    assert_eq!(schedules.len(), 1);
    pause(&state, None).unwrap();
    assert!(settings(&state).unwrap().jobs.is_empty());
}
