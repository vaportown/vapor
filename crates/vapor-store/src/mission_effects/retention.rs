// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{SqliteConn, VaporStore};
use std::time::{Duration, Instant};

const DAY: u64 = 86400;
const MAX_ROWS: usize = 500;
const MAX_BYTES: u64 = 256 * 1024 * 1024;

/// Keep unknowns and their originating steps, regardless of age. Design 29 also
/// keeps membership history as long as its session record lives. No journal
/// sweep deletes a session, stay, child, once claim or actor.
const OLD_STEPS: &str =
    "SELECT s.mission,s.claim,s.step FROM mission_steps s JOIN mission_actors a ON a.id=s.mission
     WHERE ((a.status='ended' AND a.ended_at IS NOT NULL AND
         (?2=1 OR a.ended_at < ?1 - CASE a.kept WHEN 1 THEN 365 ELSE 30 END*86400))
         OR (a.status!='ended' AND (?2=1 OR s.at < ?1-90*86400) AND (s.claim,s.step) <= (
             SELECT b.claim,b.step FROM mission_steps b WHERE b.mission=s.mission
             ORDER BY b.claim DESC,b.step DESC LIMIT 1 OFFSET (CASE ?2 WHEN 1 THEN 1000 ELSE 10000 END))))
         AND NOT EXISTS(SELECT 1 FROM mission_effects e WHERE e.mission=s.mission
                 AND e.claim=s.claim AND e.step=s.step AND e.state IN ('unknown','started','planned'))
     ORDER BY (a.status!='ended'),a.kept,s.at LIMIT 250";

impl VaporStore {
    pub fn prune_mission_journal_until(
        &self,
        at: u64,
        stop: &dyn Fn() -> bool,
    ) -> Result<u64, String> {
        if !self.mission_effects_enabled() {
            return Ok(0);
        }
        self.prune_to_journal_limit(at, MAX_BYTES, stop)
    }

    pub(super) fn prune_to_journal_limit(
        &self,
        at: u64,
        limit: u64,
        stop: &dyn Fn() -> bool,
    ) -> Result<u64, String> {
        if stop() {
            return Ok(0);
        }
        let (mut excess, mean) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let db = &inner.conn;
            let pages = db.query("PRAGMA page_count", &[])?[0].get_u64(0);
            let page_bytes = db.query("PRAGMA page_size", &[])?[0].get_u64(0);
            if pages.saturating_mul(page_bytes) > limit {
                let (bytes, mean) = estimate(db)?;
                if bytes > limit {
                    let host = inner
                        .mission_shadow_host
                        .as_deref()
                        .ok_or("journal host missing")?;
                    db.with_tx(|conn| report_pressure(conn, host, at))?;
                }
                (bytes.saturating_sub(limit), mean)
            } else {
                (0, 0)
            }
        };
        let mut total = 0;
        while !stop() {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let before = free_pages(&inner.conn)?;
            let changed = inner
                .conn
                .with_tx(|conn| prune_batch(conn, at, excess > 0))?
                as u64;
            excess = excess.saturating_sub(changed.saturating_mul(mean));
            let freed = free_pages(&inner.conn)?.saturating_sub(before);
            if freed != 0 && inner.conn.query("PRAGMA auto_vacuum", &[])?[0].get_u64(0) == 2 {
                inner
                    .conn
                    .exec_batch(&format!("PRAGMA incremental_vacuum({freed})"))?;
            }
            total += changed;
            if changed == 0 {
                break;
            }
        }
        Ok(total)
    }
}

/// Counts and a bounded sample work on the bundled SQLite and on systems without dbstat.
fn estimate(conn: &SqliteConn) -> Result<(u64, u64), String> {
    let mut bytes = 0u64;
    let mut rows = 0u64;
    for (table, fields) in [
        (
            "mission_steps",
            "mission,entry_kind,entry_key,definition,rules,state_patch,note,program_io",
        ),
        (
            "mission_step_aborts",
            "mission,entry_kind,entry_key,definition,rules,state_patch,note,program_io,reason",
        ),
        (
            "mission_effects",
            "mission,key,command,args,args_digest,grant_id,source,issuer,subject,result,reason",
        ),
        (
            "mission_mailbox",
            "mission,lane,key,kind,source,issuer,subject,body,state",
        ),
        (
            "mission_requests",
            "mission,issuer,request_id,command,args_digest,first_answer",
        ),
        ("mission_once", "mission,key,first_effect"),
        ("mission_timers", "owner,kind,key,body"),
        ("mission_budget_entries", "owner,budget_id,effect,movement"),
    ] {
        let lengths = fields
            .split(',')
            .map(|field| format!("coalesce(length(CAST({field} AS BLOB)),0)"))
            .collect::<Vec<_>>()
            .join("+");
        let q = format!(
            "SELECT (SELECT count(*) FROM {table}), CAST(coalesce(avg(size),0) AS INTEGER)
             FROM (SELECT 48+{lengths} AS size FROM {table} ORDER BY rowid DESC LIMIT 64)"
        );
        let sample = conn.query_cached(&q, &[])?;
        let count = sample[0].get_u64(0);
        bytes = bytes.saturating_add(count.saturating_mul(sample[0].get_u64(1)));
        rows = rows.saturating_add(count);
    }
    Ok((bytes, bytes.checked_div(rows).unwrap_or(0)))
}

fn report_pressure(conn: &SqliteConn, host: &str, at: u64) -> Result<(), String> {
    let content=serde_json::from_value(serde_json::json!({"kind":"problem","origin":{"how":"detected","signal":"mission_journal"},
       "urgency":"passive","title":"Older mission history is being trimmed to the journal size limit"})).map_err(|e|e.to_string())?;
    let write = crate::notifications::Write {
        host,
        writer: "kernel",
        request_id: None,
        trust: vapor_events::Trust::Internal,
        now: vapor_events::Timestamp::from_secs(at),
    };
    crate::notifications::open_in(
        conn,
        &write,
        &crate::notifications::fresh_id()?,
        "mission/journal/size",
        content,
    )?;
    Ok(())
}

fn free_pages(conn: &SqliteConn) -> Result<u64, String> {
    Ok(conn.query("PRAGMA freelist_count", &[])?[0].get_u64(0))
}

fn prune_batch(conn: &SqliteConn, at: u64, pressure: bool) -> Result<usize, String> {
    let started = Instant::now();
    let old_mailbox = at.saturating_sub(7 * DAY);
    let old_request = at.saturating_sub(30 * DAY);
    let mut changed = conn.execute_cached(
        "DELETE FROM mission_mailbox WHERE seq IN (SELECT seq FROM mission_mailbox
         WHERE state IN ('done','dropped') AND last_at<?1 ORDER BY last_at LIMIT 250)",
        &[old_mailbox.into()],
    )?;
    if started.elapsed() >= Duration::from_millis(2) && changed != 0 {
        return Ok(changed);
    }
    changed += conn.execute_cached(
        "DELETE FROM mission_requests WHERE rowid IN (SELECT r.rowid FROM mission_requests r
         LEFT JOIN mission_actors a ON a.id=CASE WHEN r.mission='root' THEN json_extract(r.first_answer,'$.mission') ELSE r.mission END
         WHERE r.at<?1 AND (a.id IS NULL OR a.status='ended') ORDER BY r.at LIMIT ?2)",
        &[
            old_request.into(),
            ((MAX_ROWS - changed).min(125) as u64).into(),
        ],
    )?;
    if started.elapsed() >= Duration::from_millis(2) && changed != 0 {
        return Ok(changed);
    }
    let rows = conn.query_cached(OLD_STEPS, &[at.into(), pressure.into()])?;
    for row in rows {
        let keys = [
            row.get_string(0).into(),
            row.get_u64(1).into(),
            row.get_u64(2).into(),
        ];
        // A single step can carry several effects. Drain those first and only
        // then release its receipt. A budget cut between them remains resumable.
        let remaining = MAX_ROWS - changed;
        let mut args = keys.to_vec();
        args.push((remaining as u64).into());
        changed += conn.execute_cached(
            "DELETE FROM mission_effects WHERE rowid IN (SELECT rowid FROM mission_effects
             WHERE mission=?1 AND claim=?2 AND step=?3 AND state IN ('ok','failed') LIMIT ?4)",
            &args,
        )?;
        if changed == MAX_ROWS {
            break;
        }
        changed += conn.execute_cached(
            "DELETE FROM mission_steps WHERE mission=?1 AND claim=?2 AND step=?3
             AND NOT EXISTS(SELECT 1 FROM mission_effects WHERE mission=?1 AND claim=?2 AND step=?3)",
            &keys,
        )?;
        if changed == MAX_ROWS || started.elapsed() >= Duration::from_millis(2) {
            break;
        }
    }
    Ok(changed)
}
