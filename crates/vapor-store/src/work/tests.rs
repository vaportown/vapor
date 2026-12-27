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

// [work.request]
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
    }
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

// [work.request]
#[test]
fn overview_keeps_the_decisions_and_watch_from_the_record_snapshot() {
    let dir = crate::TestDir::new("work-overview");
    let path = dir.join("store");
    let db = VaporStore::open(&path, "here").unwrap();
    let writer = VaporStore::open(&path, "here").unwrap();
    seed_overview(&db, 1);
    let before = db
        .work_snapshot(|conn| {
            let rows = open_work(conn, None)?;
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
    assert_eq!(before[0].1, WorkConditions::default());
    let after = db.work_overview().unwrap();
    assert_eq!(after[0].1.changed, before[0].0.dependencies[..1]);
    assert!(after[0].1.landing_error.is_some());
}
