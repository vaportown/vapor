// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [field.project] Check every path under the same SQLite writer lock.
//! Each renewal keeps the reservation number and advances its revision.

mod decision;

use super::{Author, SELECT, entry, project_time};
use crate::{
    VaporStore,
    sqlite_ffi::{SqlVal, SqliteConn},
};
use decision::{Observation, Operation, REFUSED, decide, observe};
use serde::Serialize;
use sha2::{Digest, Sha256};
use vapor_proto::field::{Board, Change, Conflict, ConflictKind, Entry, Kind, Reserve, valid_id};

fn json(value: impl Serialize) -> Result<String, String> {
    serde_json::to_string(&value).map_err(|e| e.to_string())
}

fn deadline(at: u64) -> Result<u64, String> {
    at.checked_add(3600)
        .filter(|&n| valid_id(n))
        .ok_or_else(|| "Check the system clock.".into())
}

/// One metadata lookup per page. A renewal requires a live reservation, so the
/// interval from first write to final deadline has no gaps. A historical read
/// can filter on the final deadline, then recover the deadline at its cutoff.
pub(super) fn populate(conn: &SqliteConn, entries: &mut [Entry], at: u64) -> Result<(), String> {
    let mut work: Vec<_> = entries
        .iter_mut()
        .filter(|e| e.draft.kind == Kind::Work)
        .collect();
    if work.is_empty() {
        return Ok(());
    }
    let ids: Vec<_> = work.iter().map(|e| e.id).collect();
    let rows = conn.query_cached(
        "SELECT j.key,w.worker,r.revision,
             coalesce(r.expires,(SELECT initial_expires FROM field_renewals
                                  WHERE entry=j.value AND revision=2))
         FROM json_each(?1) j
         LEFT JOIN field_workers w ON w.entry=j.value
         LEFT JOIN field_renewals r ON r.seq=(
             SELECT seq FROM field_renewals
             WHERE entry=j.value AND at<=?2 ORDER BY at DESC,seq DESC LIMIT 1
         )",
        &[json(&ids)?.into(), at.into()],
    )?;
    for row in rows {
        let e = &mut work[row.get_u64(0) as usize];
        e.worker = row.get_opt_string(1);
        e.revision = Some(row.get_u64(2).max(1));
        if let Some(expires) = row.get_opt_i64(3) {
            e.expires = Some(expires as u64);
        }
    }
    Ok(())
}

/// Drive the lookup from the bounded input array, in the caller's order.
/// Missing or out-of-project numbers return no record.
fn lookup(
    conn: &SqliteConn,
    project: &str,
    at: u64,
    input: &str,
    files: bool,
) -> Result<Vec<Entry>, String> {
    let mut args = vec![project.into(), input.into()];
    let (column, filter) = if files {
        args.push(at.into());
        ("file", "AND ended IS NULL AND expires>?3")
    } else {
        ("id", "")
    };
    let sql = format!(
        "SELECT e.* FROM json_each(?2) j
         CROSS JOIN ({SELECT} WHERE project=?1 AND kind='work' {filter}) e
         ON e.{column}=j.value ORDER BY j.key"
    );
    let mut entries = conn
        .query_cached(&sql, &args)?
        .iter()
        .map(|row| entry(row, at))
        .collect::<Result<Vec<_>, _>>()?;
    populate(conn, &mut entries, at)?;
    Ok(entries)
}

struct Retry {
    hashes: [SqlVal; 2],
    require_active: bool,
}

fn retry(
    project: &str,
    actor: Option<&str>,
    key: Option<&str>,
    operation: &str,
    request: impl Serialize,
) -> Result<Option<Retry>, String> {
    let Some(key) = key else { return Ok(None) };
    let hash = |s: String| SqlVal::Blob(Sha256::digest(s).to_vec());
    Ok(Some(Retry {
        hashes: [
            hash(json((project, actor, key))?),
            hash(json((operation, request))?),
        ],
        require_active: operation != "done",
    }))
}

fn reservation_time(conn: &SqliteConn, project: &str, now: u64) -> Result<u64, String> {
    let at = project_time(conn, project, now)?;
    if !valid_id(at) {
        return Err("Check the system clock.".into());
    }
    Ok(at)
}

fn receipt(
    conn: &SqliteConn,
    project: &str,
    at: u64,
    key: &Retry,
) -> Result<Option<Board>, String> {
    let rows = conn.query_cached(
        "SELECT entries,request=?2,json_array_length(entries) FROM field_retries WHERE scope=?1",
        &key.hashes,
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    if row.get_i64(1) != 1 {
        return Err("This key belongs to another request. Choose a different key.".into());
    }
    // Return the original IDs in their current state. A lost reply
    // cannot turn an expired or released reservation back into a grant.
    let entries = lookup(conn, project, at, row.text(0), false)?;
    if entries.is_empty() || entries.len() as u64 != row.get_u64(2) {
        return Err("Field could not recover every reservation for this key.".into());
    }
    let conflicts = entries
        .iter()
        .filter(|e| key.require_active && e.ended.is_some())
        .map(|e| Conflict {
            kind: ConflictKind::Ended,
            id: e.id,
            entry: Some(e.clone()),
        })
        .collect();
    Ok(Some(Board {
        entries,
        conflicts,
        replayed: true,
        ..Board::default()
    }))
}

fn transact(
    db: &VaporStore,
    project: &str,
    now: impl FnOnce() -> u64,
    retry: Option<Retry>,
    apply: impl FnOnce(&SqliteConn, u64) -> Result<Board, String>,
) -> Result<Board, String> {
    db.write_tx(|conn| {
        let at = reservation_time(conn, project, now())?;
        if let Some(key) = &retry
            && let Some(board) = receipt(conn, project, at, key)?
        {
            return Ok(board);
        }
        let result = apply(conn, at)?;
        if let Some(key) = retry
            && result.conflicts.is_empty()
        {
            let [scope, request] = key.hashes;
            let ids: Vec<_> = result.entries.iter().map(|e| e.id).collect();
            conn.execute_cached(
                "INSERT INTO field_retries(scope,request,entries) VALUES(?1,?2,?3)",
                &[scope, request, json(&ids)?.into()],
            )?;
        }
        Ok(result)
    })
}

fn prepare_reservation(
    project: &str,
    author: Author<'_>,
    request: &Reserve,
) -> Result<(Option<String>, Option<Retry>), String> {
    request.check()?;
    let actor = author.identity()?;
    let key = retry(
        project,
        actor.as_deref(),
        request.key.as_deref(),
        "work",
        request,
    )?;
    Ok((actor, key))
}

impl VaporStore {
    /// [field.project] A chapter can disappear after a reservation commits.
    /// Recover only the matching receipt, without granting any new work.
    pub fn field_reservation_receipt(
        &self,
        project: &str,
        author: Author<'_>,
        request: &Reserve,
        now: impl FnOnce() -> u64,
    ) -> Result<Option<Board>, String> {
        let (_, Some(key)) = prepare_reservation(project, author, request)? else {
            return Ok(None);
        };
        self.read(|conn| {
            conn.with_snapshot(|conn| {
                let at = reservation_time(conn, project, now())?;
                receipt(conn, project, at, &key)
            })
        })
    }
}

pub(super) fn reserve(
    db: &VaporStore,
    project: &str,
    author: Author<'_>,
    request: &Reserve,
    now: impl FnOnce() -> u64,
) -> Result<Board, String> {
    let (actor, key) = prepare_reservation(project, author, request)?;
    let files = json(&request.files)?;
    transact(db, project, now, key, |conn, at| {
        let held = lookup(conn, project, at, &files, true)?;
        let checks = held.iter().map(|e| Observation::Live {
            mine: e.session == actor,
            current: false,
        });
        let results = decide(Operation::Reserve, actor.is_some(), checks)?;
        if !held.is_empty() {
            let mut conflicts = Vec::with_capacity(held.len());
            for (e, result) in held.into_iter().zip(results) {
                conflicts.push(Conflict {
                    kind: result.ok_or(REFUSED)?,
                    id: e.id,
                    entry: Some(e),
                });
            }
            return Ok(Board {
                conflicts,
                ..Board::default()
            });
        }
        let expires = deadline(at)?;
        let mut entries = Vec::with_capacity(request.files.len());
        for file in &request.files {
            conn.execute_cached(
                "INSERT INTO field_entries(project,session,at,kind,topic,body,file,source,expires)
                 VALUES(?1,?2,?3,'work',?4,?5,?6,?7,?8)",
                &[
                    project.into(),
                    actor.clone().into(),
                    at.into(),
                    request.topic.as_str().into(),
                    request.text.as_str().into(),
                    file.as_str().into(),
                    request.source.clone().into(),
                    expires.into(),
                ],
            )?;
            let id = conn.last_insert_rowid() as u64;
            if let Some(worker) = &request.worker {
                conn.execute_cached(
                    "INSERT INTO field_workers(entry,worker) VALUES(?1,?2)",
                    &[id.into(), worker.as_str().into()],
                )?;
            }
            entries.push(Entry {
                id,
                at,
                session: actor.clone(),
                draft: request.draft(file),
                worker: request.worker.clone(),
                revision: Some(1),
                expires: Some(expires),
                ended: None,
            });
        }
        Ok(Board {
            entries,
            ..Board::default()
        })
    })
}

pub(super) fn change(
    db: &VaporStore,
    project: &str,
    author: Author<'_>,
    request: &Change,
    renew: bool,
    now: impl FnOnce() -> u64,
) -> Result<Board, String> {
    request.check()?;
    let actor = author.identity()?;
    let op = if renew { "renew" } else { "done" };
    let key = retry(
        project,
        actor.as_deref(),
        request.key.as_deref(),
        op,
        request,
    )?;
    let ids = json(request.targets.iter().map(|r| r.id).collect::<Vec<_>>())?;
    transact(db, project, now, key, |conn, at| {
        let mut found = lookup(conn, project, at, &ids, false)?
            .into_iter()
            .peekable();
        let matched: Vec<_> = request
            .targets
            .iter()
            .map(|target| found.next_if(|e| e.id == target.id))
            .collect();
        let checks = matched
            .iter()
            .zip(&request.targets)
            .map(|(entry, target)| observe(entry.as_ref(), actor.as_deref(), target.revision));
        let operation = if renew {
            Operation::Renew
        } else {
            Operation::Release
        };
        let results = decide(operation, actor.is_some(), checks)?;
        let mut entries = Vec::with_capacity(matched.len());
        let mut conflicts = Vec::new();
        for ((entry, result), target) in matched.into_iter().zip(results).zip(&request.targets) {
            if let Some(kind) = result {
                conflicts.push(Conflict {
                    id: target.id,
                    kind,
                    entry,
                });
            } else {
                entries.push(entry.ok_or(REFUSED)?);
            }
        }
        if !conflicts.is_empty() {
            return Ok(Board {
                conflicts,
                ..Board::default()
            });
        }
        for (e, target) in entries.iter_mut().zip(&request.targets) {
            if renew {
                let expires = deadline(at)?;
                let revision = target.revision + 1;
                if !valid_id(revision) {
                    return Err("Release this reservation before reserving the file again.".into());
                }
                conn.execute_cached(
                    "INSERT INTO field_renewals(project,entry,revision,at,expires,initial_expires)
                     VALUES(?1,?2,?3,?4,?5,CASE WHEN ?3=2 THEN ?6 END)",
                    &[
                        project.into(),
                        e.id.into(),
                        revision.into(),
                        at.into(),
                        expires.into(),
                        e.expires.map_or(SqlVal::Null, Into::into),
                    ],
                )?;
                conn.execute_cached(
                    "UPDATE field_entries SET expires=?2 WHERE id=?1",
                    &[e.id.into(), expires.into()],
                )?;
                e.expires = Some(expires);
                e.revision = Some(revision);
            } else {
                conn.execute_cached(
                    "INSERT INTO field_changes(entry,op,author,at) VALUES(?1,'done',?2,?3)",
                    &[e.id.into(), actor.clone().into(), at.into()],
                )?;
                conn.execute_cached(
                    "UPDATE field_entries SET ended=?2 WHERE id=?1",
                    &[e.id.into(), at.into()],
                )?;
                e.ended = Some(at);
            }
        }
        Ok(Board {
            entries,
            ..Board::default()
        })
    })
}

#[cfg(test)]
mod tests;
