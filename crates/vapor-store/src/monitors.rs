// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! SQLite persistence for cross-harness session monitors (`session_monitors`).

use vapor_proto::MessageDeliveryMode;
use vapor_proto::monitors::{MonitorPhase, MonitorRecord, MonitorTarget};

use super::VaporStore;
use crate::landings::INBOX_STALE;
use crate::sqlite_ffi::{SqlRow, SqlVal, SqliteConn};

const COLS: &str = "id, session_id, target_json, phase, label, prompt, dedup_key, \
    interval_secs, checks_fired, max_checks, created_at_secs, updated_at_secs, \
    CASE WHEN kind='github_attempt' AND phase='active' THEN json_extract(target_json,'$.next') \
         ELSE next_check_at_secs END AS due_at, expires_at_secs, last_checked_at_secs, last_status, \
    last_conclusion, last_error, consecutive_errors, pending_message_id, detail, kind";

/// Outcome of attempting to register a new session monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorInsert {
    Created(MonitorRecord),
    Existing(MonitorRecord),
    Conflict(MonitorRecord),
    LimitReached,
}

/// One validated inbox wake line to enqueue atomically with a monitor step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorWakePut {
    pub id: String,
    pub session_record: String,
    pub wrapper_session: String,
    pub text: String,
    pub source: String,
}

/// Outcome of atomically committing a monitor step and its inbox wakes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonitorCommit {
    /// Monitor was completed, cancelled, or reset concurrently; nothing was written.
    Stale,
    /// Monitor step committed; `queued_any` reports whether any wake row was newly inserted.
    Committed { queued_any: bool },
}

fn opt_text(value: Option<&str>) -> SqlVal {
    match value {
        Some(s) => SqlVal::Text(s.to_owned()),
        None => SqlVal::Null,
    }
}

fn opt_u64(value: Option<u64>) -> SqlVal {
    match value {
        Some(n) => SqlVal::Int(i64::try_from(n).unwrap_or(i64::MAX)),
        None => SqlVal::Null,
    }
}

// A service without attempt support must never poll the latest run, nor
// fail to read the other rows in a batch. It can list this marker and cancel
// it on a session reset, but sees no due time and rejects run zero before
// calling GitHub. The exact target is the only one exposed on the wire.
fn pinned(target: &MonitorTarget, next: Option<u64>) -> Result<serde_json::Value, String> {
    let MonitorTarget::GithubAttempt {
        host,
        repo,
        run_id,
        attempt,
        url,
    } = target
    else {
        return Err("Missing pinned monitor target".into());
    };
    let site = if host.is_empty() { "github.com" } else { host };
    if *attempt == 0
        || *run_id == 0
        || *url != format!("https://{site}/{repo}/actions/runs/{run_id}/attempts/{attempt}")
    {
        return Err("Inconsistent pinned monitor target".into());
    }
    Ok(serde_json::json!({
        "kind":"github_run","host":host,"repo":repo,"run_id":0,"url":url,
        "exact":target,"next":next,
    }))
}

fn read_target(kind: &str, encoded: &str) -> Result<MonitorTarget, String> {
    let corrupt = |err: serde_json::Error| format!("corrupt monitor target JSON: {err}");
    if kind == "github_attempt" {
        let envelope: serde_json::Value = serde_json::from_str(encoded).map_err(corrupt)?;
        let exact = serde_json::from_value(envelope["exact"].clone()).map_err(corrupt)?;
        if envelope != pinned(&exact, envelope["next"].as_u64())? {
            return Err("Inconsistent monitor attempt marker".into());
        }
        return Ok(exact);
    }
    let target: MonitorTarget = serde_json::from_str(encoded).map_err(corrupt)?;
    if target.kind().as_str() != kind {
        return Err("Inconsistent monitor target".into());
    }
    if let MonitorTarget::GithubRun { run_id, url, .. } = &target
        && (*run_id == 0
            || url
                .split_once("/actions/runs/")
                .is_some_and(|(_, run)| run.contains("/attempts/")))
    {
        return Err("Unpinned monitor has an invalid run or an attempt URL".into());
    }
    Ok(target)
}

fn parse_row(row: &SqlRow) -> Result<MonitorRecord, String> {
    let target = read_target(row.text(21), row.text(2))?;
    let phase = MonitorPhase::parse(&row.get_string(3)).unwrap_or(MonitorPhase::Cancelled);
    Ok(MonitorRecord {
        id: row.get_string(0),
        session_id: row.get_string(1),
        target,
        phase,
        label: row.get_string(4),
        prompt: row.get_string(5),
        key: row.get_opt_string(6),
        interval_secs: u64::try_from(row.get_i64(7)).unwrap_or(0),
        checks_fired: u32::try_from(row.get_i64(8)).unwrap_or(0),
        max_checks: u32::try_from(row.get_i64(9)).unwrap_or(1),
        created_at_secs: u64::try_from(row.get_i64(10)).unwrap_or(0),
        updated_at_secs: u64::try_from(row.get_i64(11)).unwrap_or(0),
        next_check_at_secs: row.get_opt_i64(12).and_then(|v| u64::try_from(v).ok()),
        expires_at_secs: u64::try_from(row.get_i64(13)).unwrap_or(0),
        last_checked_at_secs: row.get_opt_i64(14).and_then(|v| u64::try_from(v).ok()),
        last_status: row.get_opt_string(15),
        last_conclusion: row.get_opt_string(16),
        last_error: row.get_opt_string(17),
        consecutive_errors: u32::try_from(row.get_i64(18)).unwrap_or(0),
        pending_message_id: row.get_opt_string(19),
        detail: row.get_opt_string(20),
    })
}

fn read_by_id(conn: &SqliteConn, host: &str, id: &str) -> Result<Option<MonitorRecord>, String> {
    let sql = format!("SELECT {COLS} FROM session_monitors WHERE host = ?1 AND id = ?2");
    let rows = conn.query(&sql, &[host.into(), id.into()])?;
    rows.first().map(parse_row).transpose()
}

fn update_active(conn: &SqliteConn, host: &str, rec: &MonitorRecord) -> Result<usize, String> {
    conn.execute(
        "UPDATE session_monitors SET
            phase = ?3,
            checks_fired = ?4,
            updated_at_secs = ?5,
            next_check_at_secs = CASE WHEN kind='github_attempt' THEN NULL ELSE ?6 END,
            target_json = CASE WHEN kind='github_attempt' THEN json_set(target_json,'$.next',?6)
                               ELSE target_json END,
            last_checked_at_secs = ?7,
            last_status = ?8,
            last_conclusion = ?9,
            last_error = ?10,
            consecutive_errors = ?11,
            pending_message_id = ?12,
            detail = ?13
         WHERE host = ?1 AND id = ?2 AND phase = 'active'",
        &[
            host.into(),
            rec.id.as_str().into(),
            rec.phase.as_str().into(),
            u64::from(rec.checks_fired).into(),
            rec.updated_at_secs.into(),
            opt_u64(rec.next_check_at_secs),
            opt_u64(rec.last_checked_at_secs),
            opt_text(rec.last_status.as_deref()),
            opt_text(rec.last_conclusion.as_deref()),
            opt_text(rec.last_error.as_deref()),
            u64::from(rec.consecutive_errors).into(),
            opt_text(rec.pending_message_id.as_deref()),
            opt_text(rec.detail.as_deref()),
        ],
    )
}

impl VaporStore {
    /// Atomically inserts a new active monitor, returning an existing active monitor
    /// if `(session_id, key)` matches, or `LimitReached` when the session already has
    /// `max_active` active monitors.
    pub fn monitor_insert(
        &self,
        rec: &MonitorRecord,
        max_active: usize,
    ) -> Result<MonitorInsert, String> {
        let (target_json, next) = if rec.target.attempt().is_some() {
            (
                pinned(&rec.target, rec.next_check_at_secs)?.to_string(),
                None,
            )
        } else {
            (
                serde_json::to_string(&rec.target)
                    .map_err(|err| format!("serialize monitor target: {err}"))?,
                rec.next_check_at_secs,
            )
        };
        let host = self.device_hex16();
        self.write_tx(|conn| {
            if let Some(key) = rec.key.as_deref() {
                let sql = format!(
                    "SELECT {COLS} FROM session_monitors \
                     WHERE host = ?1 AND session_id = ?2 AND dedup_key = ?3 AND phase = 'active'"
                );
                let existing = conn.query(
                    &sql,
                    &[host.into(), rec.session_id.as_str().into(), key.into()],
                )?;
                if let Some(row) = existing.first() {
                    let active = parse_row(row)?;
                    return Ok(if active.registration() == rec.registration() {
                        MonitorInsert::Existing(active)
                    } else {
                        MonitorInsert::Conflict(active)
                    });
                }
            }
            let count_rows = conn.query(
                "SELECT COUNT(*) FROM session_monitors \
                 WHERE host = ?1 AND session_id = ?2 AND phase = 'active'",
                &[host.into(), rec.session_id.as_str().into()],
            )?;
            let active = count_rows
                .first()
                .and_then(|r| usize::try_from(r.get_i64(0)).ok())
                .unwrap_or(0);
            if active >= max_active {
                return Ok(MonitorInsert::LimitReached);
            }
            conn.execute(
                "INSERT INTO session_monitors (
                    id, host, session_id, kind, target_json, phase, label, prompt, dedup_key,
                    interval_secs, checks_fired, max_checks, created_at_secs, updated_at_secs,
                    next_check_at_secs, expires_at_secs, last_checked_at_secs, last_status,
                    last_conclusion, last_error, consecutive_errors, pending_message_id, detail
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9,
                    ?10, ?11, ?12, ?13, ?14,
                    ?15, ?16, ?17, ?18,
                    ?19, ?20, ?21, ?22, ?23
                 )",
                &[
                    rec.id.as_str().into(),
                    host.into(),
                    rec.session_id.as_str().into(),
                    rec.kind().as_str().into(),
                    target_json.into(),
                    rec.phase.as_str().into(),
                    rec.label.as_str().into(),
                    rec.prompt.as_str().into(),
                    opt_text(rec.key.as_deref()),
                    rec.interval_secs.into(),
                    u64::from(rec.checks_fired).into(),
                    u64::from(rec.max_checks).into(),
                    rec.created_at_secs.into(),
                    rec.updated_at_secs.into(),
                    opt_u64(next),
                    rec.expires_at_secs.into(),
                    opt_u64(rec.last_checked_at_secs),
                    opt_text(rec.last_status.as_deref()),
                    opt_text(rec.last_conclusion.as_deref()),
                    opt_text(rec.last_error.as_deref()),
                    u64::from(rec.consecutive_errors).into(),
                    opt_text(rec.pending_message_id.as_deref()),
                    opt_text(rec.detail.as_deref()),
                ],
            )?;
            Ok(MonitorInsert::Created(rec.clone()))
        })
    }

    /// Reads one monitor by ID on this host.
    pub fn monitor_get(&self, id: &str) -> Result<Option<MonitorRecord>, String> {
        let host = self.device_hex16();
        self.read(|conn| read_by_id(conn, host, id))
    }

    /// Lists monitors for this host, optionally filtered to one `session_id`.
    pub fn monitor_list(
        &self,
        session_id: Option<&str>,
        include_terminal: bool,
        limit: usize,
    ) -> Result<Vec<MonitorRecord>, String> {
        let host = self.device_hex16();
        let limit = i64::try_from(limit.max(1)).unwrap_or(200);
        let phase_clause = if include_terminal {
            ""
        } else {
            " AND phase = 'active'"
        };
        self.read(|conn| {
            let rows = if let Some(session_id) = session_id {
                let sql = format!(
                    "SELECT {COLS} FROM session_monitors \
                     WHERE host = ?1 AND session_id = ?2{phase_clause} \
                     ORDER BY CASE WHEN phase = 'active' THEN 0 ELSE 1 END, created_at_secs DESC \
                     LIMIT ?3"
                );
                conn.query(&sql, &[host.into(), session_id.into(), limit.into()])?
            } else {
                let sql = format!(
                    "SELECT {COLS} FROM session_monitors \
                     WHERE host = ?1{phase_clause} \
                     ORDER BY CASE WHEN phase = 'active' THEN 0 ELSE 1 END, created_at_secs DESC \
                     LIMIT ?2"
                );
                conn.query(&sql, &[host.into(), limit.into()])?
            };
            rows.iter().map(parse_row).collect()
        })
    }

    /// Returns active monitors whose `next_check_at_secs <= now`, oldest due first.
    pub fn monitor_due(&self, now: u64, limit: usize) -> Result<Vec<MonitorRecord>, String> {
        let host = self.device_hex16();
        let limit = i64::try_from(limit.max(1)).unwrap_or(32);
        let sql = format!(
            "SELECT * FROM (SELECT {COLS} FROM session_monitors WHERE host=?1 AND phase='active') \
             WHERE due_at <= ?2 ORDER BY due_at ASC LIMIT ?3"
        );
        self.read(|conn| {
            let rows = conn.query(&sql, &[host.into(), now.into(), limit.into()])?;
            rows.iter().map(parse_row).collect()
        })
    }

    /// Returns the earliest `next_check_at_secs` among active monitors on this host.
    pub fn monitor_next_due(&self) -> Result<Option<u64>, String> {
        let host = self.device_hex16();
        self.read(|conn| {
            let rows = conn.query(
                &format!("SELECT MIN(due_at) FROM (SELECT {COLS} FROM session_monitors WHERE host=?1 AND phase='active')"),
                &[host.into()],
            )?;
            Ok(rows
                .first()
                .and_then(|r| r.get_opt_i64(0))
                .and_then(|v| u64::try_from(v).ok()))
        })
    }

    /// Atomically persists a monitor step (only while still `active`) together with any
    /// wake messages for `session_inbox`. A crash cannot lose a wake after advancing the
    /// monitor, and a concurrent `done`, `rm`, or `/new` reset prevents stale wakes.
    pub fn monitor_commit_step(
        &self,
        rec: &MonitorRecord,
        wakes: &[MonitorWakePut],
        now: u64,
    ) -> Result<MonitorCommit, String> {
        let host = self.device_hex16();
        self.write_tx(|conn| {
            let changed = update_active(conn, host, rec)?;
            if changed == 0 {
                return Ok(MonitorCommit::Stale);
            }
            let mut queued_any = false;
            for wake in wakes {
                let added = conn.execute(
                    "INSERT OR IGNORE INTO session_inbox \
                     (id, session, wrapper_session, text, source, state, created) \
                     VALUES (?1, ?2, ?3, ?4, ?5, 'queued', ?6)",
                    &[
                        wake.id.as_str().into(),
                        wake.session_record.as_str().into(),
                        wake.wrapper_session.as_str().into(),
                        wake.text.as_str().into(),
                        wake.source.as_str().into(),
                        now.into(),
                    ],
                )?;
                if added > 0 {
                    queued_any = true;
                    conn.execute(
                        "INSERT OR IGNORE INTO session_inbox_meta \
                         (message_id, from_session, correlation_id, delivery_mode, \
                          expects_reply, reply_to_id, created) \
                         VALUES (?1, NULL, NULL, ?2, 0, NULL, ?3)",
                        &[
                            wake.id.as_str().into(),
                            MessageDeliveryMode::MainTurn.as_str().into(),
                            now.into(),
                        ],
                    )?;
                }
            }
            Ok(MonitorCommit::Committed { queued_any })
        })
    }

    /// Transitions an active monitor to a terminal phase (`completed`, `cancelled`, or
    /// `session_closed`) and retires any still-queued wake for it. If already terminal,
    /// leaves it untouched and returns the row.
    pub fn monitor_finish(
        &self,
        id: &str,
        phase: MonitorPhase,
        detail: Option<&str>,
        now: u64,
    ) -> Result<Option<MonitorRecord>, String> {
        debug_assert!(phase.is_terminal());
        let host = self.device_hex16();
        self.write_tx(|conn| {
            let existing = read_by_id(conn, host, id)?;
            let Some(current) = existing else {
                return Ok(None);
            };
            if current.phase.is_terminal() {
                return Ok(Some(current));
            }
            conn.execute(
                "UPDATE session_monitors SET
                    phase = ?3,
                    updated_at_secs = ?4,
                    next_check_at_secs = NULL,
                    detail = COALESCE(?5, detail)
                 WHERE host = ?1 AND id = ?2 AND phase = 'active'",
                &[
                    host.into(),
                    id.into(),
                    phase.as_str().into(),
                    now.into(),
                    opt_text(detail),
                ],
            )?;
            if let Some(msg_id) = current.pending_message_id.as_deref() {
                conn.execute(
                    "UPDATE session_inbox SET state = 'failed', outcome = ?2, settled_at = ?3 \
                     WHERE id = ?1 AND state = 'queued'",
                    &[msg_id.into(), INBOX_STALE.into(), now.into()],
                )?;
            }
            read_by_id(conn, host, id)
        })
    }

    /// Marks all active monitors owned by `session_id` on this host as `session_closed`
    /// and retires any still-queued wakes for them. Returns the number closed.
    pub fn monitor_close_session(
        &self,
        session_id: &str,
        detail: &str,
        now: u64,
    ) -> Result<usize, String> {
        let host = self.device_hex16();
        self.write_tx(|conn| {
            conn.execute(
                "UPDATE session_inbox SET state = 'failed', outcome = ?3, settled_at = ?4 \
                 WHERE state = 'queued' AND id IN ( \
                     SELECT pending_message_id FROM session_monitors \
                     WHERE host = ?1 AND session_id = ?2 AND phase = 'active' \
                       AND pending_message_id IS NOT NULL \
                 )",
                &[
                    host.into(),
                    session_id.into(),
                    INBOX_STALE.into(),
                    now.into(),
                ],
            )?;
            conn.execute(
                "UPDATE session_monitors SET \
                    phase = 'session_closed', \
                    updated_at_secs = ?3, \
                    next_check_at_secs = NULL, \
                    detail = COALESCE(?4, detail) \
                 WHERE host = ?1 AND session_id = ?2 AND phase = 'active'",
                &[host.into(), session_id.into(), now.into(), detail.into()],
            )
        })
    }

    /// Returns whether `message_id` is still waiting (`queued` or `claimed`) in `session_inbox`.
    pub fn monitor_inbox_waiting(&self, message_id: &str) -> Result<bool, String> {
        self.read(|conn| {
            let rows = conn.query(
                "SELECT 1 FROM session_inbox WHERE id = ?1 AND state IN ('queued', 'claimed') LIMIT 1",
                &[message_id.into()],
            )?;
            Ok(!rows.is_empty())
        })
    }

    /// Removes terminal monitors whose `updated_at_secs < before`.
    pub fn monitor_prune(&self, before: u64) -> Result<usize, String> {
        let host = self.device_hex16();
        let guard = self.lock();
        let changed = guard.conn.execute(
            "DELETE FROM session_monitors WHERE host = ?1 AND phase != 'active' AND updated_at_secs < ?2",
            &[host.into(), before.into()],
        )?;
        self.record_commit();
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::landings::{InboxClaim, InboxPlan};

    fn sample(id: &str, session: &str, key: Option<&str>, next: u64) -> MonitorRecord {
        MonitorRecord {
            id: id.into(),
            session_id: session.into(),
            target: MonitorTarget::Timer,
            phase: MonitorPhase::Active,
            label: "Release watch".into(),
            prompt: "Check release status.".into(),
            key: key.map(str::to_owned),
            interval_secs: 600,
            checks_fired: 0,
            max_checks: 10,
            created_at_secs: 100,
            updated_at_secs: 100,
            next_check_at_secs: Some(next),
            expires_at_secs: 10_000,
            last_checked_at_secs: None,
            last_status: None,
            last_conclusion: None,
            last_error: None,
            consecutive_errors: 0,
            pending_message_id: None,
            detail: None,
        }
    }

    #[test]
    fn pinned_attempt_survives_storage_and_cannot_reuse_a_different_attempts_key() {
        let db = VaporStore::open_in_memory("host-1").unwrap();
        let make = |attempt| {
            let mut rec = sample("mon-1", "s-1", Some("verify"), 700);
            rec.target = MonitorTarget::GithubAttempt {
                host: String::new(),
                repo: "example/demo".into(),
                run_id: 7,
                attempt,
                url: format!("https://github.com/example/demo/actions/runs/7/attempts/{attempt}"),
            };
            rec
        };
        let exact = make(2);
        let mut mixed = pinned(&exact.target, Some(700)).unwrap();
        assert!(read_target("github_run", &mixed.to_string()).is_err());
        mixed["run_id"] = 7.into();
        assert!(read_target("github_attempt", &mixed.to_string()).is_err());
        let old = r#"{"kind":"github_run","repo":"example/demo","run_id":7,"url":"https://github.com/example/demo/actions/runs/7/attempts/2"}"#;
        assert!(read_target("github_run", old).is_err());
        let ordinary = r#"{"kind":"github_run","repo":"example/attempts","run_id":7,"url":"https://github.com/example/attempts/actions/runs/7"}"#;
        assert!(read_target("github_run", ordinary).is_ok());
        assert_eq!(
            db.monitor_insert(&exact, 2).unwrap(),
            MonitorInsert::Created(exact.clone())
        );
        assert_eq!(
            db.monitor_insert(&make(2), 2).unwrap(),
            MonitorInsert::Existing(exact.clone())
        );
        assert_eq!(
            db.monitor_insert(&make(3), 2).unwrap(),
            MonitorInsert::Conflict(exact.clone())
        );
        assert_eq!(db.monitor_due(700, 10).unwrap(), vec![exact]);
    }

    #[test]
    fn old_schedulers_skip_attempts_and_can_cancel_them_without_losing_other_wakes() {
        let db = VaporStore::open_in_memory("host-1").unwrap();
        let mut pin = sample("mon-pin", "session-p", Some("one"), 200);
        pin.target = MonitorTarget::GithubAttempt {
            host: String::new(),
            repo: "a/b".into(),
            run_id: 7,
            attempt: 2,
            url: "https://github.com/a/b/actions/runs/7/attempts/2".into(),
        };
        let timer = sample("mon-timer", "session-t", None, 300);
        db.monitor_insert(&pin, 3).unwrap();
        db.monitor_insert(&timer, 3).unwrap();

        // Previous releases select by host, phase and the physical deadline only.
        #[derive(serde::Deserialize)]
        #[serde(tag = "kind", rename_all = "snake_case")]
        enum Legacy {
            GithubRun {
                repo: String,
                run_id: u64,
                url: String,
            },
        }

        let old = || {
            db.read(|conn| {
                let due = conn.query(
                    "SELECT id FROM session_monitors WHERE host=?1 AND phase='active' \
                     AND next_check_at_secs IS NOT NULL AND next_check_at_secs<=?2 \
                     ORDER BY next_check_at_secs ASC",
                    &[db.device_hex16().into(), i64::MAX.into()],
                )?;
                assert_eq!(due.len(), 1);
                assert_eq!(due[0].text(0), timer.id);
                let at = conn.query(
                    "SELECT MIN(next_check_at_secs) FROM session_monitors \
                     WHERE host=?1 AND phase='active' AND next_check_at_secs IS NOT NULL",
                    &[db.device_hex16().into()],
                )?;
                assert_eq!(at[0].get_i64(0), 300);
                let rows = conn.query(
                    "SELECT target_json FROM session_monitors WHERE id='mon-pin'",
                    &[],
                )?;
                let Legacy::GithubRun { repo, run_id, url } =
                    serde_json::from_str(rows[0].text(0)).unwrap();
                assert_eq!(repo, "a/b");
                assert_eq!(run_id, 0);
                assert!(url.ends_with("/7/attempts/2"));
                Ok(())
            })
            .unwrap()
        };
        old();
        assert_eq!(db.monitor_next_due().unwrap(), Some(200));
        assert_eq!(db.monitor_due(300, 1).unwrap(), vec![pin.clone()]);
        pin.next_check_at_secs = Some(400);
        db.monitor_commit_step(&pin, &[], 201).unwrap();
        old();
        assert_eq!(db.monitor_next_due().unwrap(), Some(300));
        assert_eq!(
            db.monitor_due(400, 2).unwrap(),
            vec![timer.clone(), pin.clone()]
        );
        assert_eq!(
            db.monitor_close_session("session-p", "reset", 301).unwrap(),
            1
        );
        let closed = db.monitor_get(&pin.id).unwrap().unwrap();
        assert_eq!(closed.next_check_at_secs, None);
        assert_eq!(closed.phase, MonitorPhase::SessionClosed);
        assert_eq!(
            db.monitor_commit_step(&pin, &[], 401).unwrap(),
            MonitorCommit::Stale
        );
        assert_eq!(db.monitor_due(500, 2).unwrap(), vec![timer]);
    }

    #[test]
    fn insert_deduplicates_active_key_enforces_limit_and_retires_queued_wake_on_finish() {
        let store = VaporStore::open_in_memory("host-1").unwrap();
        let first = sample("mon-1", "s-1", Some("rel-1"), 700);
        assert_eq!(
            store.monitor_insert(&first, 2).unwrap(),
            MonitorInsert::Created(first.clone())
        );

        let dup = sample("mon-2", "s-1", Some("rel-1"), 800);
        assert_eq!(
            store.monitor_insert(&dup, 2).unwrap(),
            MonitorInsert::Existing(first.clone())
        );

        let mut later = dup.clone();
        later.created_at_secs += 10;
        later.expires_at_secs += 10;
        assert_eq!(
            store.monitor_insert(&later, 2).unwrap(),
            MonitorInsert::Existing(first.clone())
        );
        for change in [
            (|r: &mut MonitorRecord| r.prompt = "Different work".into()) as fn(&mut MonitorRecord),
            |r| r.interval_secs += 1,
            |r| r.max_checks += 1,
            |r| r.label.clear(),
            |r| r.expires_at_secs += 1,
            |r| {
                r.target = MonitorTarget::GithubRun {
                    host: String::new(),
                    repo: "example/demo".into(),
                    run_id: 101,
                    url: "https://github.com/example/demo/actions/runs/101".into(),
                }
            },
        ] {
            let mut changed = dup.clone();
            change(&mut changed);
            assert_eq!(
                store.monitor_insert(&changed, 2).unwrap(),
                MonitorInsert::Conflict(first.clone())
            );
        }
        assert_eq!(store.monitor_get(&first.id).unwrap(), Some(first.clone()));
        let other = sample("mon-another", "s-2", Some("rel-1"), 800);
        assert_eq!(
            store.monitor_insert(&other, 2).unwrap(),
            MonitorInsert::Created(other)
        );

        let second = sample("mon-2", "s-1", Some("other"), 800);
        assert!(matches!(
            store.monitor_insert(&second, 2).unwrap(),
            MonitorInsert::Created(_)
        ));

        let third = sample("mon-3", "s-1", None, 900);
        assert_eq!(
            store.monitor_insert(&third, 2).unwrap(),
            MonitorInsert::LimitReached
        );

        // Atomically advance mon-1 and enqueue its wake.
        let mut stepped = first.clone();
        stepped.checks_fired = 1;
        stepped.pending_message_id = Some("monitor/mon-1/1".into());
        stepped.next_check_at_secs = Some(1300);
        let wake = MonitorWakePut {
            id: "monitor/mon-1/1".into(),
            session_record: "task-1".into(),
            wrapper_session: "s-1".into(),
            text: "Monitor mon-1 (check 1/10): Check release status.".into(),
            source: "monitor".into(),
        };
        assert_eq!(
            store
                .monitor_commit_step(&stepped, std::slice::from_ref(&wake), 700)
                .unwrap(),
            MonitorCommit::Committed { queued_any: true }
        );
        assert!(store.monitor_inbox_waiting("monitor/mon-1/1").unwrap());

        // Finishing mon-1 retires its still-queued wake so the session gets no stale reminder.
        let done = store
            .monitor_finish("mon-1", MonitorPhase::Completed, Some("approved"), 750)
            .unwrap()
            .unwrap();
        assert_eq!(done.phase, MonitorPhase::Completed);
        assert_eq!(done.next_check_at_secs, None);
        assert_eq!(done.detail.as_deref(), Some("approved"));
        assert!(!store.monitor_inbox_waiting("monitor/mon-1/1").unwrap());

        // Stale step from an in-flight poll cannot overwrite a finished monitor or queue a wake.
        let mut stale = stepped;
        stale.checks_fired = 2;
        let stale_wake = MonitorWakePut {
            id: "monitor/mon-1/2".into(),
            ..wake
        };
        assert_eq!(
            store
                .monitor_commit_step(&stale, &[stale_wake], 760)
                .unwrap(),
            MonitorCommit::Stale
        );
        assert!(!store.monitor_inbox_waiting("monitor/mon-1/2").unwrap());

        // Same key can be registered again after the earlier monitor finished.
        let reused = sample("mon-4", "s-1", Some("rel-1"), 1200);
        assert!(matches!(
            store.monitor_insert(&reused, 2).unwrap(),
            MonitorInsert::Created(_)
        ));
    }

    #[test]
    fn due_queries_atomic_step_and_inbox_reset_work_together() {
        let store = VaporStore::open_in_memory("host-1").unwrap();
        let mut a = sample("mon-a", "w-1", None, 500);
        let b = sample("mon-b", "w-2", None, 900);
        store.monitor_insert(&a, 16).unwrap();
        store.monitor_insert(&b, 16).unwrap();

        assert_eq!(store.monitor_next_due().unwrap(), Some(500));
        assert_eq!(store.monitor_due(499, 10).unwrap().len(), 0);
        let due = store.monitor_due(500, 10).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, "mon-a");

        a.pending_message_id = Some("monitor/mon-a/1".into());
        a.checks_fired = 1;
        a.next_check_at_secs = Some(1100);
        let wake = MonitorWakePut {
            id: "monitor/mon-a/1".into(),
            session_record: "task-1".into(),
            wrapper_session: "w-1".into(),
            text: "Monitor mon-a: check".into(),
            source: "monitor".into(),
        };
        assert_eq!(
            store.monitor_commit_step(&a, &[wake], 500).unwrap(),
            MonitorCommit::Committed { queued_any: true }
        );
        assert!(store.monitor_inbox_waiting("monitor/mon-a/1").unwrap());

        // Resetting w-1's inbox (/new or /clear) cancels w-1's active monitor and leaves w-2 active.
        store.inbox_reset("w-1", Some("task-1"), 600).unwrap();
        assert!(!store.monitor_inbox_waiting("monitor/mon-a/1").unwrap());
        let a_after = store.monitor_get("mon-a").unwrap().unwrap();
        assert_eq!(a_after.phase, MonitorPhase::Cancelled);
        assert_eq!(a_after.next_check_at_secs, None);
        assert_eq!(
            store.monitor_get("mon-b").unwrap().unwrap().phase,
            MonitorPhase::Active
        );
    }

    #[test]
    fn paused_mission_withholds_queued_monitor_wakes() {
        use crate::missions::{MissionStep, NewMission};
        use vapor_proto::home::{MissionAct, Role};
        use vapor_proto::missions::{Author, FACET, facet};
        use vapor_proto::{HostId, TaskState};

        let store = VaporStore::open_in_memory("host-1").unwrap();
        let (mission, _) = store
            .create_mission(
                &NewMission {
                    key: "m-watch".into(),
                    title: "Watch".into(),
                    brief: "Check status.".into(),
                    folder: "/work".into(),
                    by: Author::Person,
                    auto_stop: None,
                },
                100,
            )
            .unwrap();
        let mut worker = crate::tests::sample_task("task-worker", "Worker", 100);
        worker
            .facets
            .insert(FACET.into(), facet(&mission.id, Role::Worker));
        worker.host_id = Some(HostId("host-1".into()));
        worker.state = TaskState::Launching;
        store.upsert_task(&worker).unwrap();

        let step = MissionStep {
            id: mission.id.clone(),
            revision: mission.revision,
            manager: r#"{"workers":[{"session":"task-worker","stage":"open"}]}"#.into(),
            busy: true,
            status: mission.status,
            status_line: "Working.".into(),
            done: false,
            check_at: mission.check_at,
            run_at: None,
            read_to: mission.last_line,
            lines: Vec::new(),
            messages: Vec::new(),
            asks: Vec::new(),
            withdraw: Vec::new(),
            notices: Vec::new(),
            clear_notices: Vec::new(),
            limit: None,
            auto_stop: None,
        };
        assert!(store.step_mission("host-1", &step, 105).unwrap());
        store
            .set_mission("host-1", &mission.id, MissionAct::Pause, 110)
            .unwrap();

        let mut mon = sample("mon-m", "wrap-worker", None, 500);
        store.monitor_insert(&mon, 16).unwrap();
        mon.checks_fired = 1;
        mon.pending_message_id = Some("monitor/mon-m/1".into());
        mon.next_check_at_secs = Some(1100);
        let wake = MonitorWakePut {
            id: "monitor/mon-m/1".into(),
            session_record: "task-worker".into(),
            wrapper_session: "wrap-worker".into(),
            text: "Monitor mon-m: check".into(),
            source: "monitor".into(),
        };
        store.monitor_commit_step(&mon, &[wake], 500).unwrap();

        // While the mission is paused, inbox_claim_message withholds the monitor wake.
        let claimed = store
            .inbox_claim_message("wrap-worker", 510, |waiting, _| {
                Ok(InboxPlan {
                    read_batch: false,
                    claim: waiting.first().map(|r| InboxClaim {
                        id: r.id.clone(),
                        text: r.text.clone(),
                        carries: Vec::new(),
                    }),
                    drop: Vec::new(),
                })
            })
            .unwrap();
        assert!(claimed.is_none());
        assert!(store.monitor_inbox_waiting("monitor/mon-m/1").unwrap());

        // Resuming the mission allows the queued monitor wake through.
        store
            .set_mission("host-1", &mission.id, MissionAct::Resume, 515)
            .unwrap();
        let claimed = store
            .inbox_claim_message("wrap-worker", 520, |waiting, _| {
                Ok(InboxPlan {
                    read_batch: false,
                    claim: waiting.first().map(|r| InboxClaim {
                        id: r.id.clone(),
                        text: r.text.clone(),
                        carries: Vec::new(),
                    }),
                    drop: Vec::new(),
                })
            })
            .unwrap();
        assert_eq!(claimed.unwrap().id, "monitor/mon-m/1");
    }

    #[test]
    fn monitor_close_session_closes_only_ended_session_and_retires_queued_wakes() {
        let store = VaporStore::open_in_memory("host-1").unwrap();
        let mut a = sample("mon-end-a", "w-end", None, 500);
        let b = sample("mon-keep-b", "w-keep", None, 500);
        store.monitor_insert(&a, 16).unwrap();
        store.monitor_insert(&b, 16).unwrap();
        a.checks_fired = 1;
        a.pending_message_id = Some("monitor/mon-end-a/1".into());
        a.next_check_at_secs = Some(800);
        let wake = MonitorWakePut {
            id: "monitor/mon-end-a/1".into(),
            session_record: "task-end".into(),
            wrapper_session: "w-end".into(),
            text: "Monitor mon-end-a: check".into(),
            source: "monitor".into(),
        };
        store.monitor_commit_step(&a, &[wake], 500).unwrap();
        assert!(store.monitor_inbox_waiting("monitor/mon-end-a/1").unwrap());

        assert_eq!(
            store
                .monitor_close_session("w-end", "owning session ended", 600)
                .unwrap(),
            1
        );
        assert!(!store.monitor_inbox_waiting("monitor/mon-end-a/1").unwrap());
        let after_a = store.monitor_get("mon-end-a").unwrap().unwrap();
        assert_eq!(after_a.phase, MonitorPhase::SessionClosed);
        assert_eq!(after_a.next_check_at_secs, None);
        assert_eq!(after_a.detail.as_deref(), Some("owning session ended"));
        assert_eq!(
            store.monitor_get("mon-keep-b").unwrap().unwrap().phase,
            MonitorPhase::Active
        );
    }
}
