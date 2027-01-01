// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Local replay history. Only a completed attempt from a terminal outside a
//! session can satisfy a mission. A later attempt immediately retires it.

use crate::{
    VaporStore,
    sqlite_ffi::{SqlRow, SqlVal, SqliteConn},
};
use vapor_proto::{
    verification::{Attempt, CheckOutcome, Requirement},
    work::Record,
};

#[derive(Clone, Debug, Default)]
pub struct Fence {
    folder: String,
    project: String,
    pins: Vec<Requirement>,
    attempts: Vec<u64>,
}

pub(crate) fn decision(
    conn: &SqliteConn,
    project: &str,
    topic: &str,
) -> Result<Option<u64>, String> {
    Ok(conn.query_cached("SELECT id FROM field_entries WHERE project=?1 AND topic=?2 AND kind='decision' AND ended IS NULL", &[project.into(),topic.into()])?.first().map(|row|row.get_u64(0)))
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
    rows.iter().map(decode_attempt).collect()
}

fn decode_attempt(row: &SqlRow) -> Result<Attempt, String> {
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
}

// A pin's digest and reviewed head can differ between requests, even when
// they share the same latest replay. Compare them separately for each card.
pub(crate) struct WorkEvidence(Vec<SqlRow>);

impl WorkEvidence {
    pub(crate) fn load(conn: &SqliteConn, records: &[Record]) -> Result<Self, String> {
        let keys: Vec<_> = records
            .iter()
            .filter(|r| r.open())
            .flat_map(|r| {
                r.checks
                    .iter()
                    .map(move |pin| (r.project.as_str(), pin.id.as_str()))
            })
            .collect();
        if keys.is_empty() {
            return Ok(Self(Vec::new()));
        }
        // Seek once per (project, topic) in field_attempt_order. A newer
        // unfinished replay supersedes an older pass, even across worktrees.
        let rows = conn.query_cached(
            "WITH pins(project,topic) AS (
                 SELECT DISTINCT json_extract(value,'$[0]'),json_extract(value,'$[1]')
                 FROM json_each(?1))
             SELECT a.number,a.revision,a.clean,a.digest,a.decision,a.author,a.started,
                    a.finished,a.outcome,a.failed_case,a.worktree,a.project,a.topic,d.id
             FROM pins p
             JOIN field_attempts a ON a.number=(
                 SELECT number FROM field_attempts
                 WHERE project=p.project AND topic=p.topic
                 ORDER BY number DESC LIMIT 1)
             LEFT JOIN field_entries d ON d.project=a.project AND d.topic=a.topic
                 AND d.kind='decision' AND d.ended IS NULL
             ORDER BY a.project,a.topic",
            &[serde_json::to_string(&keys)
                .map_err(|e| e.to_string())?
                .into()],
        )?;
        Ok(Self(rows))
    }

    pub(crate) fn hint(&self, record: &Record) -> Result<(), String> {
        let head = record.target.as_ref().map(|t| t.head.as_str());
        for pin in &record.checks {
            let key = (record.project.as_str(), pin.id.as_str());
            let row = self
                .0
                .binary_search_by(|row| (row.text(11), row.text(12)).cmp(&key))
                .ok()
                .map(|i| &self.0[i]);
            let attempt = row.map(decode_attempt).transpose()?;
            let current = row.and_then(|r| r.get_opt_i64(13)).map(|id| id as u64);
            check_attempt(attempt.as_ref(), current, pin, head, None)?;
        }
        Ok(())
    }
}

// A summary can rule out a replay from the database alone. Only the finish
// path also pins the attempt number after inspecting the current worktree.
fn check_latest(
    conn: &SqliteConn,
    project: &str,
    pin: &Requirement,
    head: Option<&str>,
    number: Option<u64>,
) -> Result<(), String> {
    let rows = history(conn, project, &pin.id, 1)?;
    check_attempt(
        rows.first(),
        decision(conn, project, &pin.id)?,
        pin,
        head,
        number,
    )
}

fn check_attempt(
    latest: Option<&Attempt>,
    current: Option<u64>,
    pin: &Requirement,
    head: Option<&str>,
    number: Option<u64>,
) -> Result<(), String> {
    let why = match latest {
        None => "is missing",
        Some(a) if number.is_some_and(|n| n != a.number) => "changed during verification",
        Some(a) if a.digest != pin.digest => "uses a different test definition",
        Some(a) if head.is_some_and(|sha| sha != a.revision) => "ran on another commit",
        Some(a) if a.decision != current => "predates the current decision",
        Some(a) if !a.clean => "ran with uncommitted changes",
        Some(a) if a.finished.is_none() || a.outcome == CheckOutcome::Incomplete => "is incomplete",
        Some(a) if a.outcome == CheckOutcome::Failed => "failed",
        Some(a) if a.author.is_some() => "is advisory",
        Some(_) => return Ok(()),
    };
    Err(format!("Field replay for {} {why}.", pin.id))
}

impl Fence {
    pub fn matches(&self, folder: &str, pins: &[Requirement]) -> bool {
        (pins.is_empty() || folder == self.folder)
            && self.pins == pins
            && self.attempts.len() == pins.len()
    }
    pub fn validate(&self, conn: &SqliteConn) -> Result<(), String> {
        self.validate_at(conn, None)
    }

    pub(crate) fn validate_work(
        &self,
        conn: &SqliteConn,
        work: &vapor_proto::work::Record,
    ) -> Result<(), String> {
        if work.checks.is_empty() {
            return Ok(());
        }
        if self.project != work.project
            || self.pins != work.checks
            || self.attempts.len() != work.checks.len()
        {
            return Err("The project or its required checks changed. Read the work again.".into());
        }
        self.validate_at(
            conn,
            work.target.as_ref().map(|target| target.head.as_str()),
        )
    }

    fn validate_at(&self, conn: &SqliteConn, head: Option<&str>) -> Result<(), String> {
        for (pin, number) in self.pins.iter().zip(&self.attempts) {
            check_latest(conn, &self.project, pin, head, Some(*number))?;
        }
        Ok(())
    }
}

impl VaporStore {
    /// [work.request] A missing or stale replay can block work immediately.
    /// Success leaves Git and the pinned tests to the completion check.
    pub fn work_evidence_hint(&self, work: &vapor_proto::work::Record) -> Result<(), String> {
        if work.checks.is_empty() {
            return Ok(());
        }
        let head = work.target.as_ref().map(|t| t.head.as_str());
        self.read(|conn| {
            conn.with_snapshot(|conn| {
                for pin in &work.checks {
                    check_latest(conn, &work.project, pin, head, None)?;
                }
                Ok(())
            })
        })
    }

    pub fn field_open(path: &std::path::Path) -> Result<Self, String> {
        let conn = SqliteConn::open_durable(path)?;
        // Check the status origin and prepare the other tables and indexes
        // without scanning them. An earlier schema can lack sequence zero.
        let ready = conn
            .query(
                "SELECT seq FROM field_edit_ids WHERE seq=0
                 UNION ALL SELECT * FROM (
                     SELECT number FROM field_attempts INDEXED BY field_attempt_order
                     UNION ALL SELECT seq FROM field_renewals
                     UNION ALL SELECT seq FROM field_edits
                     UNION ALL SELECT day FROM field_stats
                     UNION ALL SELECT id FROM field_entries INDEXED BY field_active
                     WHERE kind='work' AND ended IS NULL LIMIT 0
                 )",
                &[],
            )
            .is_ok_and(|rows| !rows.is_empty());
        if !ready {
            conn.with_tx(|c| {
                c.exec_batch(include!("field/schema.rs"))?;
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

    /// [field.project] A request stores its project. A mission stores a folder
    /// that the caller resolves outside the database lock. Standalone Field
    /// databases may have neither table. Read only check IDs and mission folders.
    pub fn check_dependents(&self, project: &str) -> Result<Vec<(Option<String>, String)>, String> {
        self.read(|conn| {
            conn.with_snapshot(|conn| {
                let tables = conn.query_cached(
                    "SELECT name FROM sqlite_master WHERE type='table'
                 AND name IN ('mission_checks','work_records')",
                    &[],
                )?;
                let mut pins = Vec::new();
                for table in tables {
                    let rows = match table.text(0) {
                        "mission_checks" => conn.query_cached(
                            "SELECT m.folder, json_extract(pin.value,'$.id')
                         FROM mission_checks c JOIN missions m ON m.id=c.mission_id,
                              json_each(c.pins) pin
                         WHERE m.status IN ('active','paused') AND json_valid(c.pins)",
                            &[],
                        )?,
                        "work_records" => conn.query_cached(
                            "SELECT NULL, json_extract(pin.value,'$.id')
                         FROM work_records w, json_each(w.state,'$.checks') pin
                         WHERE w.open=1 AND json_valid(w.state)
                           AND json_extract(w.state,'$.project')=?1",
                            &[project.into()],
                        )?,
                        _ => continue,
                    };
                    pins.extend(rows.iter().map(|r| (r.get_opt_string(0), r.get_string(1))));
                }
                Ok(pins)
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
    // [work.request] [field.project]
    #[test]
    fn request_hints_explain_only_known_defects_in_the_latest_attempt() {
        use vapor_proto::work::{Subject, Target};
        let db = VaporStore::open_in_memory("local").unwrap();
        let mut work = db
            .work_start(
                &Subject::Session("worker".into()),
                "app",
                "test",
                "Test",
                "Retry",
                1,
                "/app",
            )
            .unwrap();
        assert!(db.work_evidence_hint(&work).is_ok());
        work.checks.push(pin());
        let reason = |work: &vapor_proto::work::Record| db.work_evidence_hint(work).unwrap_err();
        assert!(reason(&work).contains("missing"));
        let mut good = attempt();
        good.number = db.begin_check("app", "retry", &good).unwrap();
        assert!(reason(&work).contains("incomplete"));
        db.finish_check("app", "retry", &good).unwrap();
        assert!(db.work_evidence_hint(&work).is_ok());
        work.target = Some(Target {
            head: "c".repeat(40),
            reviewer: "reviewer".into(),
            author: "worker".into(),
            url: None,
            review: None,
        });
        assert!(reason(&work).contains("commit"));
        work.target
            .as_mut()
            .unwrap()
            .head
            .clone_from(&good.revision);
        for (mut changed, why) in [
            (
                Attempt {
                    clean: false,
                    ..attempt()
                },
                "uncommitted",
            ),
            (
                Attempt {
                    digest: "d".repeat(64),
                    ..attempt()
                },
                "definition",
            ),
            (
                Attempt {
                    outcome: CheckOutcome::Failed,
                    ..attempt()
                },
                "failed",
            ),
            (
                Attempt {
                    author: Some("session".into()),
                    ..attempt()
                },
                "advisory",
            ),
        ] {
            changed.number = db.begin_check("app", "retry", &changed).unwrap();
            db.finish_check("app", "retry", &changed).unwrap();
            assert!(reason(&work).contains(why));
        }
        good.number = db.begin_check("app", "retry", &good).unwrap();
        db.finish_check("app", "retry", &good).unwrap();
        assert!(db.work_evidence_hint(&work).is_ok());
        db.field_write(
            "app",
            crate::field::Author::Person,
            &Draft {
                topic: "retry".into(),
                text: "Wait".into(),
                kind: Kind::Decision,
                file: None,
                replaces: None,
                source: None,
            },
            || 110,
        )
        .unwrap();
        assert!(reason(&work).contains("decision"));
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
    fn only_open_requests_in_the_project_contribute_to_a_replay_preview() {
        let db = VaporStore::open_in_memory("local").unwrap();
        db.lock()
            .conn
            .exec_batch(
                r#"
            INSERT INTO work_records(origin,start_key,initial_next,owner,open,state) VALUES
             ('s','a','','s',1,'{"project":"app","checks":[{"id":"retry"}]}'),
             ('s','b','','s',0,'{"project":"app","checks":[{"id":"done"}]}'),
             ('s','c','','s',1,'{"project":"other","checks":[{"id":"retry"}]}');
        "#,
            )
            .unwrap();
        assert_eq!(
            db.check_dependents("app").unwrap(),
            [(None, "retry".into())]
        );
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
