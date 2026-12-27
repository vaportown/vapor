// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A request, its edit history, and any change to a mission's open work
//! commit together. The daemon authorizes the caller and prepares Field
//! results before entering the write transaction.

use crate::{
    VaporStore, missions,
    sqlite_ffi::{SqlRow, SqliteConn},
    verification::{Fence, decision},
};
use vapor_proto::{
    LandingPhase,
    work::{Dependency, Edit, Event, Record, Subject},
};

const STALE: &str = "The work changed. Read it again before editing.";

fn record(row: &SqlRow) -> Result<Record, String> {
    row.json(0)
        .map_err(|_| "Vapor could not read this work.".into())
}

fn read(conn: &SqliteConn, id: u64) -> Result<Record, String> {
    let rows = conn.query_cached("SELECT state FROM work_records WHERE id=?1", &[id.into()])?;
    record(rows.first().ok_or("No work has that number.")?)
}

fn event(row: &SqlRow) -> Result<Event, String> {
    Ok(Event {
        revision: row.get_u64(0),
        at: row.get_u64(1),
        actor: row.get_string(2),
        edit: row.json(3).map_err(|_| "Vapor could not read this edit.")?,
    })
}

pub(crate) fn mission_has_open_work(conn: &SqliteConn, id: &str) -> Result<bool, String> {
    let rows = conn.query_cached(
        "SELECT 1 FROM work_records WHERE owner=?1 AND open=1 LIMIT 1",
        &[Subject::Mission(id.into()).key().into()],
    )?;
    Ok(!rows.is_empty())
}

// Keep the same identity checks as a landing's merged head. An earlier
// cancellation can leave the queued commit in head_sha after a merge.
#[derive(serde::Deserialize)]
struct Landing {
    repo: String,
    pr: u64,
    url: String,
    phase: LandingPhase,
    head_sha: String,
    merged_head: Option<String>,
    failed_check: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    required_ready: bool,
}

fn landing(conn: &SqliteConn, host: &str, url: &str, head: &str) -> Result<(), String> {
    let rows = conn.query_cached(
        "SELECT repo,pr,phase,head_sha,state_json FROM landings
         WHERE host=?1 AND url=?2 AND cancel_requested IS NULL LIMIT 2",
        &[host.into(), url.into()],
    )?;
    check_landing(
        match rows.as_slice() {
            [row] => Some(row),
            _ => None,
        },
        url,
        head,
    )
}

fn check_landing(row: Option<&SqlRow>, url: &str, head: &str) -> Result<(), String> {
    let Some(row) = row else {
        return Err("Vapor needs a tracked pull request for this URL.".into());
    };
    let state: Landing = row
        .json(4)
        .map_err(|_| "Vapor could not read this landing.")?;
    if state.repo != row.text(0)
        || state.pr != row.get_u64(1)
        || state.phase.as_str() != row.text(2)
        || state.url != url
        || head.is_empty()
        || head != row.text(3)
        || head != state.head_sha
    {
        return Err("The tracked pull request changed. Check its latest commit.".into());
    }
    let ready = match state.phase {
        LandingPhase::Checking | LandingPhase::Merging => state.required_ready,
        LandingPhase::Merged | LandingPhase::Advisory => state.merged_head.as_deref() == Some(head),
        LandingPhase::Failed | LandingPhase::Abandoned => false,
    };
    // A force merge can preserve a failed job. A merge receipt alone
    // cannot clear that failure, even for an advisory job.
    if !ready || state.failed_check.is_some() {
        return Err("The landing has no passing result for this commit.".into());
    }
    Ok(())
}

fn verify(
    conn: &SqliteConn,
    host: &str,
    work: &Record,
    fence: Option<&Fence>,
) -> Result<(), String> {
    for dep in &work.dependencies {
        if decision(conn, &work.project, &dep.topic)? != Some(dep.number) {
            return Err(format!(
                "The Field decision for {} changed. Read it again.",
                dep.topic
            ));
        }
    }
    if !work.checks.is_empty() {
        fence
            .ok_or("Run the required project checks before finishing.")?
            .validate_work(conn, work)?;
    }
    if let Some(target) = &work.target
        && let Some(url) = &target.url
    {
        landing(conn, host, url, &target.head)?;
    }
    Ok(())
}

fn open_work(conn: &SqliteConn, owner: Option<&Subject>) -> Result<Vec<Record>, String> {
    let reviewer = match owner {
        Some(Subject::Session(id)) => Some(id.clone()),
        _ => None,
    };
    conn.query_cached(
        "SELECT state FROM work_records
             WHERE open=1 AND (?1 IS NULL OR owner=?1 OR json_extract(state,'$.target.reviewer')=?2)
             ORDER BY id",
        &[owner.map(Subject::key).into(), reviewer.into()],
    )?
    .iter()
    .map(record)
    .collect()
}

impl VaporStore {
    pub fn work_fence(&self, work: &Record, fence: &Fence) -> Result<(), String> {
        self.lock()
            .conn
            .with_snapshot(|conn| fence.validate_work(conn, work))
    }

    pub fn work_decision(&self, project: &str, topic: &str) -> Result<Option<u64>, String> {
        decision(&self.lock().conn, project, topic)
    }

    pub fn mission_has_open_work(&self, id: &str) -> Result<bool, String> {
        mission_has_open_work(&self.lock().conn, id)
    }

    pub fn work_landing(&self, url: &str, head: &str) -> Result<(), String> {
        let db = self.lock();
        landing(&db.conn, &db.host, url, head)
    }

    /// Creation order also holds after a clock correction. A session sees its
    /// own work and reviews assigned to that exact session.
    pub fn work_list(&self, owner: Option<&Subject>) -> Result<Vec<Record>, String> {
        open_work(&self.lock().conn, owner)
    }

    pub fn work_get(&self, id: u64) -> Result<Record, String> {
        read(&self.lock().conn, id)
    }

    pub fn work_history(&self, id: u64, through: u64) -> Result<Vec<Event>, String> {
        self.lock()
            .conn
            .query_cached(
                "SELECT revision,at,actor,edit FROM work_events
             WHERE work=?1 AND revision<=?2 ORDER BY revision DESC LIMIT 32",
                &[id.into(), through.into()],
            )?
            .iter()
            .map(event)
            .collect()
    }

    /// Retrying a start returns the current record. The original owner can
    /// have transferred the work, so the caller must authorize the reply.
    #[allow(clippy::too_many_arguments)]
    pub fn work_start(
        &self,
        owner: &Subject,
        project: &str,
        key: &str,
        title: &str,
        next: &str,
        now: u64,
        folder: &str,
    ) -> Result<Record, String> {
        self.lock().conn.with_tx(|conn| {
            let origin = owner.key();
            let rows = conn.query_cached(
                "SELECT state,initial_next FROM work_records WHERE origin=?1 AND start_key=?2",
                &[origin.as_str().into(), key.into()],
            )?;
            if let Some(row) = rows.first() {
                let current = record(row)?;
                if current.project != project || current.title != title || row.text(1) != next {
                    return Err("That key started different work. Choose another key.".into());
                }
                return Ok(current);
            }
            let full = "SELECT 1 FROM work_records WHERE open=1 LIMIT 1 OFFSET 127";
            if !conn.query_cached(full, &[])?.is_empty() {
                return Err("Finish or cancel an open request before starting another.".into());
            }
            // The immediate transaction reserves the next number. Work is
            // closed in place so a delayed change can never name a new record.
            let max = conn.query_cached("SELECT coalesce(max(id),0) FROM work_records", &[])?;
            let id = max[0]
                .get_i64(0)
                .checked_add(1)
                .ok_or("No work numbers left.")?;
            let current = Record {
                id: id as u64,
                key: key.into(),
                revision: 1,
                project: project.into(),
                created: now,
                updated: now,
                origin: owner.clone(),
                owner: owner.clone(),
                title: title.into(),
                next: next.into(),
                wait: None,
                hold: None,
                target: None,
                dependencies: Vec::new(),
                checks: Vec::new(),
                pending: None,
                result: None,
                cancelled: false,
            };
            let state = serde_json::to_string(&current).map_err(|e| e.to_string())?;
            conn.execute_cached(
                "INSERT INTO work_records(id,origin,start_key,initial_next,owner,open,state)
                 VALUES(?1,?2,?3,?4,?2,1,?5)",
                &[
                    id.into(),
                    origin.into(),
                    key.into(),
                    next.into(),
                    state.into(),
                ],
            )?;
            if let Subject::Mission(mission) = owner {
                missions::work_changed(conn, mission, current.id, Some(folder), now)?;
            }
            Ok(current)
        })
    }

    /// The edit runs under SQLite's write lock. It must use only the record
    /// and prepared inputs, and must not call back into the store.
    #[allow(clippy::too_many_arguments)]
    pub fn work_change(
        &self,
        id: u64,
        revision: u64,
        actor: &str,
        edit: &Edit,
        now: u64,
        fence: Option<&Fence>,
        destination: Option<&str>,
        change: impl FnOnce(&mut Record) -> Result<(), String>,
    ) -> Result<Record, String> {
        let db = self.lock();
        db.conn.with_tx(|conn| {
            let mut current = read(conn, id)?;
            let new = i64::try_from(revision)
                .ok()
                .and_then(|n| n.checked_add(1))
                .ok_or(STALE)?;
            if revision != current.revision {
                let rows = conn.query_cached(
                    "SELECT revision,at,actor,edit FROM work_events WHERE work=?1 AND revision=?2",
                    &[id.into(), new.into()],
                )?;
                if let Some(row) = rows.first()
                    && row.text(2) == actor
                    && event(row)?.edit == *edit
                {
                    return Ok(current);
                }
                return Err(STALE.into());
            }
            if !current.open() {
                return Err("This work has closed.".into());
            }
            if matches!(edit, Edit::Finish { .. }) {
                verify(conn, &db.host, &current, fence)?;
            }
            if let Edit::Rely { topic, number } = edit
                && decision(conn, &current.project, topic)? != Some(*number)
            {
                return Err("Read the current Field decision and use its number.".into());
            }
            // [work.request] A commit can return after a handoff and
            // intervening heads. The latest target alone loses its authors.
            if let Edit::Target { head, reviewer, .. } = edit {
                let actor = Subject::Session(reviewer.clone()).key();
                let authored = conn.query_cached(
                    "SELECT 1 FROM work_events WHERE work=?1 AND actor=?2
                     AND json_extract(edit,'$.target.head')=?3 LIMIT 1",
                    &[id.into(), actor.into(), head.as_str().into()],
                )?;
                if !authored.is_empty() {
                    return Err("Choose a reviewer who did not propose this commit.".into());
                }
            }
            let effect_key = if let Edit::Pending { key, .. } = edit {
                if !conn
                    .query_cached(
                        "SELECT 1 FROM work_events WHERE work=?1 AND effect_key=?2",
                        &[id.into(), key.as_str().into()],
                    )?
                    .is_empty()
                {
                    return Err(
                        "This effect key has been used. Read its outcome before continuing.".into(),
                    );
                }
                Some(key.clone())
            } else {
                None
            };
            let owner = current.owner.clone();
            let at = now.max(current.updated);
            change(&mut current)?;
            current.revision = new as u64;
            current.updated = at;
            let state = serde_json::to_string(&current).map_err(|e| e.to_string())?;
            let action = serde_json::to_string(edit).map_err(|e| e.to_string())?;
            conn.execute_cached(
                "UPDATE work_records SET owner=?2,open=?3,state=?4 WHERE id=?1",
                &[
                    id.into(),
                    current.owner.key().into(),
                    current.open().into(),
                    state.into(),
                ],
            )?;
            conn.execute_cached(
                "INSERT INTO work_events(work,revision,at,actor,edit,effect_key)
                 VALUES(?1,?2,?3,?4,?5,?6)",
                &[
                    id.into(),
                    new.into(),
                    at.into(),
                    actor.into(),
                    action.into(),
                    effect_key.into(),
                ],
            )?;
            if !current.open() || current.owner != owner {
                if let Subject::Mission(from) = &owner {
                    missions::work_changed(conn, from, id, None, at)?;
                }
                if current.open()
                    && let Subject::Mission(to) = &current.owner
                {
                    let folder =
                        destination.ok_or("Read the destination mission's folder first.")?;
                    missions::work_changed(conn, to, id, Some(folder), at)?;
                }
            }
            Ok(current)
        })
    }
}

/// Current external blockers for a work record. The daemon controls which
/// details a reviewer may see. Finishing work rechecks them in the write.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct WorkConditions {
    pub changed: Vec<Dependency>,
    pub landing_error: Option<String>,
}

impl WorkConditions {
    fn check(
        record: &Record,
        current: impl Fn(&Dependency) -> bool,
        check_pr: impl FnOnce(&str, &str) -> Result<(), String>,
    ) -> Self {
        if !record.open() {
            return Self::default();
        }
        let changed = record
            .dependencies
            .iter()
            .filter(|dep| !current(dep))
            .cloned()
            .collect();
        let landing_error = record
            .target
            .as_ref()
            .and_then(|target| check_pr(target.url.as_deref()?, &target.head).err());
        Self {
            changed,
            landing_error,
        }
    }
}

struct WorkSnapshot {
    records: Vec<Record>,
    decisions: Vec<SqlRow>,
    watches: Vec<SqlRow>,
}

impl WorkSnapshot {
    fn load(conn: &SqliteConn, host: &str, records: Vec<Record>) -> Result<Self, String> {
        // Bind each set as one array to keep the SQL fixed and avoid SQLite's
        // parameter limit when many work items refer to the same decision.
        let numbers: Vec<_> = records
            .iter()
            .flat_map(|r| r.dependencies.iter().map(|dep| dep.number))
            .collect();
        let urls: Vec<_> = records
            .iter()
            .filter_map(|r| r.target.as_ref()?.url.as_deref())
            .collect();
        let decisions = if numbers.is_empty() {
            Vec::new()
        } else {
            conn.query_cached(
                "SELECT id,project,topic FROM field_entries
                 WHERE kind='decision' AND ended IS NULL AND id IN (SELECT value FROM json_each(?1))
                 ORDER BY id",
                &[serde_json::to_string(&numbers)
                    .map_err(|e| e.to_string())?
                    .into()],
            )?
        };
        // As in landing(), a missing or ambiguous URL cannot supply a receipt.
        let watches = if urls.is_empty() {
            Vec::new()
        } else {
            let urls = serde_json::to_string(&urls).map_err(|e| e.to_string())?;
            conn.query_cached(
                "SELECT repo,pr,phase,head_sha,state_json,url FROM landings
                 WHERE host=?1 AND url IN (SELECT value FROM json_each(?2)) AND cancel_requested IS NULL
                 GROUP BY url HAVING count(*)=1 ORDER BY url",
                &[host.into(), urls.into()],
            )?
        };
        Ok(Self {
            records,
            decisions,
            watches,
        })
    }

    fn into_overview(self) -> Vec<(Record, WorkConditions)> {
        // The queries return keys in numeric and binary string order.
        // Search those rows directly instead of allocating two more indexes.
        let decisions = self.decisions;
        let watches = self.watches;
        self.records
            .into_iter()
            .map(|record| {
                let checks = WorkConditions::check(
                    &record,
                    |dep| {
                        decisions
                            .binary_search_by_key(&dep.number, |row| row.get_u64(0))
                            .is_ok_and(|i| {
                                decisions[i].text(1) == record.project
                                    && decisions[i].text(2) == dep.topic
                            })
                    },
                    |url, head| {
                        let row = watches
                            .binary_search_by(|row| row.text(5).cmp(url))
                            .ok()
                            .map(|i| &watches[i]);
                        check_landing(row, url, head)
                    },
                );
                (record, checks)
            })
            .collect()
    }
}

impl VaporStore {
    pub fn work_conditions(&self, record: &Record) -> WorkConditions {
        WorkConditions::check(
            record,
            |dep| self.work_decision(&record.project, &dep.topic) == Ok(Some(dep.number)),
            |url, head| self.work_landing(url, head),
        )
    }

    /// Read open work and its decisions and landings from one SQLite snapshot.
    /// Decode the landing states after releasing the store lock.
    pub fn work_overview(&self) -> Result<Vec<(Record, WorkConditions)>, String> {
        let snapshot = self.work_snapshot(|conn| open_work(conn, None))?;
        Ok(snapshot.into_overview())
    }

    fn work_snapshot(
        &self,
        select: impl FnOnce(&SqliteConn) -> Result<Vec<Record>, String>,
    ) -> Result<WorkSnapshot, String> {
        let db = self.lock();
        db.conn
            .with_snapshot(|conn| WorkSnapshot::load(conn, &db.host, select(conn)?))
    }
}

#[cfg(test)]
mod tests;
