// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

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
    let assert_overview = |blocked| {
        let overview = db.work_overview().unwrap();
        let [(record, conditions)] = overview.as_slice() else {
            panic!("expected one open request")
        };
        assert_eq!(conditions, &db.work_conditions(record));
        assert_eq!(conditions.landing_error.is_some(), blocked);
    };
    for phase in ["checking", "merging"] {
        save(phase, None, None);
        assert_overview(true);
        db.work_landing_goal(url, &head, false).unwrap();
        assert!(finish(&db, &work, None).is_err());
    }
    save("merged", Some(&head), None);
    assert_overview(true);
    assert!(finish(&db, &work, None).is_err());
    save("merged", Some(&merged), Some(&merged));
    assert_overview(true);
    assert!(finish(&db, &work, None).is_err());
    save("merged", Some(&head), Some(&merged));
    assert_overview(false);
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

fn seed_overview(db: &VaporStore, count: usize) {
    let mut work = start(db);
    let conn = &db.lock().conn;
    conn.execute("DELETE FROM work_records", &[]).unwrap();
    for n in 1..=4u64 {
        conn.execute(
            "INSERT INTO field_entries(id,project,at,kind,topic,body)
             VALUES(?1,?2,1,'decision',?3,'test')",
            &[n.into(), PROJECT.into(), format!("topic{n}").into()],
        )
        .unwrap();
        work.dependencies.push(Dependency {
            topic: format!("topic{n}"),
            number: n,
        });
    }
    for id in 1..=count as u64 {
        let url = format!("https://example.invalid/org/app/pull/{id}");
        let head = "a".repeat(40);
        work.id = id;
        work.target = Some(Target {
            url: Some(url.clone()),
            head: head.clone(),
            author: "author".into(),
            reviewer: "other".into(),
            review: None,
        });
        let landing = serde_json::json!({
            "url":url, "repo":"org/app", "pr":id, "phase":"checking",
            "head_sha":head, "required_ready":true,
        });
        conn.execute(
            "INSERT INTO landings(id,host,repo,pr,url,merge,phase,head_sha,state_json,created,updated)
             VALUES(?1,'here','org/app',?2,?3,0,'checking',?4,?5,1,1)",
            &[id.to_string().into(), id.into(), url.into(), head.into(), landing.to_string().into()],
        ).unwrap();
        conn.execute(
            "INSERT INTO work_records VALUES(?1,'session/author',?2,'test','session/author',1,?3)",
            &[
                id.into(),
                id.to_string().into(),
                serde_json::to_string(&work).unwrap().into(),
            ],
        )
        .unwrap();
    }
}

fn seed_replays(db: &VaporStore) {
    let conn = &db.lock().conn;
    let digest = "d".repeat(64);
    let pins = serde_json::json!([{"id":"topic1","digest":digest},{"id":"other","digest":digest}]);
    conn.execute(
        "UPDATE work_records SET state=json_set(state,'$.checks',json(?1))",
        &[pins.to_string().into()],
    )
    .unwrap();
    // Include a check with no decision and a newer attempt in a different project.
    for (project, topic, decision, clean) in [
        (PROJECT, "topic1", 1_i64, true),
        (PROJECT, "other", 0, true),
        ("elsewhere", "other", 0, false),
    ] {
        conn.execute(
            "INSERT INTO field_attempts(project,topic,decision,revision,digest,clean,started,finished,outcome,worktree)
             VALUES(?1,?2,nullif(?3,0),?4,?5,?6,1,2,'passed','/app')",
            &[project.into(), topic.into(), decision.into(), "a".repeat(40).into(), digest.as_str().into(), clean.into()],
        ).unwrap();
    }
}

// [work.request] [field.project]
#[test]
fn work_overview_reads_a_bounded_number_of_statements() {
    use crate::sqlite_ffi::QUERY_COUNT;
    for n in [0, 1, 100] {
        let db = VaporStore::open_in_memory("here").unwrap();
        seed_overview(&db, n);
        QUERY_COUNT.set(0);
        let overview = db.work_overview().unwrap();
        let reads = QUERY_COUNT.get();
        assert_eq!(overview.len(), n);
        assert!(
            overview
                .iter()
                .all(|(_, c)| *c == WorkConditions::default())
        );
        assert!(reads <= 3, "{n} records used {reads} reads");
        seed_replays(&db);
        QUERY_COUNT.set(0);
        let overview = db.work_overview().unwrap();
        let reads = QUERY_COUNT.get();
        assert_eq!(overview.len(), n);
        assert!(overview.iter().all(|(_, c)| c.evidence == Some(Ok(()))));
        assert!(
            reads <= 4,
            "{n} records with replay checks used {reads} reads"
        );
    }
}

// [work.request] [field.project]
#[test]
fn overview_uses_the_latest_start_and_first_failing_pin_for_each_head() {
    let db = VaporStore::open_in_memory("here").unwrap();
    seed_overview(&db, 2);
    seed_replays(&db);
    let reason = |id: usize| {
        let overview = db.work_overview().unwrap();
        let (work, checks) = &overview[id];
        assert_eq!(checks.evidence, Some(db.work_evidence_hint(work)));
        checks.evidence.clone().unwrap().unwrap_err()
    };
    db.lock().conn.exec_batch(
        "UPDATE work_records SET state=json_set(state,'$.target.head','different') WHERE id=1;
         INSERT INTO field_attempts(project,topic,decision,revision,digest,clean,started,worktree)
           SELECT project,topic,decision,revision,digest,clean,3,worktree FROM field_attempts WHERE number=2;"
    ).unwrap();
    assert!(reason(0).contains("topic1 ran on another commit"));
    assert!(reason(1).contains("other is incomplete"));
    db.lock()
        .conn
        .exec_batch("DELETE FROM field_attempts WHERE topic='topic1'")
        .unwrap();
    assert!(reason(1).contains("topic1 is missing"));
}

// [work.request]
#[test]
fn overview_matches_individual_checks_for_changed_decisions_and_watches() {
    let db = VaporStore::open_in_memory("here").unwrap();
    seed_overview(&db, 8);
    db.lock()
        .conn
        .exec_batch(
            "
        UPDATE field_entries SET ended=3 WHERE id=1;
        UPDATE field_entries SET project='other' WHERE id=2;
        UPDATE field_entries SET topic='changed' WHERE id=4;
        UPDATE landings SET cancel_requested=1 WHERE pr=1;
        UPDATE landings SET head_sha='different' WHERE pr=2;
        UPDATE landings SET state_json='broken' WHERE pr=3;
        UPDATE landings SET url=(SELECT url FROM landings WHERE pr=4) WHERE pr=5;
        UPDATE landings SET url=(SELECT url FROM landings WHERE pr=6) WHERE pr IN (7,8);
        UPDATE landings SET host='elsewhere' WHERE pr=7;
        UPDATE landings SET cancel_requested=1 WHERE pr=8;
    ",
        )
        .unwrap();
    let overview = db.work_overview().unwrap();
    assert_eq!(overview.len(), 8);
    for (r, state) in overview {
        assert_eq!(state, db.work_conditions(&r));
        assert_eq!(
            state.changed.iter().map(|d| d.number).collect::<Vec<_>>(),
            [1, 2, 4]
        );
        assert_eq!(state.landing_error.is_some(), r.id != 6);
    }
}

// [work.request] The file-backed reader sees only committed work, even
// while the writer is editing the landing on the same store handle.
#[test]
fn overview_uses_the_wal_reader_and_verbatim_landing_host() {
    let dir = crate::TestDir::new("work-reader");
    let db = VaporStore::open(&dir.join("store"), "here").unwrap();
    seed_overview(&db, 1);
    db.lock()
        .conn
        .exec_batch("BEGIN IMMEDIATE; UPDATE landings SET cancel_requested=1;")
        .unwrap();
    let overview = db.work_overview();
    db.lock().conn.exec_batch("ROLLBACK").unwrap();
    assert_eq!(overview.unwrap()[0].1, WorkConditions::default());
}

// [work.request]
#[test]
fn overview_keeps_the_decisions_and_watch_from_the_record_snapshot() {
    let dir = crate::TestDir::new("work-overview");
    let path = dir.join("store");
    let db = VaporStore::open(&path, "here").unwrap();
    let writer = VaporStore::open(&path, "here").unwrap();
    seed_overview(&db, 1);
    seed_replays(&db);
    let before = db
        .work_snapshot(|conn| {
            let rows = open_work(conn)?;
            writer.lock().conn.exec_batch(
                "BEGIN IMMEDIATE;
             UPDATE field_entries SET ended=2 WHERE id=1;
             INSERT INTO field_entries(project,at,kind,topic,body)
                SELECT project,3,kind,topic,'replacement' FROM field_entries WHERE id=1;
             UPDATE landings SET cancel_requested=3 WHERE pr=1;
             COMMIT;",
            )?;
            Ok(rows)
        })
        .unwrap()
        .into_overview();
    assert_eq!(before.len(), 1);
    assert_eq!(
        before[0].1,
        WorkConditions {
            evidence: Some(Ok(())),
            ..Default::default()
        }
    );
    let after = db.work_overview().unwrap();
    assert!(
        after[0]
            .1
            .evidence
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap_err()
            .contains("predates the current decision")
    );
    assert_eq!(after[0].1.changed, before[0].0.dependencies[..1]);
    assert!(after[0].1.landing_error.is_some());
}

// [work.request] A retry after a lost reply must not reset an edit or revive a closed item.
#[test]
fn answer_replay_keeps_a_blocker_and_the_owners_resolution_across_restart() {
    let dir = crate::TestDir::new("answer");
    let path = dir.join("store");
    let answer = vapor_proto::work::Answer {
        source: None,
        items: vec![
            vapor_proto::work::Followup {
                action: "Check the preview.".into(),
                wait: None,
            },
            vapor_proto::work::Followup {
                action: "Move the repository".into(),
                wait: Some("once approved.".into()),
            },
        ],
    };
    let db = VaporStore::open(&path, "local").unwrap();
    db.work_followups("author", PROJECT, &answer, 15).unwrap();
    let rows = db.work_list(Some(&session())).unwrap();
    assert_eq!(rows.len(), 2);
    let blocked = rows.iter().find(|r| r.wait.is_some()).unwrap();
    assert_eq!(blocked.wait.as_deref(), Some("once approved."));
    let finished = db
        .work_change(
            blocked.id,
            1,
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
        .unwrap();
    drop(db);
    let db = VaporStore::open(&path, "local").unwrap();
    db.work_followups("author", PROJECT, &answer, 30).unwrap();
    assert_eq!(db.work_list(None).unwrap().len(), 1);
    assert_eq!(db.work_get(finished.id).unwrap(), finished);
    let open = db.work_list(None).unwrap().remove(0);
    assert_eq!(open.updated, 15);
    assert!(open.pending.is_none() && open.target.is_none() && open.until.is_none());
    assert!(open.key.starts_with("followup-"));
}

fn suggestion(source: u8, action: &str, wait: Option<&str>) -> vapor_proto::work::Answer {
    vapor_proto::work::Answer {
        source: Some([source; 16]),
        items: vec![vapor_proto::work::Followup {
            action: action.into(),
            wait: wait.map(str::to_owned),
        }],
    }
}

// [work.request] A revised reply can add a condition to its own step.
#[test]
fn answer_revision_attaches_a_wait_once_and_survives_restart() {
    let dir = crate::TestDir::new("answer-revision");
    let path = dir.join("store");
    let initial = suggestion(1, "Deploy the preview", None);
    let revised = suggestion(1, "Deploy the preview", Some("after review."));
    let db = VaporStore::open(&path, "local").unwrap();
    assert!(db.work_followups("author", PROJECT, &initial, 10).unwrap());
    let first = db.work_list(None).unwrap().remove(0);
    drop(db);
    let db = VaporStore::open(&path, "local").unwrap();
    assert!(db.work_followups("author", PROJECT, &revised, 12).unwrap());
    let mut expected = first.clone();
    expected.wait = revised.items[0].wait.clone();
    expected.revision += 1;
    expected.updated = 12;
    assert_eq!(db.work_list(None).unwrap(), std::slice::from_ref(&expected));
    assert_eq!(
        db.work_history(first.id, 2).unwrap(),
        [Event {
            revision: 2,
            at: 12,
            actor: "vapor".into(),
            edit: Edit::Wait {
                reason: "after review.".into(),
                next: first.next.clone(),
            },
        }]
    );
    drop(db);
    let db = VaporStore::open(&path, "local").unwrap();
    let mut duplicate = revised.clone();
    duplicate.source = Some([2; 16]);
    let mut legacy = revised.clone();
    legacy.source = None;
    for answer in [
        initial,
        revised,
        duplicate,
        legacy,
        suggestion(1, &first.next, Some("when ready.")),
    ] {
        assert!(!db.work_followups("author", PROJECT, &answer, 20).unwrap());
    }
    assert_eq!(db.work_list(None).unwrap(), [expected]);
    let bindings = db
        .lock()
        .conn
        .query(
            "SELECT count(*) FROM _vapor_meta WHERE key GLOB 'work.*'",
            &[],
        )
        .unwrap();
    assert_eq!(bindings[0].get_u64(0), 2);
}

// [work.request] The wait, its history, and retry identity commit together.
#[test]
fn answer_revision_can_retry_after_an_interrupted_write() {
    let db = VaporStore::open_in_memory("here").unwrap();
    let initial = suggestion(1, "Deploy", None);
    let revised = suggestion(1, "Deploy", Some("after review."));
    for author in ["author", "other"] {
        assert!(db.work_followups(author, PROJECT, &initial, 10).unwrap());
    }
    let before = db.work_list(None).unwrap();
    db.lock()
        .conn
        .exec_batch(
            "CREATE TEMP TRIGGER interrupt BEFORE INSERT ON _vapor_meta
         WHEN NEW.key GLOB 'work.wait.*' BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
        .unwrap();
    assert!(db.work_followups("author", PROJECT, &revised, 11).is_err());
    assert_eq!(db.work_list(None).unwrap(), before);
    assert!(db.work_history(before[0].id, 2).unwrap().is_empty());
    db.lock().conn.exec_batch("DROP TRIGGER interrupt").unwrap();
    assert!(db.work_followups("author", PROJECT, &revised, 12).unwrap());
    assert_eq!(db.work_get(before[1].id).unwrap(), before[1]);
    assert_eq!(
        db.work_get(before[0].id).unwrap().wait,
        revised.items[0].wait
    );
}

// [work.request] Neither an edit nor a cancellation can be undone by a late reply.
#[test]
fn answer_revision_respects_the_persons_edits_and_closed_items() {
    for edit in [
        Edit::Cancel,
        Edit::Progress {
            next: "Deploy".into(),
        },
    ] {
        let db = VaporStore::open_in_memory("here").unwrap();
        let initial = suggestion(1, "Deploy", None);
        db.work_followups("author", PROJECT, &initial, 10).unwrap();
        let first = db.work_list(None).unwrap().remove(0);
        let changed = db
            .work_change(first.id, 1, "person", &edit, 11, None, None, |r| {
                r.cancelled = edit == Edit::Cancel;
                Ok(())
            })
            .unwrap();
        let revised = suggestion(1, "Deploy", Some("after review."));
        assert!(!db.work_followups("author", PROJECT, &revised, 12).unwrap());
        assert_eq!(db.work_get(first.id).unwrap(), changed);
        assert_eq!(
            db.work_list(None).unwrap().len(),
            usize::from(changed.open())
        );
    }
}

// [work.request] A full list limits additions, not new conditions on a saved step.
#[test]
fn answer_revision_keeps_the_wait_at_capacity_and_does_not_touch_other_messages() {
    let db = VaporStore::open_in_memory("here").unwrap();
    let initial = suggestion(1, "Deploy", None);
    db.work_followups("author", PROJECT, &initial, 10).unwrap();
    let other = suggestion(2, "Deploy", None);
    assert!(!db.work_followups("author", PROJECT, &other, 11).unwrap());
    let wait = suggestion(2, "Deploy", Some("after review."));
    assert!(db.work_followups("author", PROJECT, &wait, 12).unwrap());
    // An older copy of the same answer cannot relax an initial wait.
    assert!(!db.work_followups("author", PROJECT, &other, 12).unwrap());
    for i in 0..10 {
        let item = suggestion(1, &format!("Check {i}"), None);
        db.work_followups("author", PROJECT, &item, 13).unwrap();
    }
    let mut before = db.work_list(None).unwrap();
    assert_eq!(before.len(), 12);
    assert_eq!(before[0].wait, None);
    assert_eq!(before[1].wait.as_deref(), Some("after review."));
    let mut revised = suggestion(1, "Extra", None);
    revised
        .items
        .extend(suggestion(1, "Deploy", Some("after tests.")).items);
    assert!(db.work_followups("author", PROJECT, &revised, 15).unwrap());
    before[0].wait = Some("after tests.".into());
    before[0].revision = 2;
    before[0].updated = 15;
    assert_eq!(db.work_list(None).unwrap(), before);
}

#[test]
// [sessions.open] [sessions.live]
fn neither_a_new_watch_nor_a_new_turn_can_be_lost_at_completion() {
    use crate::landings::{LandingSave, LandingWaitMessage, NewLanding};
    let dir = crate::TestDir::new("finish");
    let db = VaporStore::open(&dir.join("store"), "local").unwrap();
    let may_finish = || db.session_can_finish("local", "author", "wrapper").unwrap();
    assert!(may_finish());
    assert!(
        !db.session_can_finish("another", "author", "wrapper")
            .unwrap()
    );
    let register = |id: &str, pr| {
        db.landing_register(
            &NewLanding {
                id,
                host: "local",
                repo: "demo/client",
                pr,
                url: &format!("https://github.com/demo/client/pull/{pr}"),
                merge: false,
                merge_method: "squash",
                upgrade_merge: false,
                preserve_merge: false,
                phase: "checking",
                state_json: "{}",
                session: Some(("author", Some("wrapper"))),
            },
            1,
        )
        .unwrap();
    };
    register("a", 7);
    register("b", 8);
    assert_eq!(db.session_landings("local").unwrap().len(), 2);
    assert!(!may_finish());
    db.landing_save(
        &LandingSave {
            id: "a",
            phase: "merged",
            next_poll: None,
            head_sha: None,
            merge_sha: None,
            state_json: "{}",
        },
        2,
    )
    .unwrap();
    assert_eq!(db.session_landings("local").unwrap().len(), 1);
    assert!(!may_finish());
    let recipient = db.landing_recipient("author", Some("wrapper"));
    let message = LandingWaitMessage {
        recipient: &recipient,
        key: "landing/b/merged",
        text: "Merged.",
        merge_only: false,
    };
    db.landing_save_with_waiters(
        &LandingSave {
            id: "b",
            phase: "merged",
            next_poll: None,
            head_sha: Some("abc"),
            merge_sha: None,
            state_json: r#"{"head_sha":"abc","repo":"demo/client","pr":8}"#,
        },
        3,
        1,
        &[message],
    )
    .unwrap();
    assert!(db.session_landings("local").unwrap().is_empty());
    assert!(!may_finish());
    db.landing_release_waiters("local", |_, _, _, _| false)
        .unwrap();
    assert!(!may_finish());
    let (id, _) = db.inbox_claim("wrapper", 4).unwrap().unwrap();
    assert!(!may_finish());
    let may_summarize = |message: &str| {
        db.session_can_summarize_merge("local", "author", "wrapper", message, 3, |_| true)
            .unwrap()
    };
    assert!(may_summarize(&id));
    assert!(!may_summarize("landing/a/merged"));
    // A second watch with no matching receipt cannot disappear behind this one.
    assert!(
        !db.session_can_summarize_merge("local", "author", "wrapper", &id, 1, |_| true)
            .unwrap()
    );
    assert!(
        !db.session_can_summarize_merge("local", "author", "wrapper", &id, 3, |_| false)
            .unwrap()
    );
    db.landing_save(
        &LandingSave {
            id: "b",
            phase: "merged",
            next_poll: None,
            head_sha: Some("def"),
            merge_sha: None,
            state_json: r#"{"head_sha":"abc","repo":"demo/client","pr":8}"#,
        },
        4,
    )
    .unwrap();
    assert!(!may_summarize(&id));
    assert!(db.inbox_settle("wrapper", &id, "sent", 5).unwrap());
    assert!(!may_summarize(&id));
    assert!(may_finish());
    register("c", 9);
    assert!(!may_finish());
    db.inbox_reset("wrapper", Some("author"), 6).unwrap();
    assert!(db.session_landings("local").unwrap().is_empty());
    assert!(may_finish());
    start(&db);
    assert!(!may_finish());
    assert!(db.session_can_finish("local", "other", "second").unwrap());
}

// [sessions.open] A claimed input has no body left in the store.
#[test]
fn an_input_claim_keeps_the_current_wrapper_until_the_outcome_is_known() {
    use vapor_proto::{
        ProviderKind,
        selection_effects::{SelectionBinding, WrapperObservation},
        session_input::{SendInput, SettleInput, Timing},
    };
    let db = VaporStore::open_in_memory("local").unwrap();
    let may_finish = || db.session_can_finish("local", "author", "wrapper").unwrap();
    let send = SendInput {
        target: vapor_proto::session_input::Target {
            subject: vapor_proto::session_approval::Subject {
                host_id: "local".into(),
                task_id: "author".into(),
                created_at_secs: 1,
                session_id: "wrapper".into(),
            },
            instance: "1".repeat(32),
            generation: "2".repeat(32),
        },
        request_id: "a".repeat(32),
        prompt_revision: 1,
        timing: Timing::Queue,
        steer_turn: None,
        text: "Check another example.".into(),
    };
    db.queue_input(&send, 1).unwrap();
    assert!(!may_finish());
    let receiver = SelectionBinding {
        pid: 2,
        child_pid: 3,
        provider: ProviderKind::Codex,
        payer: "codex:test".into(),
    };
    assert!(
        db.claim_input(&send.target, &receiver, 2)
            .unwrap()
            .is_some()
    );
    assert!(!may_finish());
    assert!(
        db.session_can_finish("local", "author", "replacement")
            .unwrap()
    );
    db.settle_input(
        &send.target,
        &SettleInput {
            request_id: send.request_id,
            observation: WrapperObservation::Submitted,
        },
    )
    .unwrap();
    assert!(may_finish());
}

// [sessions.open] A resolved question can have a reply waiting to reach its owner.
#[test]
fn an_answer_waiting_for_delivery_keeps_the_session_open() {
    use crate::notifications::{Step, Write};
    use vapor_events::{Timestamp, Trust};
    let db = VaporStore::open_in_memory("local").unwrap();
    let may_finish = || db.session_can_finish("local", "author", "wrapper").unwrap();
    let write = |ms: u64| Write {
        host: "local",
        request_id: None,
        writer: "user",
        trust: Trust::Internal,
        now: Timestamp::from_millis(1_800_000_000_000 + ms),
    };
    let question = serde_json::from_value(serde_json::json!({
        "need":"question", "origin":{"how":"declared","signal":"agent"}, "urgency":"active",
        "title":"Which file?", "refs":{"session":"author"},
        "request":{"actions":[{"id":"reply","label":"Reply"}],"answer_path":"mailbox"}
    }))
    .unwrap();
    db.open_notification(write(0), "ntf_1", "session/author/ask/file", question)
        .unwrap()
        .unwrap();
    assert!(!may_finish());
    let step = Step::Answer {
        given: vapor_notify::Given {
            action: "reply".into(),
            value: None,
            text: Some("Test file.".into()),
        },
        seen: None,
    };
    db.notification_step(write(1), "ntf_1", &step)
        .unwrap()
        .unwrap();
    assert!(!db.session_needs_you("author").unwrap());
    assert!(!may_finish());
    db.finish_ask_answer("ntf_1").unwrap();
    assert!(may_finish());
    let note = serde_json::from_value(serde_json::json!({
        "need":"followup", "origin":{"how":"extracted","signal":"summary"}, "urgency":"passive",
        "title":"An optional example.", "refs":{"session":"author"}
    }))
    .unwrap();
    db.open_notification(write(2), "ntf_2", "session/author/note", note)
        .unwrap()
        .unwrap();
    assert!(may_finish());
}

// [sessions.open] The monitor and its final wake have separate lifetimes.
#[test]
fn a_registered_monitor_blocks_completion_until_its_last_wake_settles() {
    use crate::monitors::{MonitorCommit, MonitorInsert, MonitorWakePut};
    use vapor_proto::monitors::{MonitorPhase, MonitorRecord, MonitorTarget};
    for cancel in [false, true] {
        let db = VaporStore::open_in_memory("local").unwrap();
        let may_finish = || db.session_can_finish("local", "author", "wrapper").unwrap();
        let mut monitor = MonitorRecord {
            id: "mon-1".into(),
            session_id: "wrapper".into(),
            target: MonitorTarget::Timer,
            phase: MonitorPhase::Active,
            label: "Release".into(),
            prompt: "Check the build.".into(),
            key: None,
            interval_secs: 60,
            checks_fired: 0,
            max_checks: if cancel { 2 } else { 1 },
            created_at_secs: 10,
            updated_at_secs: 10,
            next_check_at_secs: Some(70),
            expires_at_secs: 200,
            last_checked_at_secs: None,
            last_status: None,
            last_conclusion: None,
            last_error: None,
            consecutive_errors: 0,
            pending_message_id: None,
            detail: None,
        };
        assert!(matches!(
            db.monitor_insert(&monitor, 16).unwrap(),
            MonitorInsert::Created(_)
        ));
        assert!(!may_finish());
        assert!(db.session_can_finish("local", "other", "second").unwrap());
        let wake = MonitorWakePut {
            id: "monitor/mon-1/1".into(),
            session_record: "author".into(),
            wrapper_session: "wrapper".into(),
            text: "Check the build.".into(),
            source: "monitor".into(),
        };
        monitor.checks_fired = 1;
        monitor.updated_at_secs = 70;
        monitor.last_checked_at_secs = Some(70);
        monitor.pending_message_id = Some(wake.id.clone());
        monitor.next_check_at_secs = cancel.then_some(130);
        if !cancel {
            monitor.phase = MonitorPhase::Completed;
        }
        assert_eq!(
            db.monitor_commit_step(&monitor, std::slice::from_ref(&wake), 70)
                .unwrap(),
            MonitorCommit::Committed { queued_any: true }
        );
        assert!(!may_finish());
        if cancel {
            db.monitor_finish(&monitor.id, MonitorPhase::Cancelled, None, 71)
                .unwrap();
        } else {
            assert_eq!(db.inbox_claim("wrapper", 71).unwrap().unwrap().0, wake.id);
            assert!(!may_finish());
            assert!(db.inbox_settle("wrapper", &wake.id, "sent", 72).unwrap());
        }
        let ended = db.monitor_get(&monitor.id).unwrap().unwrap();
        assert!(ended.phase.is_terminal());
        assert_eq!(ended.pending_message_id, Some(wake.id));
        assert!(may_finish());
    }
}

// [sessions.open] A merge is not a receipt for work it triggered.
#[test]
fn a_merged_pr_can_gain_a_followup_and_a_revival_keeps_its_original_owner() {
    use vapor_proto::{
        ForgeKind, PrFollowupObligation, RevivalPacket, TrackedPrAction, TrackedPrKind,
        TrackedPrRecord,
    };
    let db = VaporStore::open_in_memory("local").unwrap();
    let may_finish = || db.session_can_finish("local", "author", "wrapper").unwrap();
    let mut pr = TrackedPrRecord {
        id: "pr-1".into(),
        forge: ForgeKind::GitHub,
        forge_host: String::new(),
        repo: "demo/client".into(),
        pr: 7,
        url: "https://github.com/demo/client/pull/7".into(),
        kind: TrackedPrKind::External,
        origin_session: Some("wrapper".into()),
        head_sha: "a".repeat(40),
        is_draft: false,
        conflicting: false,
        checks_failed: false,
        state: "open".into(),
        last_action: TrackedPrAction::None,
        last_notified_key: None,
        last_review_notified_at: 0,
        followup: None,
        created_at_secs: 1,
        updated_at_secs: 1,
    };
    db.tracked_pr_upsert("local", &pr).unwrap();
    assert!(!may_finish());
    pr.state = "merged".into();
    db.tracked_pr_save(&pr).unwrap();
    assert!(may_finish());
    pr.state = "open".into();
    pr.followup = Some(PrFollowupObligation {
        target_repo: "demo/app".into(),
        goal: "Update the client.".into(),
        context_ref: None,
        triggered_at_secs: None,
    });
    pr = db.tracked_pr_upsert("local", &pr).unwrap();
    assert_eq!(pr.state, "merged");
    assert!(!may_finish());
    pr.followup.as_mut().unwrap().triggered_at_secs = Some(5);
    db.tracked_pr_save(&pr).unwrap();
    assert!(may_finish());
    let packet = RevivalPacket {
        event_key: "revive".into(),
        forge: pr.forge,
        repo: pr.repo.clone(),
        pr: pr.pr,
        url: pr.url.clone(),
        head_sha: pr.head_sha.clone(),
        action: TrackedPrAction::MergedFollowup,
        summary: "Merged.".into(),
        evaluation_prompt: "Check the dependency.".into(),
        origin_session: pr.origin_session.clone(),
    };
    assert!(db.pr_revival_put("local", &packet, 6).unwrap());
    pr.origin_session = Some("other".into());
    db.tracked_pr_upsert("local", &pr).unwrap();
    assert!(!may_finish());
    assert!(db.session_can_finish("local", "other", "second").unwrap());
    assert!(db.tracked_pr_delete("local", &pr.id).unwrap());
    assert!(!may_finish());
    assert!(db.pr_revival_ack("local", &packet.event_key, 7).unwrap());
    assert!(may_finish());
}
