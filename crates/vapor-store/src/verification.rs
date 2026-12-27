// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local replay history. Only a completed attempt from a terminal outside a
//! session can satisfy a mission. A later attempt immediately retires it.

use crate::{
    VaporStore,
    sqlite_ffi::{SqlVal, SqliteConn},
};
use vapor_proto::verification::{Attempt, CheckOutcome, Requirement};

#[derive(Clone, Debug, Default)]
pub struct Fence {
    folder: String,
    project: String,
    pins: Vec<Requirement>,
    attempts: Vec<u64>,
}

fn decision(conn: &SqliteConn, project: &str, topic: &str) -> Result<Option<u64>, String> {
    Ok(conn.query("SELECT id FROM field_entries WHERE project=?1 AND topic=?2 AND kind='decision' AND ended IS NULL", &[project.into(),topic.into()])?.first().map(|row|row.get_u64(0)))
}

fn history(
    conn: &SqliteConn,
    project: &str,
    topic: &str,
    count: u64,
) -> Result<Vec<Attempt>, String> {
    let rows = conn.query(
        "SELECT number,revision,clean,digest,decision,author,started,finished,outcome,failed_case,worktree
         FROM field_attempts WHERE project=?1 AND topic=?2 ORDER BY number DESC LIMIT ?3",
        &[project.into(), topic.into(), count.into()],
    )?;
    rows.into_iter()
        .map(|row| {
            Ok(Attempt {
                number: row.get_u64(0),
                revision: row.get_string(1),
                clean: row.get_u64(2) != 0,
                digest: row.get_string(3),
                decision: (row.get_u64(4) != 0).then(|| row.get_u64(4)),
                author: row.get_opt_string(5),
                started: row.get_u64(6),
                finished: (row.get_u64(7) != 0).then(|| row.get_u64(7)),
                outcome: match row.text(8) {
                    "passed" => CheckOutcome::Passed,
                    "failed" => CheckOutcome::Failed,
                    "incomplete" => CheckOutcome::Incomplete,
                    _ => return Err("Unknown Field outcome.".into()),
                },
                failed_case: row.get_opt_string(9),
                worktree: row.get_string(10),
            })
        })
        .collect()
}

impl Fence {
    pub fn matches(&self, folder: &str, pins: &[Requirement]) -> bool {
        (pins.is_empty() || folder == self.folder)
            && self.pins == pins
            && self.attempts.len() == pins.len()
    }
    pub fn validate(&self, conn: &SqliteConn) -> Result<(), String> {
        for (pin, number) in self.pins.iter().zip(&self.attempts) {
            let rows = history(conn, &self.project, &pin.id, 1)?;
            let current = decision(conn, &self.project, &pin.id)?;
            if !rows.first().is_some_and(|a| {
                a.number == *number
                    && a.clean
                    && a.digest == pin.digest
                    && a.decision == current
                    && a.finished.is_some()
                    && a.author.is_none()
                    && a.outcome == CheckOutcome::Passed
            }) {
                return Err(format!(
                    "Replay {} from a terminal outside a session before completing this mission.",
                    pin.id
                ));
            }
        }
        Ok(())
    }
}

impl VaporStore {
    pub fn field_open(path: &std::path::Path) -> Result<Self, String> {
        let conn = SqliteConn::open_durable(path)?;
        if conn
            .query(
                "SELECT number FROM field_attempts INDEXED BY field_attempt_order LIMIT 0",
                &[],
            )
            .is_err()
        {
            conn.with_tx(|c| {
                c.exec_batch(include_str!("field.sql"))?;
                c.exec_batch(include_str!("verification.sql"))
            })?;
        }
        Ok(Self::with_conn(conn, "field"))
    }

    pub fn check_history(
        &self,
        project: &str,
        topic: &str,
        all: bool,
    ) -> Result<(Option<u64>, Vec<Attempt>), String> {
        self.read(|conn| {
            conn.with_snapshot(|c| {
                Ok((
                    decision(c, project, topic)?,
                    history(c, project, topic, if all { 20 } else { 1 })?,
                ))
            })
        })
    }

    pub fn begin_check(
        &self,
        project: &str,
        topic: &str,
        attempt: &Attempt,
    ) -> Result<u64, String> {
        self.write_tx(|c| {
            let current = decision(c, project, topic)?;
            let rows = c.query(
                "INSERT INTO field_attempts(project,topic,revision,clean,digest,decision,author,started,worktree)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9) RETURNING number",
                &[
                    project.into(),
                    topic.into(),
                    attempt.revision.as_str().into(),
                    u64::from(attempt.clean).into(),
                    attempt.digest.as_str().into(),
                    current.map_or(SqlVal::Null, Into::into),
                    attempt.author.clone().into(),
                    attempt.started.into(),
                    attempt.worktree.as_str().into(),
                ],
            )?;
            Ok(rows[0].get_u64(0))
        })
    }

    pub fn finish_check(
        &self,
        project: &str,
        topic: &str,
        attempt: &Attempt,
    ) -> Result<(), String> {
        self.write_tx(|c| {
            let outcome = match attempt.outcome {
                CheckOutcome::Passed => "passed",
                CheckOutcome::Failed => "failed",
                CheckOutcome::Incomplete => "incomplete",
            };
            let changed = c.execute(
                "UPDATE field_attempts SET finished=max(started,?1),outcome=?2,failed_case=?3,clean=clean AND ?4
                 WHERE project=?5 AND topic=?6 AND number=?7 AND revision=?8 AND digest=?9
                   AND author IS ?10 AND finished IS NULL AND decision IS ?11 AND worktree=?12",
                &[
                    attempt.finished.ok_or("Missing finish time.")?.into(),
                    outcome.into(),
                    attempt.failed_case.clone().into(),
                    u64::from(attempt.clean).into(),
                    project.into(),
                    topic.into(),
                    attempt.number.into(),
                    attempt.revision.as_str().into(),
                    attempt.digest.as_str().into(),
                    attempt.author.clone().into(),
                    decision(c, project, topic)?.map_or(SqlVal::Null, Into::into),
                    attempt.worktree.as_str().into(),
                ],
            )?;
            if changed != 1 {
                return Err("The replay or its decision changed. Start a new replay.".into());
            }
            Ok(())
        })
    }

    pub fn check_fence(
        &self,
        folder: &str,
        project: String,
        pins: &[Requirement],
        attempts: Vec<u64>,
    ) -> Result<Fence, String> {
        let fence = Fence {
            folder: folder.into(),
            project,
            pins: pins.to_vec(),
            attempts,
        };
        if !fence.matches(folder, pins) {
            return Err("Missing Field attempt.".into());
        }
        self.read(|conn| conn.with_snapshot(|conn| fence.validate(conn)))?;
        Ok(fence)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::field::{Draft, Kind};
    fn attempt() -> Attempt {
        Attempt {
            number: 0,
            worktree: "same".into(),
            revision: "a".repeat(40),
            digest: "b".repeat(64),
            clean: true,
            decision: None,
            author: None,
            started: 100,
            finished: Some(101),
            outcome: CheckOutcome::Passed,
            failed_case: None,
        }
    }
    fn pin() -> Requirement {
        Requirement {
            id: "retry".into(),
            digest: attempt().digest,
        }
    }
    // [field.project] [missions.turn]
    #[test]
    fn only_the_latest_start_can_count_and_a_decision_change_invalidates_it() {
        let db = VaporStore::open_in_memory("local").unwrap();
        let mut a = attempt();
        a.number = db.begin_check("app", "retry", &a).unwrap();
        assert!(
            db.check_fence("/app", "app".into(), &[pin()], vec![a.number])
                .is_err()
        );
        for other in ["app2", ""] {
            assert!(db.finish_check(other, "retry", &a).is_err());
        }
        let mut forged = a.clone();
        forged.worktree = "sibling".into();
        assert!(db.finish_check("app", "retry", &forged).is_err());
        forged.worktree.clone_from(&a.worktree);
        forged.author = Some("session".into());
        assert!(db.finish_check("app", "retry", &forged).is_err());
        db.finish_check("app", "retry", &a).unwrap();
        assert!(db.finish_check("app", "retry", &a).is_err());
        let old = db
            .check_fence("/app", "app".into(), &[pin()], vec![a.number])
            .unwrap();
        assert!(old.matches("/app", &[pin()]));
        assert!(!old.matches("/other", &[pin()]));
        assert!(!old.matches("/app", &[]));
        assert!(!Fence::default().matches("/app", &[pin()]));
        let mut slow = a.clone();
        slow.number = db.begin_check("app", "retry", &slow).unwrap();
        assert!(old.validate(&db.lock().conn).is_err());
        let mut fast = a.clone();
        fast.number = db.begin_check("app", "retry", &fast).unwrap();
        fast.outcome = CheckOutcome::Failed;
        db.finish_check("app", "retry", &fast).unwrap();
        db.finish_check("app", "retry", &slow).unwrap();
        let (_, past) = db.check_history("app", "retry", true).unwrap();
        assert_eq!(past, vec![fast, slow, a]);
        let mut latest = attempt();
        latest.number = db.begin_check("app", "retry", &latest).unwrap();
        db.finish_check("app", "retry", &latest).unwrap();
        let fence = db
            .check_fence("/app", "app".into(), &[pin()], vec![latest.number])
            .unwrap();
        db.field_write(
            "app",
            crate::field::Author::Person,
            &Draft {
                topic: "retry".into(),
                text: "Wait.".into(),
                kind: Kind::Decision,
                file: None,
                replaces: None,
                source: None,
            },
            || 102,
        )
        .unwrap();
        assert!(fence.validate(&db.lock().conn).is_err());
    }

    // [field.project]
    #[test]
    fn advisory_dirty_and_unfinished_runs_cannot_authorize_completion() {
        let db = VaporStore::open_in_memory("local").unwrap();
        for mut a in [
            Attempt {
                author: Some("local:ada".into()),
                ..attempt()
            },
            Attempt {
                clean: false,
                ..attempt()
            },
            Attempt {
                outcome: CheckOutcome::Incomplete,
                ..attempt()
            },
        ] {
            a.number = db.begin_check("app", "retry", &a).unwrap();
            db.finish_check("app", "retry", &a).unwrap();
            assert!(
                db.check_fence("/app", "app".into(), &[pin()], vec![a.number])
                    .is_err()
            );
        }
    }
}
