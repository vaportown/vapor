// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local, actor-bound Field revisions and per-pass admissions. Reads resolve all
//! evidence against the same database transaction and current text policy.
use crate::forum_quotes::{QuoteScope, TextCheck, scoped_quotes, valid_project};
use crate::{SqlVal, SqliteConn, VaporStore, scrub_text_secrets};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::collections::BTreeSet;
use vapor_proto::field_memory::*;

pub mod feedback;
mod search;
#[cfg(test)]
mod tests;
mod write;

const EXPIRED: &str = "Field memory deadline passed during the transaction";
const SCHEMA: &str = include_str!("field_memory/schema.sql");
const MAX_REFERENCES: usize = 32;
const MAX_DEPTH: usize = 8;
const MAX_VISITS: usize = 128;

fn encode<T: serde::Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value).map_err(|e| e.to_string())
}

fn safe(text: &str, check: &TextCheck<'_>) -> Result<bool, String> {
    Ok(scrub_text_secrets(text).1 == 0 && check(text)?)
}

fn active_mission(
    db: &SqliteConn,
    host: &str,
    project: &str,
    run: &str,
) -> Result<Option<String>, String> {
    let rows = db.query_cached(
        "SELECT m.id FROM mission_runs r JOIN mission_records m ON m.host=r.host AND m.id=r.mission_id
         WHERE r.host=?1 AND r.id=?2 AND m.project=?3 AND r.launch_claimed=1 AND r.settled=0
         AND r.checkpoint IS NULL AND json_extract(r.admission,'$.brief.project')=m.project
         AND json_extract(m.data,'$.mission.active_run_id')=r.id AND json_extract(m.data,'$.mission.status')='active'
         AND json_extract(m.data,'$.brief_generation')=r.brief_generation",
        &[host.into(),run.into(),project.into()])?;
    Ok(rows.first().map(|r| r.get_string(0)))
}

struct Reader<'a> {
    db: &'a SqliteConn,
    host: &'a str,
    project: &'a str,
    run: Option<&'a str>,
    actor: String,
    grant: Option<MemoryGrant>,
    disclose: bool,
    valid_until: Cell<u64>,
    now: u64,
    check: &'a TextCheck<'a>,
}

impl<'a> Reader<'a> {
    fn open(
        db: &'a SqliteConn,
        host: &'a str,
        project: &'a str,
        run: Option<&'a str>,
        now: u64,
        check: &'a TextCheck<'a>,
    ) -> Result<Option<Self>, String> {
        if !valid_project(project) || now > i64::MAX as u64 || !safe(project, check)? {
            return Ok(None);
        }
        let mut actor = "person".to_owned();
        let mut grant = None;
        if let Some(id) = run {
            let Some(mission) = active_mission(db, host, project, id)? else {
                return Ok(None);
            };
            let policy = db.query_cached("SELECT policy FROM _field_memory_grants WHERE host=?1 AND project=?2 AND run=?3 AND policy IS NOT NULL",
                &[host.into(),project.into(),id.into()])?;
            let Some(policy) = policy.first() else {
                return Ok(None);
            };
            let g: MemoryGrant = policy.json(0).map_err(|e| e.to_string())?;
            if g.expires_at <= now || g.retain_until <= now {
                return Ok(None);
            }
            actor = format!("mission/{mission}");
            grant = Some(g);
        }
        Ok(Some(Self {
            db,
            host,
            project,
            run,
            actor,
            valid_until: Cell::new(
                grant
                    .as_ref()
                    .map_or(u64::MAX, |g| g.expires_at.min(g.retain_until)),
            ),
            grant,
            disclose: false,
            now,
            check,
        }))
    }

    fn for_disclosure(
        db: &'a SqliteConn,
        host: &'a str,
        query: &'a MemoryRead,
        run: Option<&'a str>,
        now: u64,
        check: &'a TextCheck<'a>,
    ) -> Result<Option<Self>, String> {
        let Some(mut reader) = Self::open(db, host, &query.project, run, now, check)? else {
            return Ok(None);
        };
        if let Some(g) = &reader.grant {
            let Some(d) = &g.disclosure else {
                return Ok(None);
            };
            if query.purpose.as_deref() != Some(&d.purpose) || now >= d.expires_at {
                return Ok(None);
            }
            reader.disclose = true;
            reader
                .valid_until
                .set(reader.valid_until.get().min(d.expires_at));
        }
        Ok(Some(reader))
    }

    fn read(
        &self,
        query: &MemoryRead,
        visits: &mut usize,
        depth: usize,
    ) -> Result<Option<MemoryEntry>, String> {
        if depth > MAX_DEPTH || *visits >= MAX_VISITS {
            return Ok(None);
        }
        *visits += 1;
        let (name, revision) = match exact_reference(&query.reference) {
            Some((name, n)) => (name, SqlVal::from(i64::from(n))),
            None if stable_reference(&query.reference) => (query.reference.as_str(), SqlVal::Null),
            _ => return Ok(None),
        };
        let bound = |v: Option<u64>| v.map_or(SqlVal::Null, |n| n.min(i64::MAX as u64).into());
        let rows = self.db.query_cached(
            "SELECT data,expires,quarantined FROM _field_memory_revisions
            WHERE host=?1 AND project=?2 AND ref=?3 AND (?4 IS NULL OR rev=?4)
            AND (?5 IS NULL OR seq<=?5) AND (?6 IS NULL OR effective<=?6)
            ORDER BY rev DESC LIMIT 1",
            &[
                self.host.into(),
                self.project.into(),
                name.into(),
                revision,
                bound(query.known_through),
                bound(query.effective_at),
            ],
        )?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        if row.get_i64(2) != 0
            || row.get_opt_string(0).is_none()
            || matches!(row.0.get(1),Some(SqlVal::Int(t)) if *t <= self.now as i64)
        {
            return Ok(None);
        }
        if let Some(SqlVal::Int(until)) = row.0.get(1) {
            self.valid_until
                .set(self.valid_until.get().min(*until as u64));
        }
        let entry: MemoryEntry = row.json(0).map_err(|e| e.to_string())?;
        if let Some(g) = &self.grant {
            if self.disclose
                && !g
                    .disclosure
                    .as_ref()
                    .is_some_and(|d| d.records.contains(&entry.receipt.reference))
            {
                return Ok(None);
            }
            if entry.scope != g.scope
                || (entry.producing_pass.as_deref() != self.run
                    && !g.readable.contains(&entry.receipt.reference))
            {
                return Ok(None);
            }
        }
        if !self.permits_entry(&entry)? {
            return Ok(None);
        }
        let Some(current) = self.witnesses(&entry, visits, depth)? else {
            return Ok(None);
        };
        if current != entry.witnesses {
            return Ok(None);
        }
        Ok(Some(entry))
    }

    fn permits_entry(&self, entry: &MemoryEntry) -> Result<bool, String> {
        let texts = match &entry.body {
            MemoryBody::Observation { text, .. } => vec![text.as_str()],
            MemoryBody::Claim {
                proposition,
                statement,
                ..
            } => vec![proposition.as_str(), statement.as_str()],
            MemoryBody::Withdraw { reason } => vec![reason.as_str()],
        };
        // The full wire value includes references, source IDs and witnesses.
        // Check raw free text too, since JSON escapes quotes and newlines.
        if !safe(&encode(entry)?, self.check)? {
            return Ok(false);
        }
        for text in texts {
            if !safe(text, self.check)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn witnesses(
        &self,
        entry: &MemoryEntry,
        visits: &mut usize,
        depth: usize,
    ) -> Result<Option<Vec<String>>, String> {
        let citation = &entry.receipt.reference;
        let refs: Vec<&str> = match &entry.body {
            MemoryBody::Observation {
                source: MemorySource::Firsthand,
                ..
            } => {
                let Some((name, rev)) = exact_reference(citation) else {
                    return Ok(None);
                };
                if rev > 1 {
                    let original = self.exact_query(format!("{name}#r1"));
                    return Ok(self
                        .read(&original, visits, depth + 1)?
                        .map(|e| e.witnesses));
                }
                // Only the host can identify an unaided witness. A second name,
                // paraphrase or operation from the same pass cannot corroborate it.
                let origin =
                    encode(&(self.host, self.project, &entry.actor, &entry.producing_pass))?;
                let witness = format!("testimony/{:x}", Sha256::digest(origin.as_bytes()));
                return Ok(Some(vec![witness]));
            }
            MemoryBody::Observation {
                source: MemorySource::Quote { request_id },
                ..
            } => {
                if self
                    .grant
                    .as_ref()
                    .is_some_and(|g| !g.quotes.contains(request_id))
                {
                    return Ok(None);
                }
                if self.disclose
                    && !self
                        .grant
                        .as_ref()
                        .and_then(|g| g.disclosure.as_ref())
                        .is_some_and(|d| d.quotes.contains(request_id))
                {
                    return Ok(None);
                }
                let page = scoped_quotes(
                    self.db,
                    self.host,
                    self.project,
                    "",
                    None,
                    QuoteScope::Request(request_id),
                    self.check,
                )?;
                let Some(q) = page.and_then(|p| p.items.into_iter().next()) else {
                    return Ok(None);
                };
                let s = q.selection;
                // The occurrence belongs to the source and byte range, independent of the number of saved quotations.
                return Ok(Some(vec![format!(
                    "post/{}#{}:{}-{}",
                    s.post_id, s.source_revision, s.start_utf8, s.end_utf8
                )]));
            }
            MemoryBody::Observation {
                source: MemorySource::Observation { reference },
                ..
            } => vec![reference],
            MemoryBody::Claim { evidence, .. } => {
                evidence.iter().map(|e| e.observation.as_str()).collect()
            }
            MemoryBody::Withdraw { .. } => {
                let Some((name, rev)) = exact_reference(citation) else {
                    return Ok(None);
                };
                if rev <= 1 {
                    return Ok(None);
                }
                let query = MemoryRead {
                    project: self.project.to_owned(),
                    reference: format!("{name}#r{}", rev - 1),
                    known_through: None,
                    purpose: None,
                    effective_at: None,
                };
                return Ok(self
                    .read(&query, visits, depth + 1)?
                    .map(|previous| previous.witnesses));
            }
        };
        let mut roots = BTreeSet::new();
        for reference in refs {
            if !reference.starts_with("observation/") || exact_reference(reference).is_none() {
                return Ok(None);
            }
            let query = MemoryRead {
                project: self.project.to_owned(),
                reference: reference.to_owned(),
                known_through: None,
                purpose: None,
                effective_at: None,
            };
            let Some(premise) = self.read(&query, visits, depth + 1)? else {
                return Ok(None);
            };
            if !matches!(premise.body, MemoryBody::Observation { .. }) {
                return Ok(None);
            }
            roots.extend(premise.witnesses);
        }
        Ok(Some(roots.into_iter().collect()))
    }
}

fn valid_body(write: &MemoryWrite) -> bool {
    let text = |s: &str| {
        !s.trim().is_empty()
            && s.len() <= 4096
            && !s
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    };
    valid_project(&write.project)
        && valid_key(&write.scope)
        && valid_key(&write.operation_id)
        && stable_reference(&write.reference)
        && write
            .reported_at
            .into_iter()
            .chain(write.effective_at)
            .all(|n| n <= i64::MAX as u64)
        && match &write.body {
            MemoryBody::Observation {
                text: statement, ..
            } => write.reference.starts_with("observation/") && text(statement),
            MemoryBody::Claim {
                proposition,
                statement,
                evidence,
            } => {
                write.reference.starts_with("claim/")
                    && valid_key(proposition)
                    && text(statement)
                    && (1..=8).contains(&evidence.len())
            }
            MemoryBody::Withdraw { reason } => write.expected_revision > 0 && text(reason),
        }
}

impl VaporStore {
    fn field_transaction<T>(
        &self,
        host: &str,
        unavailable: T,
        work: impl FnOnce(&SqliteConn) -> Result<T, String>,
    ) -> Result<T, String> {
        let locked = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if locked.clock.device_hex16() != crate::normalize_device_hex16(host) {
            return Ok(unavailable);
        }
        locked.conn.with_tx(|db| {
            if !crate::session_views::checked_epoch(db)? {
                return Ok(unavailable);
            }
            if db
                .query_cached(
                    "SELECT 1 FROM sqlite_schema WHERE name='field_memory_epoch_reset_v1'",
                    &[],
                )?
                .is_empty()
            {
                db.exec_batch(SCHEMA)?;
            }
            work(db)
        })
    }

    /// The person admits one active pass to a single named scope. A retry cannot
    /// widen, renew, reset spending on, or reinstate an already issued grant.
    pub fn grant_field_memory(
        &self,
        host: &str,
        grant: &MemoryGrant,
        clock: impl Fn() -> u64,
        check: &TextCheck<'_>,
    ) -> Result<bool, String> {
        if !valid_project(&grant.project)
            || !valid_key(&grant.scope)
            || !valid_key(&grant.run_id)
            || grant.max_writes > 32
            || grant.readable.len() + grant.quotes.len() > MAX_REFERENCES
            || grant.retain_until < grant.expires_at
            || grant.retain_until > i64::MAX as u64
            || grant.readable.iter().any(|r| exact_reference(r).is_none())
            || grant.disclosure.as_ref().is_some_and(|d| {
                d.purpose.trim().is_empty()
                    || d.purpose.len() > 256
                    || d.purpose.chars().any(char::is_control)
                    || d.expires_at > grant.expires_at
                    || d.records.len() + d.quotes.len() > MAX_REFERENCES
                    || d.records.iter().any(|r| exact_reference(r).is_none())
                    || d.quotes.iter().any(|q| !grant.quotes.contains(q))
            })
            || grant.quotes.iter().any(|id| {
                id.len() != 32
                    || !id
                        .bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            })
        {
            return Ok(false);
        }
        let policy = encode(grant)?;
        if !safe(&grant.project, check)? || !safe(&policy, check)? {
            return Ok(false);
        }
        if let Some(disclosure) = &grant.disclosure
            && !safe(&disclosure.purpose, check)?
        {
            return Ok(false);
        }
        self.field_transaction(host, false, |db| {
            let Some(mission) = active_mission(db, host, &grant.project, &grant.run_id)? else {
                return Ok(false);
            };
            if grant.expires_at <= clock() || !safe(&mission, check)? {
                return Ok(false);
            }
            let args = [
                host.into(),
                grant.project.as_str().into(),
                grant.run_id.as_str().into(),
                policy.into(),
                mission.as_str().into(),
            ];
            db.execute_cached(
                "INSERT INTO _field_memory_grants(host,project,run,policy,mission)
                 VALUES(?1,?2,?3,?4,?5) ON CONFLICT DO NOTHING",
                &args,
            )?;
            let applied = !db.query_cached(
                "SELECT 1 FROM _field_memory_grants WHERE host=?1 AND project=?2 AND run=?3 AND policy=?4 AND mission=?5",
                &args,
            )?.is_empty();
            if grant.expires_at <= clock() {
                return Err(EXPIRED.into());
            }
            Ok(applied)
        })
        .or_else(|error| if error == EXPIRED { Ok(false) } else { Err(error) })
    }

    pub fn revoke_field_memory(
        &self,
        host: &str,
        project: &str,
        run: &str,
    ) -> Result<bool, String> {
        self.field_transaction(host,false, |db| {
            let changed = db.execute_cached(
                "UPDATE _field_memory_grants SET policy=NULL WHERE host=?1 AND project=?2 AND run=?3 AND policy IS NOT NULL",
                &[host.into(), project.into(), run.into()])?;
            Ok(changed>0)
        })
    }

    pub fn read_field_memory(
        &self,
        host: &str,
        run: Option<&str>,
        query: &MemoryRead,
        clock: impl Fn() -> u64,
        check: &TextCheck<'_>,
    ) -> Result<Option<MemoryEntry>, String> {
        self.field_transaction(host, None, |db| {
            let now = clock();
            expire(db, now)?;
            let Some(reader) = Reader::for_disclosure(db, host, query, run, now, check)? else {
                return Ok(None);
            };
            let result = reader.read(query, &mut 0, 0)?;
            Ok(if clock() < reader.valid_until.get() {
                result
            } else {
                None
            })
        })
    }

    pub fn write_field_memory(
        &self,
        host: &str,
        run: Option<&str>,
        write: &MemoryWrite,
        clock: impl Fn() -> u64,
        check: &TextCheck<'_>,
    ) -> Result<MemoryWriteResult, String> {
        use MemoryWriteResult::Unavailable;
        if !valid_body(write) || !safe(&write.operation_id, check)? {
            return Ok(Unavailable);
        }
        self.field_transaction(host, Unavailable, |db| {
            let now = clock();
            expire(db, now)?;
            let Some(reader) = Reader::open(db, host, &write.project, run, now, check)? else {
                return Ok(Unavailable);
            };
            let result = reader.commit(write)?;
            if clock() >= reader.valid_until.get() {
                return Err(EXPIRED.into());
            }
            Ok(result)
        })
        .or_else(|e| {
            if e == EXPIRED {
                Ok(Unavailable)
            } else {
                Err(e)
            }
        })
    }
}

/// The tombstone retains the revision fence and operation digest. A stale
/// caller cannot recreate a purged revision by replaying its original write.
fn expire(db: &SqliteConn, now: u64) -> Result<(), String> {
    db.execute_cached("UPDATE _field_memory_revisions SET data=NULL WHERE seq IN
        (SELECT seq FROM _field_memory_revisions WHERE expires<=?1 AND data IS NOT NULL ORDER BY expires LIMIT 64)",&[now.min(i64::MAX as u64).into()])?;
    Ok(())
}
