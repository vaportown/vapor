// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! SQLite persistence for cross-harness session monitors (`session_monitors`).

use vapor_proto::monitors::{MonitorPhase, MonitorRecord, MonitorTarget};

use super::VaporStore;
use crate::sqlite_ffi::{SqlRow, SqlVal, SqliteConn};

const COLS: &str = "id, session_id, target_json, phase, label, prompt, dedup_key, \
    interval_secs, checks_fired, max_checks, created_at_secs, updated_at_secs, \
    next_check_at_secs, expires_at_secs, last_checked_at_secs, last_status, \
    last_conclusion, last_error, consecutive_errors, pending_message_id, detail";

/// Outcome of attempting to register a new session monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorInsert {
    Created(MonitorRecord),
    Existing(MonitorRecord),
    LimitReached,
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

fn parse_row(row: &SqlRow) -> Result<MonitorRecord, String> {
    let target_json = row.get_string(2);
    let target: MonitorTarget = serde_json::from_str(&target_json)
        .map_err(|err| format!("corrupt monitor target JSON: {err}"))?;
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

impl VaporStore {
    /// Atomically inserts a new active monitor, returning an existing active monitor
    /// if `(session_id, key)` matches, or `LimitReached` when the session already has
    /// `max_active` active monitors.
    pub fn monitor_insert(
        &self,
        rec: &MonitorRecord,
        max_active: usize,
    ) -> Result<MonitorInsert, String> {
        let target_json = serde_json::to_string(&rec.target)
            .map_err(|err| format!("serialize monitor target: {err}"))?;
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let host = guard.clock.device_hex16().to_owned();
        guard.conn.with_tx(|conn| {
            if let Some(key) = rec.key.as_deref() {
                let sql = format!(
                    "SELECT {COLS} FROM session_monitors \
                     WHERE host = ?1 AND session_id = ?2 AND dedup_key = ?3 AND phase = 'active'"
                );
                let existing = conn.query(
                    &sql,
                    &[
                        host.as_str().into(),
                        rec.session_id.as_str().into(),
                        key.into(),
                    ],
                )?;
                if let Some(row) = existing.first() {
                    return Ok(MonitorInsert::Existing(parse_row(row)?));
                }
            }
            let count_rows = conn.query(
                "SELECT COUNT(*) FROM session_monitors \
                 WHERE host = ?1 AND session_id = ?2 AND phase = 'active'",
                &[host.as_str().into(), rec.session_id.as_str().into()],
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
                    host.as_str().into(),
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
                    opt_u64(rec.next_check_at_secs),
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
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let host = guard.clock.device_hex16().to_owned();
        read_by_id(&guard.conn, &host, id)
    }

    /// Lists monitors for this host, optionally filtered to one `session_id`.
    pub fn monitor_list(
        &self,
        session_id: Option<&str>,
        include_terminal: bool,
        limit: usize,
    ) -> Result<Vec<MonitorRecord>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let host = guard.clock.device_hex16().to_owned();
        let limit = i64::try_from(limit.max(1)).unwrap_or(200);
        let phase_clause = if include_terminal {
            ""
        } else {
            " AND phase = 'active'"
        };
        let rows = if let Some(session_id) = session_id {
            let sql = format!(
                "SELECT {COLS} FROM session_monitors \
                 WHERE host = ?1 AND session_id = ?2{phase_clause} \
                 ORDER BY CASE WHEN phase = 'active' THEN 0 ELSE 1 END, created_at_secs DESC \
                 LIMIT ?3"
            );
            guard
                .conn
                .query(&sql, &[host.into(), session_id.into(), limit.into()])?
        } else {
            let sql = format!(
                "SELECT {COLS} FROM session_monitors \
                 WHERE host = ?1{phase_clause} \
                 ORDER BY CASE WHEN phase = 'active' THEN 0 ELSE 1 END, created_at_secs DESC \
                 LIMIT ?2"
            );
            guard.conn.query(&sql, &[host.into(), limit.into()])?
        };
        rows.iter().map(parse_row).collect()
    }

    /// Returns active monitors whose `next_check_at_secs <= now`, oldest due first.
    pub fn monitor_due(&self, now: u64, limit: usize) -> Result<Vec<MonitorRecord>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let host = guard.clock.device_hex16().to_owned();
        let limit = i64::try_from(limit.max(1)).unwrap_or(32);
        let sql = format!(
            "SELECT {COLS} FROM session_monitors \
             WHERE host = ?1 AND phase = 'active' AND next_check_at_secs IS NOT NULL \
             AND next_check_at_secs <= ?2 \
             ORDER BY next_check_at_secs ASC LIMIT ?3"
        );
        let rows = guard
            .conn
            .query(&sql, &[host.into(), now.into(), limit.into()])?;
        rows.iter().map(parse_row).collect()
    }

    /// Returns the earliest `next_check_at_secs` among active monitors on this host.
    pub fn monitor_next_due(&self) -> Result<Option<u64>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let host = guard.clock.device_hex16().to_owned();
        let rows = guard.conn.query(
            "SELECT MIN(next_check_at_secs) FROM session_monitors \
             WHERE host = ?1 AND phase = 'active' AND next_check_at_secs IS NOT NULL",
            &[host.into()],
        )?;
        Ok(rows
            .first()
            .and_then(|r| r.get_opt_i64(0))
            .and_then(|v| u64::try_from(v).ok()))
    }

    /// Persists a supervisor step for a monitor that is still `active` in SQLite.
    /// Returns `false` if the monitor was completed or cancelled concurrently.
    pub fn monitor_update(&self, rec: &MonitorRecord) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let host = guard.clock.device_hex16().to_owned();
        let changed = guard.conn.execute(
            "UPDATE session_monitors SET
                phase = ?3,
                checks_fired = ?4,
                updated_at_secs = ?5,
                next_check_at_secs = ?6,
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
        )?;
        Ok(changed > 0)
    }

    /// Transitions an active monitor to a terminal phase (`completed`, `cancelled`, or
    /// `session_closed`). If already terminal, leaves it untouched and returns the row.
    pub fn monitor_finish(
        &self,
        id: &str,
        phase: MonitorPhase,
        detail: Option<&str>,
        now: u64,
    ) -> Result<Option<MonitorRecord>, String> {
        debug_assert!(phase.is_terminal());
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let host = guard.clock.device_hex16().to_owned();
        guard.conn.with_tx(|conn| {
            conn.execute(
                "UPDATE session_monitors SET
                    phase = ?3,
                    updated_at_secs = ?4,
                    next_check_at_secs = NULL,
                    detail = COALESCE(?5, detail)
                 WHERE host = ?1 AND id = ?2 AND phase = 'active'",
                &[
                    host.as_str().into(),
                    id.into(),
                    phase.as_str().into(),
                    now.into(),
                    opt_text(detail),
                ],
            )?;
            read_by_id(conn, &host, id)
        })
    }

    /// Returns whether `message_id` is still waiting (`queued` or `claimed`) in `session_inbox`.
    pub fn monitor_inbox_waiting(&self, message_id: &str) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = guard.conn.query(
            "SELECT 1 FROM session_inbox WHERE id = ?1 AND state IN ('queued', 'claimed') LIMIT 1",
            &[message_id.into()],
        )?;
        Ok(!rows.is_empty())
    }

    /// Removes terminal monitors whose `updated_at_secs < before`.
    pub fn monitor_prune(&self, before: u64) -> Result<usize, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let host = guard.clock.device_hex16().to_owned();
        guard.conn.execute(
            "DELETE FROM session_monitors WHERE host = ?1 AND phase != 'active' AND updated_at_secs < ?2",
            &[host.into(), before.into()],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::landings::InboxPut;

    fn sample(id: &str, session: &str, key: Option<&str>, next: u64) -> MonitorRecord {
        MonitorRecord {
            id: id.into(),
            session_id: session.into(),
            target: MonitorTarget::Timer,
            phase: MonitorPhase::Active,
            label: "TestFlight 158".into(),
            prompt: "Check build 158 status.".into(),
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
    fn insert_deduplicates_active_key_enforces_limit_and_allows_reuse_after_finish() {
        let store = VaporStore::open_in_memory("host-1").unwrap();
        let first = sample("mon-1", "s-1", Some("tf-158"), 700);
        assert_eq!(
            store.monitor_insert(&first, 2).unwrap(),
            MonitorInsert::Created(first.clone())
        );

        let dup = sample("mon-2", "s-1", Some("tf-158"), 800);
        assert_eq!(
            store.monitor_insert(&dup, 2).unwrap(),
            MonitorInsert::Existing(first.clone())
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

        let done = store
            .monitor_finish("mon-1", MonitorPhase::Completed, Some("approved"), 750)
            .unwrap()
            .unwrap();
        assert_eq!(done.phase, MonitorPhase::Completed);
        assert_eq!(done.next_check_at_secs, None);
        assert_eq!(done.detail.as_deref(), Some("approved"));

        // Stale update from an in-flight poll cannot overwrite a finished monitor.
        let mut stale = first.clone();
        stale.checks_fired = 1;
        assert!(!store.monitor_update(&stale).unwrap());

        // Same key can be registered again after the earlier monitor finished.
        let reused = sample("mon-4", "s-1", Some("tf-158"), 1200);
        assert!(matches!(
            store.monitor_insert(&reused, 2).unwrap(),
            MonitorInsert::Created(_)
        ));
    }

    #[test]
    fn due_queries_inbox_waiting_and_inbox_reset_work_together() {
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

        // Record a queued inbox message and verify monitor_inbox_waiting sees it.
        let put = InboxPut {
            id: "monitor/mon-a/1",
            session: "task-1",
            wrapper_session: "w-1",
            text: "Monitor mon-a: check",
            source: "monitor",
        };
        store.inbox_put_checked(&put, None, None, 500).unwrap();
        assert!(store.monitor_inbox_waiting("monitor/mon-a/1").unwrap());
        a.pending_message_id = Some("monitor/mon-a/1".into());
        a.checks_fired = 1;
        a.next_check_at_secs = Some(1100);
        assert!(store.monitor_update(&a).unwrap());

        // Resetting w-1's inbox (/new or /clear) cancels w-1's active monitor but leaves w-2 active.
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
}
