// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A helper receives no write capability. The local person can later accept
//! only the exact proposal persisted under the request and definition revision.
use super::*;
use crate::mission_effects::digest::{CapacityQuote, charged_since};
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use vapor_proto::missions::edit::{
    Action, Change, MAX_MICROFUEL, MAX_PROMPT_BYTES, Outcome, Reply, Request, Schedule,
    TIMEOUT_SECS,
};

const REVIEW_SECONDS: u64 = 600;

fn setup(db: &SqliteConn) -> Result<(), String> {
    db.exec_batch(include_str!("../digest_calls.sql"))?;
    db.exec_batch("CREATE TABLE IF NOT EXISTS mission_edit_calls (
        request TEXT PRIMARY KEY, input_hash TEXT NOT NULL, host TEXT NOT NULL,
        mission TEXT NOT NULL, revision INTEGER NOT NULL, proposal TEXT UNIQUE,
        started INTEGER NOT NULL, model TEXT NOT NULL, overhead INTEGER, basis TEXT, finished INTEGER,
        state TEXT NOT NULL, result TEXT);
        CREATE INDEX IF NOT EXISTS mission_edit_meter ON mission_edit_calls(host,started);
        CREATE INDEX IF NOT EXISTS mission_edit_review ON mission_edit_calls(host,mission,state);")
}

pub(crate) fn overhead(db: &SqliteConn, host: &str, since: u64) -> Result<u64, String> {
    if db
        .query_cached(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='mission_edit_calls'",
            &[],
        )?
        .is_empty()
    {
        return Ok(0);
    }
    let rows = db.query_cached(
        "SELECT coalesce(sum(coalesce(overhead,?3)),0) FROM mission_edit_calls
        WHERE host=?1 AND (finished>=?2 OR (finished IS NULL AND started>=?4))",
        &[
            host.into(),
            since.into(),
            MAX_MICROFUEL.into(),
            since.saturating_sub(TIMEOUT_SECS).into(),
        ],
    )?;
    Ok(rows[0].get_u64(0))
}

fn identity(r: &Request) -> Result<String, String> {
    Ok(crate::hex_encode(&Sha256::digest(encode(r)?.as_bytes())))
}

fn current(db: &SqliteConn, r: &Request, now: u64) -> Result<Option<Mission>, String> {
    Ok(get(db, &r.host, &r.id, now)?
        .map(|l| l.mission)
        .filter(|m| {
            r.matches(m)
                && validate_brief(&m.brief).is_ok()
                && m.brief.instructions.len() <= MAX_PROMPT_BYTES
                && Schedule::for_mission(m)
                    .is_some_and(|s| s.next_at_secs.is_none_or(|at| at > now))
        }))
}

pub enum Admission {
    Answer(Reply),
    Preview(Box<Mission>),
}

/// Only the caller that acquired the durable reservation can settle it.
pub struct Reservation {
    request: Request,
    ticket: String,
}

pub struct Measurement {
    pub microfuel: u64,
    pub basis: String,
}

// spec[impl mission.edit.chat]
impl VaporStore {
    /// Read the reviewed definition or answer an exact replay. The caller
    /// must authenticate the local person on every invocation, including retries.
    pub fn mission_edit(&self, r: &Request, now: u64) -> Result<Admission, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        validate_mission_id(&r.id)?;
        validate_id(&r.host)?;
        validate_time(now)?;
        if !r.valid() || guard.clock.device_hex16() != crate::normalize_device_hex16(&r.host) {
            return Err("Invalid Mission edit".into());
        }
        guard.conn.with_tx(|db| admit(db, r, now))
    }

    /// Reserve once, before exposing text to the selected medium-tier helper.
    pub fn reserve_mission_edit(
        &self,
        request: Request,
        model: &str,
        quote: CapacityQuote,
        now: u64,
    ) -> Result<Option<Reservation>, String> {
        if !request.valid() || !matches!(request.action, Action::Preview { .. }) {
            return Ok(None);
        }
        let mut random = [0u8; 16];
        SystemRandom::new()
            .fill(&mut random)
            .map_err(|_| "Cannot issue proposal")?;
        let ticket = crate::hex_encode(&random);
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clock.device_hex16() != crate::normalize_device_hex16(&request.host) {
            return Ok(None);
        }
        guard
            .conn
            .with_tx(|db| reserve(db, request, ticket, model, quote, now))
    }

    pub fn finish_mission_edit(
        &self,
        reservation: Reservation,
        usage: Option<Measurement>,
        changes: Vec<Change>,
        now: u64,
    ) -> Result<Reply, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Reservation { request: r, ticket } = reservation;
        guard
            .conn
            .with_tx(|db| settle(db, r, ticket, usage, changes, now))
    }
}

fn admit(db: &SqliteConn, r: &Request, now: u64) -> Result<Admission, String> {
    setup(db)?;
    let stale = || Admission::Answer(r.reply(Outcome::Stale, 0));
    let row = db
        .query_cached(
            "SELECT input_hash,host,mission,revision,proposal,finished,state,result
                FROM mission_edit_calls WHERE request=?1",
            &[r.request_id.as_str().into()],
        )?
        .pop();
    let Some(row) = row else {
        return Ok(match (&r.action, current(db, r, now)?) {
            (Action::Preview { .. }, Some(m)) => Admission::Preview(Box::new(m)),
            _ => stale(),
        });
    };
    if row.text(1) != r.host || row.text(2) != r.id || row.get_u64(3) != r.revision {
        return Ok(stale());
    }
    let apply = match &r.action {
        Action::Preview { .. } if row.text(0) == identity(r)? => false,
        Action::Apply { proposal_id } if row.text(4) == proposal_id.as_str() => true,
        _ => return Ok(stale()),
    };
    if row.text(6) == "sent" {
        return Ok(Admission::Answer(r.reply(Outcome::Unsure, 0)));
    }
    let Some(raw) = row.get_opt_string(7) else {
        return Ok(stale());
    };
    let saved: Reply = decode(&raw)?;
    if row.text(6) == "applied" {
        return Ok(if apply && saved.valid_for(r) {
            Admission::Answer(saved)
        } else {
            stale()
        });
    }
    if row.text(6) != "ready" {
        return Ok(if !apply && saved.valid_for(r) {
            Admission::Answer(saved)
        } else {
            stale()
        });
    }
    let changed = || Admission::Answer(r.reply(Outcome::Stale, saved.microfuel));
    if row.get_u64(5).saturating_add(REVIEW_SECONDS) <= now {
        return Ok(changed());
    }
    let Some(m) = current(db, r, now)? else {
        return Ok(changed());
    };
    if !matches!(&saved.outcome,Outcome::Proposal{proposal_id,..} if proposal_id==row.text(4))
        || saved.request_id != r.request_id
    {
        return Ok(changed());
    }
    let Some(brief) = saved.reviewed_brief(&m) else {
        return Ok(changed());
    };
    if !apply {
        return Ok(if saved.valid_for(r) {
            Admission::Answer(saved)
        } else {
            changed()
        });
    }
    // The existing command path validates the definition, records one
    // change and advances its version inside this same transaction.
    let cmd = MissionCommand {
        host: r.host.clone(),
        mission_id: r.id.clone(),
        expected_revision: r.revision,
        request_id: format!("edit-{}", row.text(4)),
        action: MissionAction::Edit { brief },
    };
    let updated = apply_command(db, &r.host, &cmd, encode(&cmd)?, now)?;
    let reply = r.reply(
        Outcome::Applied {
            new_revision: updated.revision,
        },
        saved.microfuel,
    );
    if !reply.valid_for(r)
        || updated.status != m.status
        || updated.active_run_id.is_some()
        || updated.pending_wake
    {
        return Err("Mission changed while confirming".into());
    }
    db.execute_cached(
        "UPDATE mission_edit_calls SET state='applied',result=?1 WHERE request=?2",
        &[
            encode(&reply)?.as_str().into(),
            r.request_id.as_str().into(),
        ],
    )?;
    Ok(Admission::Answer(reply))
}

fn reserve(
    db: &SqliteConn,
    request: Request,
    ticket: String,
    model: &str,
    quote: CapacityQuote,
    now: u64,
) -> Result<Option<Reservation>, String> {
    let r = &request;
    if current(db, r, now)?.is_none()
        || quote.observed_at > now
        || now.saturating_sub(quote.observed_at) > 300
        || charged_since(db, &r.host, quote.observed_at)? != quote.charged_since
        || !db
            .query_cached(
                "SELECT 1 FROM mission_digest_calls
                     WHERE host=?1 AND amount IS NULL AND begun>=?2 LIMIT 1",
                &[
                    r.host.as_str().into(),
                    quote.observed_at.saturating_sub(120).into(),
                ],
            )?
            .is_empty()
        || !db
            .query_cached(
                "SELECT 1 FROM mission_edit_calls WHERE request=?1
                    OR (host=?2 AND mission=?3 AND state='sent' AND started>=?4) LIMIT 1",
                &[
                    r.request_id.as_str().into(),
                    r.host.as_str().into(),
                    r.id.as_str().into(),
                    now.saturating_sub(TIMEOUT_SECS).into(),
                ],
            )?
            .is_empty()
    {
        return Ok(None);
    }
    // Drop obsolete proposal text but retain the metering and request identities.
    db.execute_cached(
        "UPDATE mission_edit_calls SET state='retired',result=NULL
                WHERE host=?1 AND mission=?2 AND state IN ('ready','sent')",
        &[r.host.as_str().into(), r.id.as_str().into()],
    )?;
    db.execute_cached(
        "INSERT INTO mission_edit_calls(request,input_hash,host,mission,revision,
                    proposal,started,model,state)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'sent')",
        &[
            r.request_id.as_str().into(),
            identity(r)?.as_str().into(),
            r.host.as_str().into(),
            r.id.as_str().into(),
            r.revision.into(),
            ticket.as_str().into(),
            now.into(),
            model.into(),
        ],
    )?;
    Ok(Some(Reservation { request, ticket }))
}

fn settle(
    db: &SqliteConn,
    r: Request,
    ticket: String,
    usage: Option<Measurement>,
    changes: Vec<Change>,
    now: u64,
) -> Result<Reply, String> {
    let lookup = db
        .query_cached(
            "SELECT state,started FROM mission_edit_calls
              WHERE request=?1 AND proposal=?2",
            &[r.request_id.as_str().into(), ticket.as_str().into()],
        )?
        .pop()
        .ok_or("Missing helper reservation")?;
    let measured = usage.filter(|u| {
        !u.basis.is_empty()
            && u.basis.len() <= 128
            && u.microfuel > 0
            && u.microfuel <= i64::MAX as u64
    });
    let amount = measured.as_ref().map_or(0, |u| u.microfuel);
    let mut reply = r.reply(Outcome::Unsure, amount);
    if lookup.text(0) != "sent" || now > lookup.get_u64(1).saturating_add(TIMEOUT_SECS) {
        reply.outcome = Outcome::Stale;
    } else if (1..=MAX_MICROFUEL).contains(&amount) {
        if let Some(m) = current(db, &r, now)? {
            let proposal = r.reply(
                Outcome::Proposal {
                    proposal_id: ticket,
                    status: m.status,
                    schedule: Schedule::for_mission(&m).ok_or("Unsupported schedule")?,
                    changes,
                },
                amount,
            );
            if proposal.valid_for(&r)
                && proposal
                    .reviewed_brief(&m)
                    .is_some_and(|brief| validate_brief(&brief).is_ok())
            {
                reply = proposal;
            }
        } else {
            reply.outcome = Outcome::Stale;
        }
    }
    let state = if matches!(reply.outcome, Outcome::Proposal { .. }) {
        "ready"
    } else {
        "refused"
    };
    db.execute_cached(
        "UPDATE mission_edit_calls SET state=?1,result=?2,finished=?3,
                overhead=?4,basis=?5 WHERE request=?6",
        &[
            state.into(),
            encode(&reply)?.as_str().into(),
            now.into(),
            measured
                .as_ref()
                .map_or(SqlVal::Null, |u| u.microfuel.into()),
            measured
                .as_ref()
                .map_or(SqlVal::Null, |u| u.basis.as_str().into()),
            r.request_id.as_str().into(),
        ],
    )?;
    Ok(reply)
}
