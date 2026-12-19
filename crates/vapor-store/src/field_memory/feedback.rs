// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Locally enrolled Mission searches. No query, passage body or raw grant enters a receipt.
use super::*;
mod reports;
use reports::{coverage, seal_expired};
#[cfg(test)]
mod tests;
use ring::hmac;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use vapor_proto::field_evidence::{EvidenceOrder, EvidencePage, EvidenceSearch};
use vapor_proto::field_feedback::*;

const DAY: u64 = 86_400;
const MAX_PROJECTS: usize = 16;
const MAX_PASSES: usize = 512;
const MAX_LOOKUPS: usize = 4096;
const MAX_PASS_LOOKUPS: usize = 32;

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Revision {
    reference: String,
    sequence: u64,
}
type Pages = BTreeMap<usize, Vec<Revision>>;

pub(super) fn installed(db: &SqliteConn) -> Result<bool, String> {
    Ok(!db
        .query_cached(
            "SELECT 1 FROM sqlite_schema WHERE name='_field_feedback_policy'",
            &[],
        )?
        .is_empty())
}
fn expire_ranks(db: &SqliteConn, now: u64) -> Result<(), String> {
    db.execute_cached("UPDATE _field_feedback_lookup SET pages=NULL WHERE id IN
        (SELECT id FROM _field_feedback_lookup WHERE until_sec<=?1 AND pages IS NOT NULL ORDER BY until_sec LIMIT 32)",
        &[now.into()])?;
    Ok(())
}
fn count(db: &SqliteConn, sql: &str, args: &[SqlVal]) -> Result<usize, String> {
    Ok(db.query_cached(sql, args)?[0].get_u64(0) as usize)
}
fn mode(value: Mode) -> &'static str {
    match value {
        Mode::Intensive => "intensive",
        Mode::Standard => "standard",
        Mode::Off => "off",
    }
}

impl VaporStore {
    /// A person begins a bounded window. Disabling erases its mappings and allows a new window.
    pub fn enroll_field_feedback(
        &self,
        host: &str,
        enrollment: &Enrollment,
        clock: impl Fn() -> u64,
        check: &TextCheck<'_>,
    ) -> Result<bool, String> {
        self.field_transaction(host, false, |db| enroll(db, enrollment, &clock, check))
    }
}

fn opaque_key(seed: &[u8], domain: &str, subject: &str, operation: &str) -> Result<String, String> {
    Ok(crate::hex_encode(
        &digest(seed, encode(&(domain, subject, operation))?.as_bytes())[..16],
    ))
}
fn digest(seed: &[u8], data: &[u8]) -> Vec<u8> {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, seed), data)
        .as_ref()
        .to_vec()
}
pub(super) fn invalidate(db: &SqliteConn, project: &str, run: &str) -> Result<(), String> {
    db.execute_cached("UPDATE _field_feedback_pass SET phase='incomplete' WHERE project=?1 AND run=?2 AND phase!='incomplete'", &[project.into(),run.into()])?;
    Ok(())
}

pub(super) fn observe(
    reader: &Reader<'_>,
    q: &EvidenceSearch,
    page: &EvidencePage,
    deadline: u64,
    elapsed: u64,
) -> Result<(), String> {
    let Some(run) = reader.run else { return Ok(()) };
    let db = reader.db;
    let scope: [SqlVal; 2] = [reader.project.into(), run.into()];
    let policy = db.query_cached(
        // A failed observer cannot offer or export a sample. Stop collecting its rank maps too.
        "SELECT seed,until_sec FROM _field_feedback_policy WHERE project=?1 AND until_sec>?2 AND observer_failed=0",
        &[scope[0].clone(), reader.now.into()],
    )?;
    let Some(policy) = policy.first() else {
        return Ok(());
    };
    expire_ranks(db, reader.now)?;
    let seed = policy.get_blob(0);
    let pass = db.query_cached(
        "SELECT pass_id,phase FROM _field_feedback_pass WHERE project=?1 AND run=?2",
        &scope,
    )?;
    let (pass_id, phase) = if let Some(p) = pass.first() {
        (p.get_string(0), p.get_string(1))
    } else {
        if count(db, "SELECT count(*) FROM _field_feedback_pass", &[])? >= MAX_PASSES {
            db.execute_cached("UPDATE _field_feedback_policy SET capacity_excluded=1 WHERE project=?1 AND capacity_excluded=0",&scope[..1])?;
            return Ok(());
        }
        let pass_id = opaque_key(&seed, "pass.v2", reader.project, run)?;
        db.execute_cached(
            "INSERT INTO _field_feedback_pass(project,run,pass_id) VALUES(?1,?2,?3)",
            &[scope[0].clone(), scope[1].clone(), pass_id.as_str().into()],
        )?;
        (pass_id, String::from("open"))
    };
    let op = q.lookup_id.as_deref();
    let allowed = match op {
        Some(id) => safe(id, reader.check)?,
        None => false,
    };
    let Some(op) = op.filter(|_| allowed) else {
        // No operation ID means retries and new identical requests cannot be distinguished.
        db.execute_cached("UPDATE _field_feedback_pass SET observed_unkeyed=1 WHERE project=?1 AND run=?2 AND observed_unkeyed=0",&scope)?;
        invalidate(db, reader.project, run)?;
        return Ok(());
    };
    let profile = if q.order == EvidenceOrder::Pins {
        "pins.v1"
    } else {
        "literal-relevance.v1"
    };
    let identity = encode(&(
        &q.project,
        &q.pins,
        &q.text,
        &q.order,
        &q.links_to,
        &q.purpose,
        q.known_through,
        q.effective_at,
    ))?;
    let query_hash = digest(&seed, identity.as_bytes());
    let grant_hash = digest(&seed, encode(&reader.grant)?.as_bytes());
    let rows: Vec<_> = page
        .rows
        .iter()
        .map(|r| Revision {
            reference: r.receipt.reference.clone(),
            sequence: r.receipt.sequence,
        })
        .collect();
    let keys = [pass_id.as_str().into(), op.into()];
    let old=db.query_cached("SELECT id,fingerprint,policy_hash,pages,until_sec FROM _field_feedback_lookup WHERE pass_id=?1 AND operation=?2",&keys)?;
    let until = deadline
        .min(policy.get_u64(1))
        .min(reader.now.saturating_add(DAY));
    if let Some(old) = old.first() {
        if old.get_opt_string(3).is_none() || old.get_u64(4) <= reader.now {
            // Without the prior pages we cannot tell a retry from a change to the sample.
            return invalidate(db, reader.project, run);
        }
        let id = old.get_string(0);
        let mut pages: Pages = old.json(3).map_err(|_| "Invalid local Field rank map")?;
        let changed = old.get_blob(1) != query_hash
            || old.get_blob(2) != grant_hash
            || pages.get(&q.offset).is_some_and(|prior| *prior != rows);
        if changed {
            db.execute_cached(
                "UPDATE _field_feedback_lookup SET ambiguous=1 WHERE id=?1 AND ambiguous=0",
                &[id.into()],
            )?;
            invalidate(db, reader.project, run)?;
        } else if let std::collections::btree_map::Entry::Vacant(slot) = pages.entry(q.offset) {
            if phase == "offered" {
                invalidate(db, reader.project, run)?
            }
            slot.insert(rows);
            db.execute_cached("UPDATE _field_feedback_lookup SET pages=?1,until_sec=min(until_sec,?2),elapsed_ms=elapsed_ms+?3, result_count=?5 WHERE id=?4",
                &[encode(&pages)?.into(),until.into(),elapsed.into(),id.into(),(pages.values().map(Vec::len).sum::<usize>() as u64).into()])?;
        }
    } else {
        if phase == "offered" {
            invalidate(db, reader.project, run)?
        }
        if count(
            db,
            "SELECT count(*) FROM _field_feedback_lookup WHERE pass_id=?1",
            &keys[..1],
        )? >= MAX_PASS_LOOKUPS
            || count(db, "SELECT count(*) FROM _field_feedback_lookup", &[])? >= MAX_LOOKUPS
        {
            invalidate(db, reader.project, run)?;
            db.execute_cached("UPDATE _field_feedback_policy SET capacity_excluded=1 WHERE project=?1 AND capacity_excluded=0",&scope[..1])?;
            return Ok(());
        }
        let result_count = rows.len() as u64;
        let receipt = opaque_key(&seed, "lookup.v2", &pass_id, op)?;
        db.execute_cached("INSERT INTO _field_feedback_lookup(id,pass_id,operation,fingerprint,policy_hash,profile,pages,elapsed_ms,until_sec,result_count) VALUES(?10,?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            &[keys[0].clone(),keys[1].clone(),query_hash.into(),grant_hash.into(),profile.into(),encode(&Pages::from([(q.offset,rows)]))?.into(),elapsed.into(),until.into(),result_count.into(),receipt.into()])?;
    }
    Ok(())
}

// Same binary preimage as the published offline v2 lookup sampler.
fn sample_seed(secret: &[u8]) -> [u8; 16] {
    digest(secret, b"vapor.field.grade.public-seed.v2")[..16]
        .try_into()
        .unwrap()
}
fn priority(seed: &[u8], domain: &[u8], id: &str) -> Result<[u8; 32], String> {
    let mut h = Sha256::new();
    h.update(domain);
    h.update([0]);
    h.update(seed);
    h.update(crate::hex_decode(id)?);
    Ok(h.finalize().into())
}

struct Candidate {
    id: String,
    operation: String,
    count: usize,
    eligible: u8,
    order: EvidenceOrder,
    until: u64,
}
fn candidate(
    db: &SqliteConn,
    reader: &Reader<'_>,
    seed: &[u8],
    pass_id: &str,
    until: u64,
    clock: &impl Fn() -> u64,
) -> Result<Option<Candidate>, String> {
    let rows=db.query_cached("SELECT id,operation,pages,until_sec,ambiguous,policy_hash,profile FROM _field_feedback_lookup WHERE pass_id=?1 ORDER BY id LIMIT 33",&[pass_id.into()])?;
    if rows.is_empty() || rows.len() > MAX_PASS_LOOKUPS {
        return Ok(None);
    }
    // Select once before checking access. Never substitute a readable lookup for a
    // refused one. Equal priorities preserve the database's lookup-id order.
    let public_seed = sample_seed(seed);
    let mut selected = None;
    for row in &rows {
        let key = priority(
            &public_seed,
            b"vapor.field.grade.lookup.v2",
            &row.get_string(0),
        )?;
        if selected.is_none_or(|(best, _)| key < best) {
            selected = Some((key, row));
        }
    }
    let Some((_, r)) = selected else {
        return Ok(None);
    };
    if !safe(&r.get_string(0), reader.check)? || !safe(&r.get_string(1), reader.check)? {
        return Ok(None);
    }
    if r.get_i64(4) != 0 || r.get_blob(5) != digest(seed, encode(&reader.grant)?.as_bytes()) {
        return Ok(None);
    }
    if r.get_opt_string(2).is_none() || r.get_u64(3) <= clock() {
        return Ok(None);
    }
    let pages: Pages = r.json(2).map_err(|_| "Invalid local Field rank map")?;
    let Some(disclosure) = reader.grant.as_ref().and_then(|g| g.disclosure.as_ref()) else {
        return Ok(None);
    };
    let mut seen = BTreeSet::new();
    for (index, (offset, rows)) in pages.into_iter().enumerate() {
        if offset != index * 2 || rows.len() > 2 {
            return Ok(None);
        }
        for pin in rows {
            let input = MemoryRead {
                project: reader.project.to_owned(),
                reference: pin.reference.clone(),
                purpose: Some(disclosure.purpose.clone()),
                effective_at: None,
                known_through: None,
            };
            if !seen.insert(pin.reference)
                || reader
                    .read(&input, &mut 0, 0)?
                    .is_none_or(|v| v.receipt.sequence != pin.sequence)
            {
                return Ok(None);
            }
        }
    }
    let until = until.min(reader.valid_until.get()).min(r.get_u64(3));
    if clock() >= until {
        return Ok(None);
    }
    Ok(Some(Candidate {
        id: r.get_string(0),
        operation: r.get_string(1),
        count: seen.len(),
        eligible: rows.len() as u8,
        order: if r.get_string(6) == "pins.v1" {
            EvidenceOrder::Pins
        } else {
            EvidenceOrder::Relevance
        },
        until,
    }))
}

impl VaporStore {
    /// The first offer freezes the pass's lookup set. New searches continue to work,
    /// but a changed set withdraws its invitation instead of prompting twice.
    pub fn field_feedback_after_use(
        &self,
        host: &str,
        run: &str,
        project: &str,
        answer: Option<&Answer>,
        clock: impl Fn() -> u64,
        check: &TextCheck<'_>,
    ) -> Result<Option<Offer>, String> {
        self.field_transaction(host, None, |db| {
            after_use(db, host, run, project, answer, &clock, check)
        })
        .or_else(|e| if e == EXPIRED { Ok(None) } else { Err(e) })
    }
}

impl VaporStore {
    pub fn field_feedback_coverage(
        &self,
        host: &str,
        project: &str,
        clock: impl Fn() -> u64,
        check: &TextCheck<'_>,
    ) -> Result<Option<Coverage>, String> {
        self.field_transaction(host, None, |db| coverage(db, project, &clock, check))
    }
}

fn enroll(
    db: &SqliteConn,
    enrollment: &Enrollment,
    clock: &impl Fn() -> u64,
    check: &TextCheck,
) -> Result<bool, String> {
    let now = clock();
    if !valid_project(&enrollment.project) {
        return Ok(false);
    }
    let args = [enrollment.project.as_str().into()];
    if enrollment.mode == Mode::Off {
        if enrollment.until.is_some() {
            return Ok(false);
        }
        if installed(db)? {
            db.execute_cached("DELETE FROM _field_feedback_final WHERE project=?1", &args)?;
            db.execute_cached("DELETE FROM _field_feedback_policy WHERE project=?1", &args)?;
        }
        return Ok(true);
    }
    if !safe(&enrollment.project, check)? {
        return Ok(false);
    }
    let Some(until) = enrollment
        .until
        .filter(|t| *t > now && *t <= now.saturating_add(14 * DAY) && *t <= i64::MAX as u64)
    else {
        return Ok(false);
    };
    db.exec_batch(&crate::schema::optional()?.feedback)?;
    seal_expired(db, now)?;
    if count(
        db,
        "SELECT count(*) FROM _field_feedback_final WHERE project=?1",
        &args,
    )? != 0
    {
        return Ok(false);
    }
    let old = db.query_cached(
        "SELECT mode,until_sec FROM _field_feedback_policy WHERE project=?1",
        &args,
    )?;
    if let Some(row) = old.first() {
        if row.get_string(0) == mode(enrollment.mode) && row.get_u64(1) == until {
            return Ok(true);
        }
        // Starting a different window requires an explicit erase/off.
        return Ok(false);
    }
    if count(
        db,
        "SELECT (SELECT COUNT(*) FROM _field_feedback_policy)+(SELECT COUNT(*) FROM _field_feedback_final)",
        &[],
    )? >= MAX_PROJECTS
    {
        return Ok(false);
    }
    db.execute_cached("INSERT INTO _field_feedback_policy(project,mode,until_sec,seed) VALUES(?1,?2,?3,randomblob(16))",
                &[enrollment.project.as_str().into(),mode(enrollment.mode).into(),until.into()])?;
    Ok(true)
}

fn standard_invitation(
    db: &SqliteConn,
    seed: &[u8],
    pass_id: &str,
    day: u64,
) -> Result<&'static str, String> {
    let bytes = priority(seed, b"vapor.field.grade.pass.v2", pass_id)?;
    let value = u64::from_be_bytes(bytes[..8].try_into().unwrap());
    if value >= u64::MAX / 100 {
        return Ok("unsampled");
    }
    let day_taken = count(
        db,
        "SELECT COUNT(*) FROM _field_feedback_day WHERE utc_day>=?1",
        &[day.into()],
    )? > 0;
    Ok(if day_taken { "cap_excluded" } else { "offered" })
}

fn after_use(
    db: &SqliteConn,
    host: &str,
    run: &str,
    project: &str,
    answer: Option<&Answer>,
    clock: &impl Fn() -> u64,
    check: &TextCheck,
) -> Result<Option<Offer>, String> {
    if !installed(db)?
        || answer
            .is_some_and(|a| a.project != project || !opaque(&a.receipt_id) || !a.response.valid())
    {
        return Ok(None);
    }
    let now = clock();
    expire_ranks(db, now)?;
    let scope: [SqlVal; 2] = [project.into(), run.into()];
    let setup=db.query_cached("SELECT p.seed,p.mode,p.until_sec,t.pass_id,t.phase,t.offered,t.response FROM _field_feedback_policy p JOIN _field_feedback_pass t ON t.project=p.project WHERE t.project=?1 AND t.run=?2 AND p.until_sec>?3 AND p.observer_failed=0", &[scope[0].clone(),scope[1].clone(),now.into()])?;
    let Some(s) = setup.first() else {
        return Ok(None);
    };
    let seed = s.get_blob(0);
    let mut reader = match Reader::open(db, host, project, Some(run), now, check)? {
        Some(r) => r,
        None => return Ok(None),
    };
    let Some(disclosure) = reader
        .grant
        .as_ref()
        .and_then(|g| g.disclosure.as_ref())
        .filter(|d| d.expires_at > now)
    else {
        return Ok(None);
    };
    reader.disclose = true;
    reader
        .valid_until
        .set(reader.valid_until.get().min(disclosure.expires_at));
    let none = || {
        if answer.is_none() {
            Some(Offer { invitation: None })
        } else {
            None
        }
    };
    let phase = s.get_string(4);
    if !matches!(phase.as_str(), "open" | "offered") || (answer.is_some() && phase != "offered") {
        return Ok(none());
    }
    let pass_id = s.get_string(3);
    let Some(chosen) = candidate(db, &reader, &seed, &pass_id, s.get_u64(2), clock)? else {
        return Ok(none());
    };
    if phase == "open" {
        if s.get_string(1) == "standard" {
            let day = now / DAY;
            let state = standard_invitation(db, &sample_seed(&seed), &pass_id, day)?;
            if state != "offered" {
                db.execute_cached(
                    "UPDATE _field_feedback_pass SET phase=?3 WHERE project=?1 AND run=?2",
                    &[scope[0].clone(), scope[1].clone(), state.into()],
                )?;
                return Ok(none());
            }
            db.execute_cached(
                "INSERT OR REPLACE INTO _field_feedback_day VALUES(1,?1)",
                &[day.into()],
            )?;
        }
        db.execute_cached("UPDATE _field_feedback_pass SET phase='offered',offered=?3 WHERE project=?1 AND run=?2",&[scope[0].clone(),scope[1].clone(),chosen.id.as_str().into()])?;
    } else if s.get_opt_string(5).as_deref() != Some(&chosen.id) {
        return Ok(None);
    }
    if let Some(a) = answer {
        if a.receipt_id != chosen.id
            || matches!(a.response,Judgment::Grade{rank:Some(r),..} if usize::from(r)>chosen.count)
        {
            return Ok(None);
        }
        let supplied = encode(&a.response)?;
        if let Some(stored) = s.get_opt_string(6) {
            if stored != supplied {
                return Ok(None);
            }
        } else {
            db.execute_cached("UPDATE _field_feedback_pass SET response=?3 WHERE project=?1 AND run=?2 AND response IS NULL",&[scope[0].clone(),scope[1].clone(),supplied.into()])?;
        }
    } else if s.get_opt_string(6).is_some() {
        return Ok(none());
    }
    if clock() >= chosen.until {
        return Err(EXPIRED.into());
    }
    Ok(Some(Offer {
        invitation: Some(Invitation {
            receipt_id: chosen.id,
            lookup_id: chosen.operation,
            result_count: chosen.count,
            eligible_in_pass: chosen.eligible,
            order: chosen.order,
            enrollment: if s.get_string(1) == "standard" {
                Mode::Standard
            } else {
                Mode::Intensive
            },
            expires_at: chosen.until,
        }),
    }))
}
