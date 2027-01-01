// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [field.project] Feed the Blood model observations from the real SQLite
//! transactions. Keep the clock explicit and each transition in a fresh
//! project. No user database, command execution, or daemon is involved.

use std::collections::BTreeMap;
use vapor_proto::{
    field::{Action, Board, Change, ConflictKind, Draft, Kind, Reservation, Reserve, Status},
    verification::{Attempt, CheckOutcome, Requirement},
    work::{Subject, Target},
};
use vapor_store::{VaporStore, field::Author};

const OWNER: Author<'_> = Author::Session("writer");

fn change(ids: [u64; 2], revisions: [u64; 2], renew: bool, retry: bool) -> Action {
    let targets = ids
        .into_iter()
        .zip(revisions)
        .filter(|(_, revision)| *revision != 0)
        .map(|(id, revision)| Reservation { id, revision })
        .collect();
    let request = Change {
        targets,
        key: retry.then(|| "change".into()),
    };
    if renew {
        Action::Renew(request)
    } else {
        Action::Finish(request)
    }
}

fn entries(board: &Board) -> BTreeMap<u64, u64> {
    assert!(!board.more);
    let mut current = BTreeMap::new();
    for e in &board.entries {
        assert_eq!(e.session.as_deref(), Some("writer"));
        assert!(e.ended.is_none());
        assert!(current.insert(e.id, e.revision.unwrap()).is_none());
    }
    current
}

fn edge(db: &VaporStore, project: &str, state: [u64; 2], op: u8) -> [u64; 4] {
    let call = |who, action: &Action, at| db.field_action(project, who, action, || at).unwrap();
    let reserve = Action::Reserve(Reserve {
        files: vec!["left".into(), "right".into()],
        topic: "both".into(),
        text: "Edit both files".into(),
        key: Some("start".into()),
        worker: None,
        source: None,
    });
    let start = call(OWNER, &reserve, 10);
    let ids = [start.entries[0].id, start.entries[1].id];
    for (i, &revision) in state.iter().enumerate() {
        if revision != 1 {
            let mut target = [0, 0];
            target[i] = 1;
            let result = call(OWNER, &change(ids, target, revision == 2, false), 20);
            assert!(result.conflicts.is_empty());
        }
    }
    let status = Action::Status(Status::default());
    let before = call(OWNER, &status, 21);
    let mut known = entries(&before);
    let snapshot = |view: &BTreeMap<u64, u64>| ids.map(|id| view.get(&id).copied().unwrap_or(0));
    assert_eq!(snapshot(&known), state);
    let mut errors = [0, 0];
    let now = if op == 0 {
        // Expiry is a change even when nothing is written.
        3620
    } else {
        let who = if op >= 18 {
            Author::Session("peer")
        } else {
            OWNER
        };
        let wanted = [u64::from(op / 3 % 3), u64::from(op % 3)];
        let action = change(ids, wanted, op % 18 >= 9, true);
        let first = call(who, &action, 30);
        assert!(!first.replayed);
        for conflict in &first.conflicts {
            let i = ids.iter().position(|id| *id == conflict.id).unwrap();
            assert_eq!(errors[i], 0);
            errors[i] = match conflict.kind {
                ConflictKind::Ended => 1,
                ConflictKind::WrongWriter => 2,
                ConflictKind::Stale => 3,
                other => panic!("Unexpected reservation conflict {other:?}"),
            };
        }
        if first.conflicts.is_empty() {
            assert_eq!(
                first.entries.len(),
                wanted.iter().filter(|&&r| r != 0).count()
            );
            let again = call(who, &action, 31);
            assert!(again.replayed && again.conflicts.is_empty());
            let receipt = |b: &Board| {
                b.entries
                    .iter()
                    .map(|e| (e.id, e.revision, e.ended))
                    .collect::<Vec<_>>()
            };
            assert_eq!(receipt(&again), receipt(&first));
        } else {
            assert!(first.entries.is_empty());
        }
        31
    };
    let after = before.status.unwrap().cursor.unwrap();
    let delta = call(
        OWNER,
        &Action::Status(Status {
            after: Some(after),
            ..Status::default()
        }),
        now,
    );
    known.extend(entries(&delta));
    for id in delta.status.unwrap().removed {
        assert!(known.remove(&id).is_some());
    }
    assert_eq!(known, entries(&call(OWNER, &status, now)));
    let retry = call(OWNER, &reserve, now);
    assert!(retry.replayed);
    assert_eq!(retry.entries.len(), 2);
    for (entry, id) in retry.entries.iter().zip(ids) {
        assert_eq!(entry.id, id);
        assert_eq!(entry.ended.is_none(), known.contains_key(&id));
        assert_eq!(
            retry
                .conflicts
                .iter()
                .any(|c| c.id == id && c.kind == ConflictKind::Ended),
            !known.contains_key(&id)
        );
    }
    let [a, b] = snapshot(&known);
    [a, b, errors[0], errors[1]]
}

// [work.request] Check the target head, pinned definition, current decision,
// latest attempt, author, cleanliness, completion, and outcome independently.
fn evidence(db: &VaporStore) -> Vec<bool> {
    let mut work = db
        .work_start(
            &Subject::Session("worker".into()),
            "app",
            "build",
            "Build",
            "Test",
            1,
            "/app",
        )
        .unwrap();
    let pin = Requirement {
        id: "build".into(),
        digest: "a".repeat(64),
    };
    work.checks.push(pin.clone());
    (0..=255u8)
        .map(|mask| {
            let project = format!("checks{mask}");
            work.project.clone_from(&project);
            let mut attempt = Attempt {
                number: 0,
                worktree: "test".into(),
                revision: "b".repeat(40),
                digest: if mask & 2 != 0 {
                    "c".repeat(64)
                } else {
                    pin.digest.clone()
                },
                clean: mask & 32 == 0,
                decision: None,
                author: (mask & 16 != 0).then(|| "session".into()),
                started: 10,
                finished: Some(11),
                failed_case: None,
                outcome: if mask & 128 == 0 {
                    CheckOutcome::Passed
                } else {
                    CheckOutcome::Failed
                },
            };
            work.target = Some(Target {
                head: if mask & 1 == 0 {
                    attempt.revision.clone()
                } else {
                    "d".repeat(40)
                },
                reviewer: "reviewer".into(),
                author: "worker".into(),
                url: None,
                review: None,
            });
            attempt.number = db.begin_check(&project, &pin.id, &attempt).unwrap();
            if mask & 64 == 0 {
                db.finish_check(&project, &pin.id, &attempt).unwrap();
            }
            let acquire =
                || db.check_fence("/app", project.clone(), &work.checks, vec![attempt.number]);
            let captured = acquire();
            if mask & 4 != 0 {
                let draft = Draft {
                    kind: Kind::Decision,
                    topic: pin.id.clone(),
                    text: "Use a new build.".into(),
                    file: None,
                    replaces: None,
                    source: None,
                };
                db.field_write(&project, Author::Person, &draft, || 12)
                    .unwrap();
                if mask & 64 != 0 {
                    assert!(db.finish_check(&project, &pin.id, &attempt).is_err());
                }
            }
            if mask & 8 != 0 {
                // Leave the new attempt unfinished, as after an interruption.
                db.begin_check(&project, &pin.id, &attempt).unwrap();
            }
            let current = captured
                .and_then(|fence| db.work_fence(&work, &fence))
                .is_ok();
            assert_eq!(
                current,
                acquire()
                    .and_then(|fence| db.work_fence(&work, &fence))
                    .is_ok()
            );
            assert_eq!(current, db.work_evidence_hint(&work).is_ok());
            current
        })
        .collect()
}

fn main() {
    let db = VaporStore::open_in_memory("test").unwrap();
    let mut changes = Vec::new();
    for a in 0..=2 {
        for b in 0..=2 {
            // op = 3 * left + right + 9 for renewal + 18 for a peer.
            // A renewal expects revision one so every result fits the graph.
            for op in [
                0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 13, 19, 20, 21, 22, 23, 24, 25, 26, 28, 30, 31,
            ] {
                let project = format!("pair{a}{b}-{op}");
                let observed = edge(&db, &project, [a, b], op);
                changes.push((a, b, op, observed));
            }
        }
    }
    println!(
        "{}",
        serde_json::json!({"changes": changes, "evidence":evidence(&db)})
    );
}
