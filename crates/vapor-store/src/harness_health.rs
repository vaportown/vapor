// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Persistent host-local storage for harness health, latency, and quota-yield events.

use crate::VaporStore;
use crate::sqlite_ffi::{SqlRow, SqlVal};
use vapor_proto::{AccountId, HarnessHealthEvent, HarnessHealthEventKind, ProviderKind};

/// Maximum age kept in `harness_health_events` (30 days).
pub const HEALTH_RETENTION_SECS: u64 = 30 * 24 * 60 * 60;

/// Upper bound on rows returned by a single query so snapshot assembly stays fast.
pub const MAX_HEALTH_EVENTS_PER_QUERY: usize = 50_000;

fn row_to_event(row: &SqlRow) -> Option<HarnessHealthEvent> {
    let account_id = AccountId(row.get_string(0));
    let provider = ProviderKind::parse_str(&row.get_string(1))?;
    let recorded_at_secs = row.get_u64(2);
    let kind = HarnessHealthEventKind::parse_str(&row.get_string(3))?;
    let value = row.get_i64(4);
    Some(HarnessHealthEvent {
        account_id,
        provider,
        recorded_at_secs,
        kind,
        value,
    })
}

impl VaporStore {
    /// Records one harness health or quota-yield event and prunes stale rows older than 30 days
    /// relative to `prune_now_secs`.
    pub fn record_harness_health_event_at(
        &self,
        event: &HarnessHealthEvent,
        prune_now_secs: u64,
    ) -> Result<(), String> {
        let guard = self.lock();
        guard.conn.execute(
            "INSERT INTO harness_health_events (account_id, provider, recorded_at_secs, kind, value)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            &[
                SqlVal::from(event.account_id.0.as_str()),
                SqlVal::from(event.provider.as_str()),
                SqlVal::from(event.recorded_at_secs),
                SqlVal::from(event.kind.as_str()),
                SqlVal::from(event.value),
            ],
        )?;
        let prune_before = prune_now_secs.saturating_sub(HEALTH_RETENTION_SECS);
        if prune_before > 0 {
            let _ = guard.conn.execute(
                "DELETE FROM harness_health_events WHERE recorded_at_secs < ?1",
                &[SqlVal::from(prune_before)],
            );
        }
        self.record_commit();
        Ok(())
    }

    /// Records one harness health or quota-yield event and prunes stale rows older than 30 days.
    pub fn record_harness_health_event(&self, event: &HarnessHealthEvent) -> Result<(), String> {
        self.record_harness_health_event_at(event, event.recorded_at_secs)
    }

    /// Loads the newest harness health events recorded at or after `since_secs` in chronological order.
    pub fn load_harness_health_events(
        &self,
        since_secs: u64,
    ) -> Result<Vec<HarnessHealthEvent>, String> {
        let rows = self.read(|conn| {
            conn.query(
                "SELECT account_id, provider, recorded_at_secs, kind, value
                 FROM harness_health_events
                 WHERE recorded_at_secs >= ?1
                 ORDER BY recorded_at_secs DESC, id DESC
                 LIMIT ?2",
                &[
                    SqlVal::from(since_secs),
                    SqlVal::from(MAX_HEALTH_EVENTS_PER_QUERY as i64),
                ],
            )
        })?;
        let mut events: Vec<HarnessHealthEvent> = rows.iter().filter_map(row_to_event).collect();
        events.reverse();
        Ok(events)
    }

    /// Loads the newest harness health events for one harness recorded at or after `since_secs`.
    pub fn load_harness_health_events_for(
        &self,
        account_id: &AccountId,
        since_secs: u64,
    ) -> Result<Vec<HarnessHealthEvent>, String> {
        let rows = self.read(|conn| {
            conn.query(
                "SELECT account_id, provider, recorded_at_secs, kind, value
                 FROM harness_health_events
                 WHERE account_id = ?1 AND recorded_at_secs >= ?2
                 ORDER BY recorded_at_secs DESC, id DESC
                 LIMIT ?3",
                &[
                    SqlVal::from(account_id.0.as_str()),
                    SqlVal::from(since_secs),
                    SqlVal::from(MAX_HEALTH_EVENTS_PER_QUERY as i64),
                ],
            )
        })?;
        let mut events: Vec<HarnessHealthEvent> = rows.iter().filter_map(row_to_event).collect();
        events.reverse();
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [usage.actions]
    #[test]
    fn health_history_keeps_every_subscription() {
        let store = VaporStore::open_in_memory("test-host").unwrap();
        for provider in ProviderKind::ALL {
            let account = AccountId(format!("{}:work", provider.as_str()));
            let event = HarnessHealthEvent {
                account_id: account.clone(),
                provider,
                recorded_at_secs: 10,
                kind: HarnessHealthEventKind::Attempt,
                value: 1,
            };
            store.record_harness_health_event_at(&event, 10).unwrap();
            assert_eq!(
                store.load_harness_health_events_for(&account, 0).unwrap(),
                [event]
            );
        }
    }

    #[test]
    fn records_loads_and_prunes_harness_health_events() {
        let store = VaporStore::open_in_memory("test-host").expect("open store");
        let now = 5_000_000u64;
        let old = HarnessHealthEvent {
            account_id: AccountId("antigravity:a".into()),
            provider: ProviderKind::Antigravity,
            recorded_at_secs: now - HEALTH_RETENTION_SECS - 10,
            kind: HarnessHealthEventKind::Attempt,
            value: 1,
        };
        let recent = HarnessHealthEvent {
            account_id: AccountId("antigravity:a".into()),
            provider: ProviderKind::Antigravity,
            recorded_at_secs: now - 30,
            kind: HarnessHealthEventKind::LatencyMs,
            value: 1_250,
        };
        let other = HarnessHealthEvent {
            account_id: AccountId("claude:work".into()),
            provider: ProviderKind::Claude,
            recorded_at_secs: now,
            kind: HarnessHealthEventKind::EarnedReset,
            value: 1,
        };
        store.record_harness_health_event(&old).expect("insert old");
        store
            .record_harness_health_event(&recent)
            .expect("insert recent");
        store
            .record_harness_health_event(&other)
            .expect("insert other");

        let all = store.load_harness_health_events(0).expect("load all");
        assert_eq!(all.len(), 2);
        assert_eq!(all[0], recent);
        assert_eq!(all[1], other);

        let only_agy = store
            .load_harness_health_events_for(&AccountId("antigravity:a".into()), now - 100)
            .expect("load agy");
        assert_eq!(only_agy, vec![recent]);
    }
}
