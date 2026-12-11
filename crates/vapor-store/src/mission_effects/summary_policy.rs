// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Host-local consent and unspent turn intents. An event is a wakeup only.
use super::VaporStore;
use crate::sqlite_ffi::SqliteConn;
use serde::{Deserialize, Serialize};

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    pub grant_id: String,
    pub host_id: String,
    pub record_id: String,
    pub wrapper_id: String,
    pub vendor: String,
    pub retention: String,
    pub per_turn_microfuel: u64,
    pub total_microfuel: u64,
    pub turn_limit: u32,
    pub expires_at: u64,
}
impl Grant {
    pub fn max_turns(&self) -> u64 {
        u64::from(self.turn_limit).min(
            self.total_microfuel
                .checked_div(self.per_turn_microfuel)
                .unwrap_or(0),
        )
    }

    pub fn valid(&self, now: u64) -> bool {
        let id = |s: &str| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.:@".contains(&c))
        };
        id(&self.grant_id)
            && id(&self.host_id)
            && id(&self.record_id)
            && id(&self.wrapper_id)
            && self.vendor == "claude"
            && self.retention == "local_summaries"
            && (1..=100_000_000).contains(&self.total_microfuel)
            && (1..=self.total_microfuel).contains(&self.per_turn_microfuel)
            && (1..=32).contains(&self.turn_limit)
            && self.expires_at > now
            && self.expires_at <= now.saturating_add(7 * 86400)
    }
}

pub struct Pending {
    pub grant: Grant,
    pub sid: String,
    pub after_turn: u32,
    pub seq: u64,
    pub granted_at: u64,
    pub checkpoint: Option<Checkpoint>,
}
#[derive(Serialize)]
pub struct Status {
    pub state: &'static str,
    pub planned_turns: u32,
    pub reserved_microfuel: u64,
    pub last_processed_event: u64,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    pub cursor: u32,
    pub end: u32,
    pub layout: String,
    pub accepted: Vec<Intent>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Intent {
    pub turn: u32,
    pub exchange_id: String,
    pub source_revision: String,
    pub started_at: u64,
}

pub(crate) fn wake(
    db: &SqliteConn,
    host: &str,
    kind: &str,
    subject: &str,
    trust: &str,
    seq: u64,
    at: u64,
) -> Result<(), String> {
    if !matches!(
        kind,
        "session.updated" | "session.activity.changed" | "session.ended"
    ) || trust != "internal"
    {
        return Ok(());
    }
    let Some(record) = subject.strip_prefix("session/") else {
        return Ok(());
    };
    db.execute_cached(
        "UPDATE summary_policies SET queued=?3,
          due=CASE WHEN due=handled OR tries>=3 THEN ?3 ELSE due END,
          checkpoint=CASE WHEN tries>=3 THEN null ELSE checkpoint END,
          next_at=CASE WHEN due=handled OR tries>=3 THEN 0 ELSE next_at END,
          tries=CASE WHEN tries>=3 THEN 0 ELSE tries END
         WHERE host=?1 AND record=?2 AND revoked=0 AND expires>?4 AND queued<?3 AND created_seq<?3",
        &[host.into(), record.into(), seq.into(), at.into()],
    )?;
    Ok(())
}

impl VaporStore {
    pub fn grant_summary_policy(
        &self,
        grant: &Grant,
        sid: &str,
        after_turn: u32,
        now: u64,
    ) -> Result<bool, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.effects_host() != Some(&grant.host_id) || !grant.valid(now) || after_turn > 8192 {
            return Ok(false);
        }
        let settings = serde_json::to_string(grant).map_err(|e| e.to_string())?;
        let host = grant.host_id.as_str();
        let id = grant.grant_id.as_str();
        let record = grant.record_id.as_str();
        inner.conn.with_tx(|db| {
            let excluded = db.query_cached(
                "SELECT 1 FROM summary_scope_exclusions WHERE host=?1 AND sid=?2", &[host.into(), sid.into()],
            )?;
            if !excluded.is_empty() { return Ok(false); }
            let previous = db.query_cached(
                "SELECT settings,sid,revoked FROM summary_policies WHERE id=?1", &[id.into()],
            )?;
            if let Some(row) = previous.first() {
                return Ok(row.get_string(0) == settings && row.get_string(1) == sid && row.get_i64(2) == 0);
            }
            db.execute_cached(
                "UPDATE summary_policies SET revoked=1,checkpoint=null WHERE host=?1 AND record=?2 AND expires<=?3",
                &[host.into(), record.into(), now.into()],
            )?;
            let inserted = db.execute_cached(
                "INSERT OR IGNORE INTO summary_policies(id,host,record,settings,sid,after_turn,expires,created_seq,granted_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,coalesce((SELECT max(seq) FROM events),0),?8)",
                &[id.into(), host.into(), record.into(), settings.into(), sid.into(), u64::from(after_turn).into(), grant.expires_at.into(), now.into()],
            )?;
            Ok(inserted == 1)
        })
    }

    pub fn summary_policy_source(&self, id: &str) -> Result<Option<String>, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(None);
        };
        let rows = inner.conn.query_cached(
            "SELECT sid FROM summary_policies WHERE id=?1 AND host=?2",
            &[id.into(), host.into()],
        )?;
        Ok(rows.first().map(|r| r.get_string(0)))
    }
    pub fn summary_policy_status(
        &self,
        id: &str,
        revoke: bool,
        now: u64,
    ) -> Result<Option<Status>, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(None);
        };
        if revoke {
            inner.conn.with_tx(|db| {
                db.execute_cached(
                    "UPDATE summary_policies SET revoked=1,checkpoint=null WHERE id=?1 AND host=?2",
                    &[id.into(), host.into()],
                )?;
                db.execute_cached(
                    "DELETE FROM summary_turn_intents WHERE policy=?1 AND EXISTS
                     (SELECT 1 FROM summary_policies WHERE id=?1 AND host=?2 AND revoked=1)",
                    &[id.into(), host.into()],
                )?;
                Ok(())
            })?;
        }
        let rows=inner.conn.query_cached(
            "SELECT revoked,expires,(SELECT count(*) FROM summary_turn_intents WHERE policy=p.id),handled
             FROM summary_policies p WHERE id=?1 AND host=?2", &[id.into(),host.into()],
        )?;
        Ok(rows.first().map(|row| {
            let state = if row.get_i64(0) != 0 {
                "revoked"
            } else if row.get_u64(1) <= now {
                "expired"
            } else {
                "awaiting_qualification"
            };
            Status {
                state,
                planned_turns: if state == "awaiting_qualification" {
                    row.get_u64(2) as u32
                } else {
                    0
                },
                reserved_microfuel: 0,
                last_processed_event: row.get_u64(3),
            }
        }))
    }

    pub fn exclude_summary_scope(&self, sid: &str) -> Result<(), String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(());
        };
        inner.conn.with_tx(|db| {
            db.execute_cached("INSERT OR IGNORE INTO summary_scope_exclusions(host,sid) VALUES(?1,?2)", &[host.into(), sid.into()])?;
            db.execute_cached("UPDATE summary_policies SET revoked=1,checkpoint=null WHERE host=?1 AND sid=?2", &[host.into(), sid.into()])?;
            db.execute_cached(
                "DELETE FROM summary_turn_intents WHERE policy IN(SELECT id FROM summary_policies WHERE host=?1 AND sid=?2)",
                &[host.into(), sid.into()],
            )?;
            Ok(())
        })
    }

    pub fn pending_summary_policy(&self, now: u64) -> Result<Option<Pending>, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(None);
        };
        // The ordinary Mission drain is read-only when no consented event is due.
        let rows=inner.conn.query_cached(
            "SELECT settings,sid,after_turn,due,granted_at,checkpoint FROM summary_policies WHERE host=?1 AND revoked=0
             AND expires>?2 AND due>handled AND tries<3 AND next_at<=?2 ORDER BY due LIMIT 1",
            &[host.into(),now.into()],
        )?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let grant: Grant = serde_json::from_str(&row.get_string(0)).map_err(|e| e.to_string())?;
        let checkpoint = row
            .get_opt_string(5)
            .map(|json| serde_json::from_str(&json))
            .transpose()
            .map_err(|e| e.to_string())?;
        let seq = row.get_u64(3);
        let claimed=inner.conn.execute_cached(
            "UPDATE summary_policies SET next_at=?4 WHERE id=?1 AND host=?2 AND due=?3 AND due>handled
             AND revoked=0 AND expires>?5 AND next_at<=?5 AND tries<3",
            &[grant.grant_id.as_str().into(),host.into(),seq.into(),now.saturating_add(600).into(),now.into()],
        )?;
        Ok((claimed == 1).then(|| Pending {
            grant,
            sid: row.get_string(1),
            after_turn: row.get_u64(2) as u32,
            seq,
            granted_at: row.get_u64(4),
            checkpoint,
        }))
    }

    pub fn continue_summary_scan(
        &self,
        p: &Pending,
        checkpoint: &Checkpoint,
        now: u64,
    ) -> Result<(), String> {
        if checkpoint.cursor <= p.after_turn
            || checkpoint.cursor > checkpoint.end
            || checkpoint.end > 8192
            || checkpoint.accepted.len() as u64 > p.grant.max_turns()
        {
            return Err("invalid summary scan window".into());
        }
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(());
        };
        let value = serde_json::to_string(checkpoint).map_err(|e| e.to_string())?;
        // Advance only the snapshot that produced this page. A newly queued event
        // waits for the current finite window, then receives its own source check.
        inner.conn.execute_cached(
            "UPDATE summary_policies SET checkpoint=?4,next_at=0,tries=0 WHERE id=?1 AND host=?2
             AND due=?3 AND handled<?3 AND revoked=0 AND expires>?5 AND coalesce(checkpoint,'')=?6",
            &[
                p.grant.grant_id.as_str().into(),
                host.into(),
                p.seq.into(),
                value.into(),
                now.into(),
                p.checkpoint
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()
                    .map_err(|e| e.to_string())?
                    .unwrap_or_default()
                    .into(),
            ],
        )?;
        Ok(())
    }

    /// The observer never reserves or spends. An earlier worker cannot publish
    /// when the source scope, grant, expiry or latest eligible event has changed.
    pub fn finish_summary_scan(
        &self,
        p: &Pending,
        observed: Option<&[Intent]>,
        now: u64,
    ) -> Result<(), String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(());
        };
        let settings = serde_json::to_string(&p.grant).map_err(|e| e.to_string())?;
        let id = p.grant.grant_id.as_str();
        let checkpoint = p
            .checkpoint
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| e.to_string())?
            .unwrap_or_default();
        inner.conn.with_tx(|db| {
            let rows = db.query_cached(
                "SELECT after_turn,granted_at FROM summary_policies WHERE id=?1 AND host=?2 AND due=?3 AND handled<?3
                 AND expires>?4 AND revoked=0 AND sid=?5 AND settings=?6 AND coalesce(checkpoint,'')=?7",
                &[id.into(), host.into(), p.seq.into(), now.into(), p.sid.as_str().into(), settings.into(), checkpoint.into()],
            )?;
            let Some(row) = rows.first() else { return Ok(()); };
            let Some(items) = observed else {
                db.execute_cached(
                    "UPDATE summary_policies SET checkpoint=null,next_at=?2,
                     due=CASE WHEN tries>=2 AND queued>due THEN queued ELSE due END,
                     tries=CASE WHEN tries>=2 AND queued>due THEN 0 ELSE tries+1 END WHERE id=?1",
                    &[id.into(),now.saturating_add(10).into()],
                )?;
                return Ok(());
            };
            let baseline = row.get_u64(0);
            let bound = p.grant.max_turns();
            if items.len() as u64 > bound { return Err("summary consent limit exceeded".into()); }
            // A replacement retracts previously planned revisions for this window.
            db.execute_cached("DELETE FROM summary_turn_intents WHERE policy=?1", &[id.into()])?;
            let mut previous=baseline;
            for item in items {
                let turn = u64::from(item.turn);
                if item.started_at<=row.get_u64(1) || item.started_at>now || turn <= previous || turn > 8192 { return Err("turn outside consent".into()); }
                previous=turn;
                db.execute_cached(
                    "INSERT INTO summary_turn_intents(policy,turn,exchange_id,source_revision,event_seq) VALUES(?1,?2,?3,?4,?5)",
                    &[id.into(), turn.into(), item.exchange_id.as_str().into(), item.source_revision.as_str().into(), p.seq.into()],
                )?;
            }
            db.execute_cached("UPDATE summary_policies SET handled=due,due=queued,checkpoint=null,next_at=0,tries=0 WHERE id=?1", &[id.into()])?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_wakes_budget_and_revocation_survive_reopen() {
        let f = crate::mission_shadow::tests::Fixture::new();
        let path = f.path();
        let open = || {
            let db = VaporStore::open(&path, "host").unwrap();
            db.enable_mission_shadow("host").unwrap();
            db.enable_mission_effects().unwrap();
            db
        };
        let db = open();
        let grant = Grant {
            grant_id: "choice".into(),
            host_id: "host".into(),
            record_id: "record".into(),
            wrapper_id: "wrapper".into(),
            vendor: "claude".into(),
            retention: "local_summaries".into(),
            per_turn_microfuel: 100,
            total_microfuel: 200,
            turn_limit: 3,
            expires_at: 300,
        };
        assert!(
            db.grant_summary_policy(&grant, "claude:synthetic", 1, 100)
                .unwrap()
        );
        let send = |db: &VaporStore, seq, trust| {
            let inner = db.inner.lock().unwrap();
            wake(
                &inner.conn,
                "host",
                "session.activity.changed",
                "session/record",
                trust,
                seq,
                110,
            )
            .unwrap()
        };
        send(&db, 100, "legacy");
        assert!(db.pending_summary_policy(110).unwrap().is_none());
        send(&db, 100, "internal");
        let current = db.pending_summary_policy(110).unwrap().unwrap();
        assert!(db.pending_summary_policy(110).unwrap().is_none());
        let item = |turn: u32| Intent {
            turn,
            exchange_id: format!("e_{turn}"),
            source_revision: "a".repeat(64),
            started_at: 110,
        };
        assert!(
            db.finish_summary_scan(&current, Some(&[item(2), item(3), item(4)]), 111)
                .is_err()
        );
        let chunk = Checkpoint {
            cursor: 9,
            end: 11,
            layout: "snapshot".into(),
            accepted: vec![item(8)],
        };
        db.continue_summary_scan(&current, &chunk, 110).unwrap();
        db.finish_summary_scan(&current, Some(&[]), 110).unwrap();
        drop(db);
        let db = open();
        let resumed = db.pending_summary_policy(111).unwrap().unwrap();
        assert_eq!(resumed.checkpoint.as_ref().unwrap().cursor, 9);
        db.finish_summary_scan(&resumed, Some(&[item(8), item(11)]), 111)
            .unwrap();
        send(&db, 100, "internal");
        assert!(db.pending_summary_policy(112).unwrap().is_none());
        let status = db
            .summary_policy_status("choice", false, 112)
            .unwrap()
            .unwrap();
        assert_eq!((status.planned_turns, status.reserved_microfuel), (2, 0));
        send(&db, 101, "internal");
        let retry = db.pending_summary_policy(113).unwrap().unwrap();
        db.finish_summary_scan(&retry, None, 113).unwrap();
        let kept = db
            .summary_policy_status("choice", false, 114)
            .unwrap()
            .unwrap();
        assert_eq!((kept.planned_turns, kept.last_processed_event), (2, 100));
        drop(db);
        let db = open();
        send(&db, 102, "internal");
        let held = db.pending_summary_policy(125).unwrap().unwrap();
        db.exclude_summary_scope("claude:synthetic").unwrap();
        db.finish_summary_scan(&held, Some(&[item(2)]), 126)
            .unwrap();
        let status = db
            .summary_policy_status("choice", false, 122)
            .unwrap()
            .unwrap();
        assert_eq!((status.state, status.planned_turns), ("revoked", 0));
        let mut other = grant;
        other.grant_id = "later".into();
        assert!(
            !db.grant_summary_policy(&other, "claude:synthetic", 1, 123)
                .unwrap()
        );
    }
}
