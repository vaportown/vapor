// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use vapor_proto::work::Target;

const PROJECT: &str = "git:/app";
const TITLE: &str = "Repair retries";

fn session() -> Subject {
    Subject::Session("author".into())
}

fn start(db: &VaporStore) -> Record {
    db.work_start(&session(), PROJECT, "a", TITLE, "Reproduce", 10, "/app")
        .unwrap()
}

// [work.request]
#[test]
fn origin_and_revision_identify_retries_even_after_transfer_and_restart() {
    let dir = crate::TestDir::new("work");
    let path = dir.join("store");
    let db = VaporStore::open(&path, "local").unwrap();
    let first = start(&db);
    let concurrent = VaporStore::open(&path, "local").unwrap();
    let before = start(&concurrent);
    assert_eq!(before, first);
    let to = Subject::Session("other".into());
    let transfer = Edit::Transfer { to: to.clone() };
    let write = |db: &VaporStore, actor, revision, edit: &Edit| {
        db.work_change(first.id, revision, actor, edit, 15, None, None, |record| {
            record.owner = to.clone();
            Ok(())
        })
    };
    let moved = write(&db, "person", first.revision, &transfer).unwrap();
    assert!(write(&concurrent, "person", before.revision, &Edit::Cancel).is_err());
    assert_eq!(concurrent.work_get(first.id).unwrap(), moved);
    drop(concurrent);
    drop(db);
    let db = VaporStore::open(&path, "local").unwrap();
    assert!(db.work_list(Some(&session())).unwrap().is_empty());
    assert_eq!(
        db.work_list(Some(&to)).unwrap(),
        std::slice::from_ref(&moved)
    );
    assert_eq!(start(&db), moved);
    assert!(
        db.work_start(&session(), PROJECT, "a", TITLE, "Different", 11, "/app")
            .is_err()
    );
    assert!(
        db.work_start(&session(), "git:/b", "a", TITLE, "Reproduce", 11, "/app")
            .is_err()
    );
    assert!(write(&db, "other", first.revision, &transfer).is_err());
    assert!(write(&db, "person", u64::MAX, &transfer).is_err());
    assert_eq!(
        db.work_change(
            first.id,
            first.revision,
            "person",
            &transfer,
            20,
            None,
            None,
            |_| { panic!("a retry must skip the edit") }
        )
        .unwrap(),
        moved
    );
    assert_eq!(moved.revision, first.revision + 1);
    assert_eq!(moved.updated, 15);
    assert_eq!(
        db.work_history(first.id, i64::MAX as u64).unwrap(),
        [Event {
            at: 15,
            actor: "person".into(),
            revision: moved.revision,
            edit: transfer,
        }]
    );
}

// [work.request]
#[test]
fn interrupted_edits_restore_both_the_state_and_the_history() {
    let db = VaporStore::open_in_memory("here").unwrap();
    let first = start(&db);
    db.lock()
        .conn
        .exec_batch(
            "CREATE TEMP TRIGGER interrupt BEFORE INSERT ON work_events
         BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
        .unwrap();
    let cancel = || {
        db.work_change(
            first.id,
            first.revision,
            "person",
            &Edit::Cancel,
            20,
            None,
            None,
            |r| {
                r.cancelled = true;
                Ok(())
            },
        )
    };
    assert!(cancel().is_err());
    assert_eq!(db.work_get(first.id).unwrap(), first);
    assert!(
        db.work_history(first.id, i64::MAX as u64)
            .unwrap()
            .is_empty()
    );
    db.lock().conn.exec_batch("DROP TRIGGER interrupt").unwrap();
    assert!(
        db.work_change(
            first.id,
            first.revision,
            "person",
            &Edit::Cancel,
            20,
            None,
            None,
            |r| {
                r.cancelled = true;
                Err("Denied.".into())
            }
        )
        .is_err()
    );
    assert_eq!(db.work_get(first.id).unwrap(), first);
    let closed = cancel().unwrap();
    assert_eq!(cancel().unwrap(), closed);
    assert!(db.work_list(None).unwrap().is_empty());
    assert_eq!(start(&db), closed);
    assert_eq!(db.work_history(first.id, i64::MAX as u64).unwrap().len(), 1);
}

// [work.request]
#[test]
fn a_resolved_effect_key_cannot_be_spent_again_after_the_history_page_turns_over() {
    let db = VaporStore::open_in_memory("here").unwrap();
    let first = start(&db);
    let pending = Edit::Pending {
        key: "upload".into(),
        effect: "Publish".into(),
    };
    let begin = |version| {
        db.work_change(first.id, version, "author", &pending, 11, None, None, |r| {
            r.pending = Some(("upload".into(), "Publish".into()));
            Ok(())
        })
    };
    let open = begin(first.revision).unwrap();
    let mut current = db
        .work_change(
            first.id,
            open.revision,
            "author",
            &Edit::Resolve {
                key: "upload".into(),
                receipt: "accepted".into(),
            },
            12,
            None,
            None,
            |r| {
                r.pending = None;
                Ok(())
            },
        )
        .unwrap();
    for i in 0..35 {
        let next = i.to_string();
        current = db
            .work_change(
                first.id,
                current.revision,
                "author",
                &Edit::Progress { next: next.clone() },
                13 + i,
                None,
                None,
                |r| {
                    r.next = next;
                    Ok(())
                },
            )
            .unwrap();
    }
    let history = db.work_history(first.id, i64::MAX as u64).unwrap();
    assert_eq!(history.len(), 32);
    assert_eq!(history[0].revision, current.revision);
    assert_eq!(history[31].revision, current.revision - 31);
    let earlier = db.work_history(first.id, history[31].revision - 1).unwrap();
    assert_eq!(earlier[0].revision + 1, history[31].revision);
    assert!(
        earlier
            .iter()
            .any(|e| matches!(&e.edit, Edit::Resolve { receipt, .. } if receipt == "accepted"))
    );
    assert_eq!(begin(first.revision).unwrap(), current);
    assert!(begin(current.revision).is_err());
    assert_eq!(db.work_get(first.id).unwrap(), current);
    assert_eq!(start(&db), current);
}

fn target(db: &VaporStore, current: &Record, url: Option<&str>) -> Record {
    let next = Target {
        head: "a".repeat(40),
        author: "author".into(),
        reviewer: "peer".into(),
        url: url.map(str::to_string),
        review: None,
    };
    let edit = Edit::Target {
        head: next.head.clone(),
        reviewer: next.reviewer.clone(),
        url: next.url.clone(),
    };
    db.work_change(
        current.id,
        current.revision,
        "author",
        &edit,
        12,
        None,
        None,
        |r| {
            r.target = Some(next);
            Ok(())
        },
    )
    .unwrap()
}

fn finish(db: &VaporStore, current: &Record, fence: Option<&Fence>) -> Result<Record, String> {
    let edit = Edit::Finish {
        result: "Shipped".into(),
    };
    db.work_change(
        current.id,
        current.revision,
        "author",
        &edit,
        20,
        fence,
        None,
        |r| {
            r.result = Some("Shipped".into());
            Ok(())
        },
    )
}

// [work.request]
#[test]
fn open_list_includes_only_the_assigned_session_and_limits_creation_without_losing_retries() {
    let db = VaporStore::open_in_memory("here").unwrap();
    let one = target(&db, &start(&db), None);
    assert_eq!(
        db.work_list(Some(&Subject::Session("peer".into())))
            .unwrap(),
        std::slice::from_ref(&one)
    );
    assert!(
        db.work_list(Some(&Subject::Mission("peer".into())))
            .unwrap()
            .is_empty()
    );
    let create = |i: u64| {
        db.work_start(
            &session(),
            PROJECT,
            &i.to_string(),
            TITLE,
            "Inspect",
            9,
            "/app",
        )
    };
    for i in 1..128 {
        create(i).unwrap();
    }
    assert!(create(128).is_err());
    assert_eq!(start(&db), one);
    let list = db.work_list(None).unwrap();
    assert_eq!(list.len(), 128);
    assert_eq!(list[0], one);
    finish(&db, &one, None).unwrap();
    assert!(
        db.work_list(Some(&Subject::Session("peer".into())))
            .unwrap()
            .is_empty()
    );
    create(128).unwrap();
}

// [work.request] Change the decision after a reader sees it but before Finish commits.
#[test]
fn only_the_named_projects_current_decision_can_authorize_completion() {
    use crate::field::Author;
    use vapor_proto::{
        field::{Draft, Kind},
        work::Dependency,
    };
    let db = VaporStore::open_in_memory("here").unwrap();
    let decide = |project, replaces| {
        db.field_write(
            project,
            Author::Person,
            &Draft {
                topic: "region".into(),
                text: "Use the default.".into(),
                kind: Kind::Decision,
                file: None,
                source: None,
                replaces,
            },
            || 11,
        )
        .unwrap()
        .id
    };
    let depend = |current: &Record, number| {
        let edit = Edit::Rely {
            topic: "region".into(),
            number,
        };
        db.work_change(
            current.id,
            current.revision,
            "author",
            &edit,
            12,
            None,
            None,
            |r| {
                r.dependencies = vec![Dependency {
                    topic: "region".into(),
                    number,
                }];
                Ok(())
            },
        )
    };
    let item = start(&db);
    assert!(depend(&item, decide("git:/other", None)).is_err());
    let a = decide(PROJECT, None);
    let old = depend(&item, a).unwrap();
    let b = decide(PROJECT, Some(a));
    assert_eq!(db.work_decision(PROJECT, "region").unwrap(), Some(b));
    assert!(depend(&old, a).is_err());
    assert!(finish(&db, &old, None).is_err());
    assert_eq!(db.work_get(old.id).unwrap(), old);
    let fresh = depend(&old, b).unwrap();
    finish(&db, &fresh, None).unwrap();
}

// [work.request] A clean, passing replay can go stale before a write acquires the lock.
#[test]
fn pinned_completion_checks_the_project_commit_and_latest_attempt_in_the_write() {
    use vapor_proto::verification::{Attempt, CheckOutcome, Requirement};
    let db = VaporStore::open_in_memory("here").unwrap();
    let one = target(&db, &start(&db), None);
    let pin = Requirement {
        id: "retry".into(),
        digest: "c".repeat(64),
    };
    let required = Edit::Require {
        checks: vec![pin.id.clone()],
    };
    let work = db
        .work_change(
            one.id,
            one.revision,
            "person",
            &required,
            15,
            None,
            None,
            |r| {
                r.checks.push(pin.clone());
                Ok(())
            },
        )
        .unwrap();
    let attempt = |project: &str, head: &str| {
        let mut a = Attempt {
            number: 0,
            worktree: "/app".into(),
            revision: head.repeat(40),
            digest: pin.digest.clone(),
            clean: true,
            decision: None,
            author: None,
            started: 5,
            finished: Some(6),
            outcome: CheckOutcome::Passed,
            failed_case: None,
        };
        a.number = db.begin_check(project, "retry", &a).unwrap();
        db.finish_check(project, "retry", &a).unwrap();
        db.check_fence("/app", project.into(), &work.checks, vec![a.number])
            .unwrap()
    };
    assert!(finish(&db, &work, None).is_err());
    assert!(finish(&db, &work, Some(&Fence::default())).is_err());
    assert!(finish(&db, &work, Some(&attempt("git:/other", "a"))).is_err());
    assert!(finish(&db, &work, Some(&attempt(PROJECT, "b"))).is_err());
    let old = attempt(PROJECT, "a");
    let fresh = attempt(PROJECT, "a");
    assert!(db.work_fence(&work, &old).is_err());
    assert!(finish(&db, &work, Some(&old)).is_err());
    db.work_fence(&work, &fresh).unwrap();
    finish(&db, &work, Some(&fresh)).unwrap();
}

// [work.request] The URL and host select the landing. An old queue entry
// can have a head SHA even though the forge merged a different commit.
#[test]
fn a_landing_change_between_read_and_finish_invalidates_the_result() {
    use crate::landings::{LandingSave, NewLanding};
    let db = VaporStore::open_in_memory("here").unwrap();
    let url = "https://example.test/org/app/pull/1";
    let head = "a".repeat(40);
    let other = "b".repeat(40);
    let work = target(&db, &start(&db), Some(url));
    let register = |host, id| {
        db.landing_register(
            &NewLanding {
                id,
                host,
                repo: "org/app",
                pr: 1,
                url,
                merge: false,
                merge_method: "squash",
                upgrade_merge: false,
                preserve_merge: true,
                phase: "checking",
                state_json: "{}",
                session: None,
            },
            10,
        )
        .unwrap()
    };
    let observe = |id, phase, sha: &str, ready: bool, merged: Option<&str>, failed: bool| {
        let state = serde_json::json!({
            "url":url,"repo":"org/app", "pr":1, "phase":phase,
            "head_sha":sha, "required_ready":ready, "merged_head":merged,
            "failed_check":failed.then(|| serde_json::json!({"name":"test"}))
        });
        assert!(
            db.landing_save(
                &LandingSave {
                    id,
                    phase,
                    head_sha: Some(sha),
                    merge_sha: None,
                    state_json: &state.to_string(),
                    next_poll: Some(50),
                },
                15
            )
            .unwrap()
        );
    };
    let save = |id, phase, sha: &str, ready: bool, merged: Option<&str>| {
        observe(id, phase, sha, ready, merged, false);
    };
    register("other", "remote");
    save("remote", "checking", &head, true, None);
    assert!(finish(&db, &work, None).is_err());
    register("here", "local");
    assert!(db.work_landing(url, &head).is_err());
    for phase in ["checking", "merging"] {
        save("local", phase, &head, true, None);
        db.work_landing(url, &head).unwrap();
        save("local", phase, &head, false, None);
        assert!(finish(&db, &work, None).is_err());
    }
    save("local", "checking", &other, true, None);
    assert!(finish(&db, &work, None).is_err());
    save("local", "failed", &head, true, None);
    assert!(finish(&db, &work, None).is_err());
    for phase in ["advisory", "merged"] {
        observe("local", phase, &head, true, Some(&head), true);
        assert!(finish(&db, &work, None).is_err());
        save("local", phase, &head, true, Some(&other));
        assert!(finish(&db, &work, None).is_err());
        save("local", phase, &head, false, Some(&head));
        db.work_landing(url, &head).unwrap();
    }
    finish(&db, &work, None).unwrap();
}
// [work.request] Switching heads cannot make a previous author independent.
#[test]
fn a_returning_commit_remembers_its_authors_beyond_the_history_page() {
    let db = VaporStore::open_in_memory("here").unwrap();
    let first = start(&db);
    let propose = |rev, actor: &str, head: &str, reviewer: &str| {
        let head = head.repeat(40);
        let edit = Edit::Target {
            head: head.clone(),
            reviewer: reviewer.into(),
            url: None,
        };
        db.work_change(first.id, rev, actor, &edit, 12, None, None, |r| {
            r.target = Some(Target {
                head,
                reviewer: reviewer.into(),
                author: actor.into(),
                url: None,
                review: None,
            });
            Ok(())
        })
    };
    let original = propose(1, "session/author", "a", "peer").unwrap();
    let to = Subject::Session("other".into());
    let changed = db
        .work_change(
            first.id,
            original.revision,
            "person",
            &Edit::Transfer { to: to.clone() },
            13,
            None,
            None,
            |r| {
                r.owner = to;
                Ok(())
            },
        )
        .unwrap();
    let mut next = propose(changed.revision, "person", "b", "author").unwrap();
    for i in 0..32 {
        let line = format!("Case {i}");
        next = db
            .work_change(
                first.id,
                next.revision,
                "session/other",
                &Edit::Progress { next: line.clone() },
                14,
                None,
                None,
                |r| {
                    r.next = line;
                    Ok(())
                },
            )
            .unwrap();
    }
    assert!(propose(next.revision, "session/other", "a", "author").is_err());
    assert_eq!(db.work_get(first.id).unwrap(), next);
    propose(next.revision, "person", "a", "peer").unwrap();
}

// [work.request] Same keys are useful across projects. A reviewer can only
// discover assigned work through review access, never by probing owner topics.
#[test]
fn project_search_finds_closed_work_and_counts_delays_once() {
    let db = VaporStore::open_in_memory("here").unwrap();
    let other = Subject::Session("other".into());
    let first = start(&db);
    finish(&db, &first, None).unwrap();
    let next = db
        .work_start(&other, PROJECT, "a", TITLE, "Plan", 14, "/app")
        .unwrap();
    db.work_start(
        &other,
        "git:/another",
        "b",
        TITLE,
        "Inspect",
        10,
        "/another",
    )
    .unwrap();
    let reviewed = target(&db, &next, None);
    let lookup = |owner, before| db.work_find(PROJECT, owner, "a", before, None).unwrap();
    assert_eq!(lookup(None, None).len(), 2);
    assert_eq!(
        lookup(None, Some(next.id))[0].result.as_deref(),
        Some("Shipped")
    );
    assert_eq!(lookup(Some(&other), None), vec![reviewed]);
    assert!(lookup(Some(&Subject::Session("peer".into())), None).is_empty());
    assert!(
        db.work_find("git:/another", None, "a", None, None)
            .unwrap()
            .is_empty()
    );
    let flow = db.work_flow(PROJECT, None, 30, 7).unwrap();
    assert_eq!(
        (
            flow.finished,
            flow.open,
            flow.waiting_review,
            flow.oldest_seconds
        ),
        (1, 1, 1, 16)
    );
    assert_eq!(flow.mean_finish_seconds, Some(10));
    let later = db.work_flow(PROJECT, None, 100000, 1).unwrap();
    assert_eq!(
        (later.finished, later.mean_finish_seconds, later.open),
        (0, None, 1)
    );
    assert!(db.work_flow(PROJECT, None, 30, 0).is_err());
}

// [work.request] An older client cannot remove a goal or treat a passing
// check as a confirmed merge. Both commits survive after the landing moves on.
#[test]
fn a_confirmed_merge_has_two_commit_identities() {
    use crate::landings::{LandingSave, NewLanding};
    let db = VaporStore::open_in_memory("here").unwrap();
    let start =
        |goal| db.work_start_until(&session(), PROJECT, "a", TITLE, "Inspect", 10, "/app", goal);
    let work = start(Some(Goal::Merged)).unwrap();
    assert!(start(None).is_err());
    assert!(
        db.lock()
            .conn
            .execute_cached(
                "UPDATE work_records SET state=json_remove(state,'$.until')",
                &[]
            )
            .is_err()
    );
    let url = "https://example.test/org/app/pull/1";
    let work = target(&db, &work, Some(url));
    let head = "a".repeat(40);
    let merged = "b".repeat(40);
    db.landing_register(
        &NewLanding {
            id: "tracked",
            host: "here",
            repo: "org/app",
            pr: 1,
            url,
            merge: false,
            merge_method: "squash",
            upgrade_merge: false,
            preserve_merge: true,
            phase: "checking",
            state_json: "{}",
            session: None,
        },
        10,
    )
    .unwrap();
    let save = |phase, observed: Option<&str>, result: Option<&str>| {
        let state = serde_json::json!({"url":url,"repo":"org/app","pr":1,"phase":phase,"head_sha":head,"required_ready":true,"merged_head":observed,"merge_commit":result});
        assert!(
            db.landing_save(
                &LandingSave {
                    id: "tracked",
                    phase,
                    head_sha: Some(&head),
                    merge_sha: None,
                    state_json: &state.to_string(),
                    next_poll: Some(55)
                },
                15
            )
            .unwrap()
        );
    };
    for phase in ["checking", "merging"] {
        save(phase, None, None);
        db.work_landing_goal(url, &head, false).unwrap();
        assert!(finish(&db, &work, None).is_err());
    }
    save("merged", Some(&head), None);
    assert!(finish(&db, &work, None).is_err());
    save("merged", Some(&merged), Some(&merged));
    assert!(finish(&db, &work, None).is_err());
    save("merged", Some(&head), Some(&merged));
    let completed = finish(&db, &work, None).unwrap();
    for reference in [url, &head, &merged] {
        assert_eq!(
            db.work_find(PROJECT, None, reference, None, None).unwrap(),
            std::slice::from_ref(&completed)
        );
        assert!(
            db.work_find(PROJECT, None, reference, None, Some("peer"))
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(completed.merge_commit, Some(merged));
    assert_eq!(completed.target.unwrap().head, head);
}

// [work.request] A private reviewer match can't consume a place on a page.
#[test]
fn project_search_filters_review_assignments_before_paging() {
    let db = VaporStore::open_in_memory("here").unwrap();
    let owner = Subject::Session("author".into());
    for i in 1..=33 {
        let row = db
            .work_start(
                &owner,
                PROJECT,
                &format!("case-{i}"),
                TITLE,
                "Inspect",
                10,
                "/app",
            )
            .unwrap();
        let pin = vapor_proto::verification::Requirement {
            id: "replay".into(),
            digest: "c".repeat(64),
        };
        let row = db
            .work_change(
                row.id,
                row.revision,
                "person",
                &Edit::Require {
                    checks: vec![pin.id.clone()],
                },
                11,
                None,
                None,
                |r| {
                    r.checks.push(pin);
                    Ok(())
                },
            )
            .unwrap();
        if i == 33 {
            target(&db, &row, None);
        }
    }
    let page = db
        .work_find(PROJECT, Some(&owner), "replay", None, Some("peer"))
        .unwrap();
    assert_eq!(page.len(), 32);
    assert_eq!((page[0].id, page[31].id), (32, 1));
    let person = db
        .work_find(PROJECT, Some(&owner), "replay", None, None)
        .unwrap();
    assert_eq!((person[0].id, person[31].id), (33, 2));
}
