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
            worktrees: false,
        };
        assert!(Checkout::open(&project).is_err());
    }
    assert_eq!(settings(&state), Ok(Settings::default()));
    pause(&state, None).unwrap();
    assert!(settings(&state).unwrap().policy().paused);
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
                report: Box::new(status(&state, settings(&state).unwrap())),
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
        worktrees: false,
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
        worktrees: false,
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
        worktrees: false,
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
    record(&state, &mut current, Some(0), &run, false).unwrap();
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
fn interrupted_manual_worktree_cleanup_blocks_automatic_retries() {
    use vapor_proto::reclaim::{Worktree, WorktreeResult};
    let home = tempfile::tempdir().unwrap();
    let state = daemon(home.path());
    change(&state, None, false, false).unwrap();
    let mut current = settings(&state).unwrap();
    let mut project = fixture_plan().run.project;
    project.worktrees = true;
    let mut run = empty(project, 1);
    run.worktrees.push(WorktreeResult {
        worktree: Worktree {
            directory: "/copy".into(),
            branch: "topic".into(),
            head: "a".repeat(40),
            fingerprint: "test".into(),
        },
        outcome: Outcome::Removing,
        can_schedule: false,
        reason: None,
        estimated_bytes: None,
    });
    record(&state, &mut current, None, &run, false).unwrap();
    drop(state);
    let state = daemon(home.path());
    let mut current = settings(&state).unwrap();
    assert!(current.policy().suspended);
    // A separate successful manual run cannot acknowledge the interruption.
    run.checked_at_secs += 1;
    run.worktrees[0].outcome = Outcome::Removed;
    record(&state, &mut current, None, &run, true).unwrap();
    assert!(current.policy().suspended);
    change(&state, None, false, false).unwrap();
    assert!(!settings(&state).unwrap().policy().suspended);
}

#[tokio::test]
async fn interrupted_scans_advance_past_the_first_copy_in_each_batch() {
    use crate::home::sessions::tests::task;
    use vapor_proto::TaskState;
    let home = tempfile::tempdir().unwrap();
    let root = home.path().canonicalize().unwrap();
    let state = daemon(&root);
    crate::home::missions::set_shepherd(&state, true)
        .await
        .unwrap();
    for i in 0..32 {
        let name = format!("copy-{i}");
        let path = root.join(&name);
        fs::create_dir(&path).unwrap();
        fs::write(path.join(".git"), "unavailable").unwrap();
        let mut owner = task(&name);
        owner.host_id = Some(state.host_id().clone());
        owner.state = TaskState::Exited;
        owner.created_at_secs = 1;
        owner.updated_at_secs = 2;
        owner.cwd = path.to_str().unwrap().to_owned();
        state.hold_tasks().upsert(owner);
    }
    for i in 1..=2 {
        let current = settings(&state).unwrap();
        let stop = || {
            if settings(&state)?.automatic != current.automatic {
                Err(STOPPED)
            } else {
                Ok(())
            }
        };
        assert_eq!(
            scheduled(&state, current.clone(), (8 * 24 + i) * HOUR, &stop),
            Err(STOPPED)
        );
        assert_eq!(settings(&state).unwrap().scan_start, i as usize);
    }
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

// [shepherd.disk]
#[test]
#[ignore = "starts Git processes and checks visible open files"]
fn reviewed_worktrees_age_after_merge_and_survive_reuse_or_interruption() {
    use crate::home::sessions::tests::task;
    use vapor_proto::TaskState;
    let home = tempfile::tempdir().unwrap();
    let root = home.path().canonicalize().unwrap();
    let main = root.join("app");
    let tree = root.join("topic copy");
    let place = tree.to_str().unwrap();
    fs::create_dir(&main).unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    fs::write(main.join(".gitignore"), "/report\n").unwrap();
    git(&main, &["add", ".gitignore"]);
    git(&main, &["commit", "-qm", "base"]);
    git(&main, &["worktree", "add", "-q", "-b", "test-topic", place]);
    fs::write(tree.join("work"), "saved").unwrap();
    git(&tree, &["add", "work"]);
    git(&tree, &["commit", "-qm", "feature"]);
    let state = daemon(home.path());
    let now = DaemonState::now_secs();
    let later = now + 8 * 24 * HOUR;
    let mut owner = task("editor");
    owner.host_id = Some(state.host_id().clone());
    owner.state = TaskState::Exited;
    owner.cwd = place.to_owned();
    owner.updated_at_secs = now;
    let project = Project {
        directory: main.to_str().unwrap().to_owned(),
        idle_days: 7,
        worktrees: true,
    };
    let preview = |time| scan(&state, project.clone(), time, None, &|| Ok(())).unwrap();
    assert!(scan(&state, project.clone(), 1, None, &|| Ok(())).is_err());
    assert!(preview(later).run.worktrees.is_empty());
    state.hold_tasks().upsert(owner.clone());
    assert!(preview(later).id("host").unwrap().is_none());
    // Another local branch named main is not the owning checkout.
    git(&main, &["branch", "-m", "master"]);
    git(&main, &["branch", "main", "test-topic"]);
    assert!(preview(later).id("host").unwrap().is_none());
    git(&main, &["merge", "--ff-only", "test-topic"]);
    assert_eq!(preview(later).ready.len(), 1);
    // A local merge cannot stand in for an unknown remote default.
    git(&main, &["remote", "add", "origin", "../remote.git"]);
    git(
        &main,
        &["update-ref", "refs/remotes/origin/main", "test-topic"],
    );
    assert!(preview(later).id("host").unwrap().is_none());
    git(
        &main,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    assert_eq!(preview(later).ready.len(), 1);
    fs::remove_file(main.join(".git/logs/refs/remotes/origin/main")).unwrap();
    let missing = preview(later);
    assert!(missing.id("host").unwrap().is_none());
    assert!(
        missing.run.worktrees[0]
            .reason
            .as_deref()
            .unwrap()
            .contains("reflog")
    );
    git(&main, &["remote", "remove", "origin"]);
    let reviewed = preview(now);
    assert_eq!(reviewed.run.worktrees.len(), 1);
    assert!(reviewed.run.worktrees[0].can_schedule, "{:?}", reviewed.run);
    assert!(reviewed.ready.is_empty());
    assert!(preview(now + 7 * 24 * HOUR - 1).ready.is_empty());
    let old = preview(later);
    assert_eq!(old.ready.len(), 1, "{:?}", old.run);
    assert_eq!(old.id("here").unwrap(), preview(later).id("here").unwrap());
    assert!(settings(&state).unwrap().jobs.is_empty());
    fs::write(tree.join("report"), "keep me").unwrap();
    assert!(preview(later).id("host").unwrap().is_none());
    assert!(
        apply(&state, settings(&state).unwrap(), None, old, &|| Ok(()))
            .unwrap()
            .outcomes()
            .any(|o| *o == Outcome::Stopped)
    );
    assert_eq!(fs::read(tree.join("report")).unwrap(), b"keep me");
    fs::remove_file(tree.join("report")).unwrap();
    fs::write(tree.join("work"), "local changes").unwrap();
    assert!(preview(later).id("host").unwrap().is_none());
    git(&tree, &["update-index", "--assume-unchanged", "work"]);
    assert!(preview(later).id("host").unwrap().is_none());
    assert_eq!(fs::read(tree.join("work")).unwrap(), b"local changes");
    git(&tree, &["update-index", "--no-assume-unchanged", "work"]);
    fs::write(tree.join("work"), "saved").unwrap();
    git(&main, &["worktree", "lock", place]);
    assert!(preview(later).id("host").unwrap().is_none());
    git(&main, &["worktree", "unlock", place]);
    for status in [TaskState::Idle, TaskState::Failed] {
        owner.state = status;
        state.hold_tasks().upsert(owner.clone());
        assert!(preview(later).id("host").unwrap().is_none());
    }
    owner.state = TaskState::Exited;
    owner.updated_at_secs = later;
    state.hold_tasks().upsert(owner.clone());
    assert!(preview(later).ready.is_empty());
    owner.updated_at_secs = now;
    state.hold_tasks().upsert(owner.clone());
    let fresh = preview(later);
    assert_eq!(fresh.ready.len(), 1, "{:?}", fresh.run);
    let current = settings(&state).unwrap();
    let result = apply(&state, current, None, fresh, &|| {
        if !tree.exists() {
            return Err(STOPPED);
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(result.worktrees[0].outcome, Outcome::Stopped);
    assert!(tree.join("work").is_file());
    preview(now)
        .enroll(&state, &settings(&state).unwrap(), u64::MAX)
        .unwrap();
    let job = settings(&state).unwrap();
    assert_eq!(job.jobs[0].schedule.worktrees.len(), 1);
    // Same name, branch, content, and commit in a different checkout.
    git(&main, &["worktree", "remove", place]);
    git(&main, &["worktree", "add", "-q", place, "test-topic"]);
    scheduled(&state, job, later, &|| Ok(())).unwrap();
    assert!(tree.is_dir());
    let stale = settings(&state).unwrap();
    assert_eq!(
        stale.jobs[0].schedule.last.as_ref().unwrap().worktrees[0]
            .reason
            .as_deref(),
        Some(CHANGED)
    );
    pause(&state, None).unwrap();
    preview(now)
        .enroll(&state, &settings(&state).unwrap(), u64::MAX)
        .unwrap();
    let job = settings(&state).unwrap();
    git(&tree, &["commit", "-qm", "another commit", "--allow-empty"]);
    scheduled(&state, job, later, &|| Ok(())).unwrap();
    assert!(tree.is_dir());
    pause(&state, None).unwrap();
    git(&main, &["merge", "--ff-only", "test-topic"]);
    preview(now)
        .enroll(&state, &settings(&state).unwrap(), u64::MAX)
        .unwrap();
    scheduled(&state, settings(&state).unwrap(), later, &|| Ok(())).unwrap();
    let saved = settings(&state).unwrap();
    assert!(saved.jobs.is_empty(), "{saved:?}");
    let result = saved.last_apply.unwrap();
    assert_eq!(result.worktrees[0].outcome, Outcome::Removed);
    assert!(!tree.exists());
    assert!(state.get_task("editor").is_some());
    git(&main, &["worktree", "add", "-q", place, "test-topic"]);
    assert_eq!(fs::read(tree.join("work")).unwrap(), b"saved");
    drop(state);
    let saved = settings(&daemon(home.path())).unwrap();
    assert_eq!(
        saved.worktree_history[0].worktrees[0].outcome,
        Outcome::Removed
    );
}

// [shepherd.disk] A squash merge need not make the head an ancestor of main.
#[test]
#[ignore = "starts Git processes and checks visible open files"]
fn squash_merge_needs_the_ended_sessions_exact_head_and_age() {
    use crate::home::sessions::tests::task;
    use vapor_proto::{LANDING_FACET, LandingPhase, TaskState};
    use vapor_store::landings::{LandingSave, NewLanding};
    let home = tempfile::tempdir().unwrap();
    let root = home.path().canonicalize().unwrap();
    let main = root.join("app");
    let tree = root.join("change");
    let place = tree.to_str().unwrap();
    fs::create_dir(&main).unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    git(&main, &["commit", "--allow-empty", "-qm", "base"]);
    git(&main, &["worktree", "add", "-q", "-b", "change", place]);
    git(&tree, &["commit", "--allow-empty", "-qm", "work"]);
    let head = crate::shepherd_sweep::run_git(
        &tree,
        &["rev-parse", "HEAD"],
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    let head = head.trim_end();
    let state = daemon(home.path());
    let now = DaemonState::now_secs();
    let later = now + 8 * 24 * HOUR;
    let mut owner = task("owner");
    owner.host_id = Some(state.host_id().clone());
    owner.state = TaskState::Exited;
    owner.cwd = place.into();
    let db = state.vapor_store().unwrap();
    let url = "https://github.com/example/app/pull/9";
    let mut landing = vapor_core::landing::LandingState::new("example/app", 9, url, false, now);
    landing.phase = LandingPhase::Merged;
    let new = NewLanding {
        id: "land",
        host: &state.host_id().0,
        repo: "example/app",
        pr: 9,
        url,
        merge: false,
        merge_method: "squash",
        upgrade_merge: false,
        preserve_merge: false,
        phase: "checking",
        state_json: "{}",
        session: Some(("owner", None)),
    };
    db.landing_register(&new, now).unwrap();
    let mut save = |sha: &str, when| {
        landing.head_sha = sha.into();
        landing.merged_head = Some(sha.into());
        assert!(
            db.landing_save(
                &LandingSave {
                    id: "land",
                    phase: "merged",
                    head_sha: Some(sha),
                    merge_sha: None,
                    state_json: &serde_json::to_string(&landing).unwrap(),
                    next_poll: None
                },
                when
            )
            .unwrap()
        );
    };
    let project = Project {
        directory: main.to_str().unwrap().to_owned(),
        idle_days: 7,
        worktrees: true,
    };
    let preview = || scan(&state, project.clone(), later, None, &|| Ok(())).unwrap();
    owner.facets.insert(
        LANDING_FACET.into(),
        serde_json::json!({
            "repo": "example/app", "pr": 9, "url": url, "phase": "merged",
            "checks_passed": 1, "checks_total": 1
        }),
    );
    state.hold_tasks().upsert(owner.clone());
    save(&"a".repeat(40), now);
    assert!(preview().id("host").unwrap().is_none());
    save(head, later);
    let recent = preview();
    assert!(recent.run.worktrees[0].can_schedule, "{:?}", recent.run);
    assert!(recent.ready.is_empty());
    save(head, now);
    let old = preview();
    assert_eq!(old.ready.len(), 1, "{:?}", old.run);
    owner
        .facets
        .insert(LANDING_FACET.into(), serde_json::Value::Null);
    state.hold_tasks().upsert(owner);
    assert!(preview().id("host").unwrap().is_none());
    let result = apply(&state, settings(&state).unwrap(), None, old, &|| Ok(())).unwrap();
    assert_eq!(result.worktrees[0].outcome, Outcome::Stopped);
    assert!(tree.exists());
}

// [shepherd.disk] No preview, enrollment, or explicit directory is needed.
#[tokio::test]
#[ignore = "starts Git processes and checks visible open files"]
async fn shepherd_finds_merged_session_worktrees_on_its_own() {
    use crate::home::sessions::tests::task;
    use vapor_proto::TaskState;
    let home = tempfile::tempdir().unwrap();
    let root = home.path().canonicalize().unwrap();
    let main = root.join("app");
    fs::create_dir(&main).unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    fs::create_dir(main.join("src")).unwrap();
    fs::write(main.join("src/file"), "one").unwrap();
    git(&main, &["add", "src/file"]);
    git(&main, &["commit", "-qm", "one"]);
    let first = root.join("a");
    let second = root.join("b");
    for path in [&first, &second] {
        git(&main, &["worktree", "add", "-q", path.to_str().unwrap()]);
    }
    let ended = DaemonState::now_secs() + 2;
    let later = ended + 8 * 24 * HOUR;
    let open = || {
        let state = daemon(&root);
        for (name, path) in [("first", &first), ("second", &second)] {
            let mut owner = task(name);
            owner.state = TaskState::Exited;
            owner.host_id = Some(state.host_id().clone());
            owner.created_at_secs = ended - 1;
            owner.updated_at_secs = ended;
            owner.cwd = path.join("src").to_str().unwrap().to_owned();
            state.hold_tasks().upsert(owner);
        }
        state
    };
    let tick = |state: &DaemonState, at| {
        scheduled(state, settings(state).unwrap(), at, &|| Ok(())).unwrap()
    };
    let state = open();
    tick(&state, later);
    assert!(first.exists() && second.exists());
    crate::home::missions::set_shepherd(&state, true)
        .await
        .unwrap();
    tick(&state, ended + 6 * 24 * HOUR);
    assert!(first.exists() && second.exists());
    tick(&state, later);
    assert_ne!(
        first.exists(),
        second.exists(),
        "expected one automatic removal"
    );
    assert!(settings(&state).unwrap().jobs.is_empty());
    drop(state);
    let state = open();
    tick(&state, later + HOUR - 1);
    assert_ne!(first.exists(), second.exists());
    tick(&state, later + HOUR);
    assert!(!first.exists() && !second.exists());
    assert!(main.join("src/file").is_file());
    assert_eq!(settings(&state).unwrap().worktree_history.len(), 2);
    assert!(state.get_task("first").is_some());
    git(
        &main,
        &["worktree", "add", "-q", first.to_str().unwrap(), "a"],
    );
    assert_eq!(fs::read(first.join("src/file")).unwrap(), b"one");

    // An old session at the same path does not own this replacement.
    let mut owner = state.get_task("first").unwrap();
    owner.updated_at_secs = DaemonState::now_secs() - 60;
    owner.created_at_secs = owner.updated_at_secs - 60;
    state.hold_tasks().upsert(owner.clone());
    tick(&state, later + 2 * HOUR);
    assert!(first.is_dir());
    assert_eq!(settings(&state).unwrap().worktree_history.len(), 2);

    // Another session really did use the replacement. Exclusions, an
    // explicit schedule, and a global pause must all win over discovery.
    owner.updated_at_secs = DaemonState::now_secs() + 2;
    owner.created_at_secs = owner.updated_at_secs - 1;
    state.hold_tasks().upsert(owner);
    let dir = main.to_str().unwrap();
    let control = |directory: Option<&str>, paused| {
        manual(
            &state,
            Action::Automatic {
                directory: directory.map(str::to_owned),
                paused,
            },
            &|| Ok(()),
        )
    };
    control(Some(dir), true).unwrap();
    tick(&state, later + 3 * HOUR);
    assert!(first.exists());
    control(Some(dir), false).unwrap();
    let project = Project {
        directory: dir.into(),
        idle_days: 30,
        worktrees: true,
    };
    let plan = scan(&state, project, later, None, &|| Ok(())).unwrap();
    assert!(plan.run.worktrees[0].can_schedule);
    plan.enroll(&state, &settings(&state).unwrap(), 1).unwrap();
    assert!(control(Some(dir), false).is_err());
    tick(&state, later + 4 * HOUR);
    tick(&state, later + 4 * HOUR + 60);
    assert!(first.exists());
    pause(&state, Some(dir)).unwrap();
    control(None, true).unwrap();
    control(None, false).unwrap();
    assert!(settings(&state).unwrap().policy().excluded.contains(dir));
    control(Some(dir), false).unwrap();
    control(None, true).unwrap();
    tick(&state, later + 6 * HOUR);
    assert!(first.exists());
    control(None, false).unwrap();

    // Stop the pass while the directory is staged. Roll back the move,
    // persist the failure, and never repeat it unattended after a restart.
    scheduled(&state, settings(&state).unwrap(), later + 7 * HOUR, &|| {
        if first.exists() { Ok(()) } else { Err(STOPPED) }
    })
    .unwrap();
    assert!(first.join("src/file").is_file());
    drop(state);
    let state = open();
    let saved = settings(&state).unwrap();
    assert!(saved.policy().suspended);
    assert!(saved.worktree_history[0].automatic);
    assert_eq!(
        saved.worktree_history[0].worktrees[0].outcome,
        Outcome::Stopped
    );
    scheduled(&state, saved, later + 9 * HOUR, &|| panic!("replayed")).unwrap();
    crate::home::missions::set_shepherd(&state, false)
        .await
        .unwrap();
    change(&state, None, false, false).unwrap();
    tick(&state, later + 10 * HOUR);
    assert!(first.is_dir());
}

// [shepherd.disk] A late exit receipt says nothing about the checkout at
// startup. Resolving a redirected folder today does not prove past use.
#[tokio::test]
#[ignore = "starts Git processes and checks visible open files"]
async fn automatic_cleanup_requires_the_original_checkout_at_session_start() {
    use crate::home::sessions::tests::task;
    use vapor_proto::TaskState;
    let home = tempfile::tempdir().unwrap();
    let root = home.path().canonicalize().unwrap();
    let main = root.join("main");
    fs::create_dir(&main).unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    git(&main, &["commit", "--allow-empty", "-qm", "start"]);
    let replacement = root.join("replacement");
    let other = root.join("other");
    for path in [&replacement, &other] {
        git(&main, &["worktree", "add", "-q", path.to_str().unwrap()]);
    }
    let alias = root.join("old");
    vapor_os::update::symlink(&other, &alias).unwrap();
    let state = daemon(&root);
    crate::home::missions::set_shepherd(&state, true)
        .await
        .unwrap();
    let now = DaemonState::now_secs();
    let owner = |name: &str, path: &Path, started| {
        let mut task = task(name);
        task.state = TaskState::Exited;
        task.host_id = Some(state.host_id().clone());
        task.created_at_secs = started;
        task.updated_at_secs = now + 5;
        task.cwd = path.to_str().unwrap().to_owned();
        state.hold_tasks().upsert(task);
    };
    owner("lost", &replacement, now - 60);
    owner("redirected", &alias, now + 2);
    let tick = |hour: u64| {
        scheduled(
            &state,
            settings(&state).unwrap(),
            now + (8 * 24 + hour) * HOUR,
            &|| Ok(()),
        )
        .unwrap();
    };
    tick(0);
    tick(1);
    assert_eq!((replacement.exists(), other.exists()), (true, true));
    assert!(settings(&state).unwrap().worktree_history.is_empty());
    owner("current", &replacement, now + 2);
    tick(2);
    assert!(!replacement.exists() && other.exists());
}
