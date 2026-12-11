// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Host-local SQLite persistence for courteous session messaging metadata
//! (`session_inbox_meta`) and tracked pull requests (`tracked_prs`).

use vapor_proto::{
    MessageDeliveryMode, PrFollowupObligation, TrackedPrAction, TrackedPrKind, TrackedPrRecord,
};

use super::VaporStore;
use crate::sqlite_ffi::{SqlRow, SqlVal};

/// Courteous delivery and correlation metadata attached to a `session_inbox` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxMessageMeta {
    pub message_id: String,
    pub from_session: Option<String>,
    pub correlation_id: Option<String>,
    pub delivery_mode: MessageDeliveryMode,
    pub expects_reply: bool,
    pub reply_to_id: Option<String>,
    pub created: u64,
}

impl Default for InboxMessageMeta {
    fn default() -> Self {
        Self {
            message_id: String::new(),
            from_session: None,
            correlation_id: None,
            delivery_mode: MessageDeliveryMode::MainTurn,
            expects_reply: false,
            reply_to_id: None,
            created: 0,
        }
    }
}

/// Retention for `session_inbox_meta` rows (matches `INBOX_KEEP_SECS`).
const META_KEEP_SECS: u64 = 7 * 24 * 60 * 60;

fn parse_meta_row(row: &SqlRow) -> InboxMessageMeta {
    InboxMessageMeta {
        message_id: row.get_string(0),
        from_session: row.get_opt_string(1),
        correlation_id: row.get_opt_string(2),
        delivery_mode: MessageDeliveryMode::parse(&row.get_string(3)).unwrap_or_default(),
        expects_reply: row.get_i64(4) != 0,
        reply_to_id: row.get_opt_string(5),
        created: u64::try_from(row.get_i64(6)).unwrap_or(0),
    }
}

fn parse_tracked_pr_row(row: &SqlRow) -> TrackedPrRecord {
    let followup = row
        .get_opt_string(13)
        .and_then(|json| serde_json::from_str::<PrFollowupObligation>(&json).ok());
    TrackedPrRecord {
        id: row.get_string(0),
        repo: row.get_string(1),
        pr: u64::try_from(row.get_i64(2)).unwrap_or(0),
        url: row.get_string(3),
        kind: TrackedPrKind::parse(&row.get_string(4)).unwrap_or_default(),
        origin_session: row.get_opt_string(5),
        head_sha: row.get_string(6),
        is_draft: row.get_i64(7) != 0,
        conflicting: row.get_i64(8) != 0,
        checks_failed: row.get_i64(9) != 0,
        state: row.get_string(10),
        last_action: TrackedPrAction::parse(&row.get_string(11)).unwrap_or_default(),
        last_notified_key: row.get_opt_string(12),
        followup,
        created_at_secs: u64::try_from(row.get_i64(14)).unwrap_or(0),
        updated_at_secs: u64::try_from(row.get_i64(15)).unwrap_or(0),
    }
}

const TRACKED_PR_COLS: &str = "id, repo, pr, url, kind, origin_session, head_sha, is_draft, \
    conflicting, checks_failed, state, last_action, last_notified_key, followup_json, \
    created_at_secs, updated_at_secs";

impl VaporStore {
    /// Persists messaging v2 metadata for an inbox message id and prunes rows older than 7 days.
    pub fn inbox_meta_put(&self, meta: &InboxMessageMeta, now: u64) -> Result<(), String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let conn = &guard.conn;
        let cutoff = i64::try_from(now.saturating_sub(META_KEEP_SECS)).unwrap_or(0);
        conn.execute(
            "DELETE FROM session_inbox_meta WHERE created < ?1",
            &[SqlVal::Int(cutoff)],
        )?;
        conn.execute(
            "INSERT OR REPLACE INTO session_inbox_meta
             (message_id, from_session, correlation_id, delivery_mode, expects_reply, reply_to_id, created)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            &[
                SqlVal::Text(meta.message_id.clone()),
                meta.from_session
                    .clone()
                    .map_or(SqlVal::Null, SqlVal::Text),
                meta.correlation_id
                    .clone()
                    .map_or(SqlVal::Null, SqlVal::Text),
                SqlVal::Text(meta.delivery_mode.as_str().to_owned()),
                SqlVal::Int(i64::from(meta.expects_reply)),
                meta.reply_to_id.clone().map_or(SqlVal::Null, SqlVal::Text),
                SqlVal::Int(i64::try_from(meta.created).unwrap_or(i64::MAX)),
            ],
        )?;
        Ok(())
    }

    /// Reads messaging v2 metadata for one inbox message id, if stored.
    pub fn inbox_meta_get(&self, message_id: &str) -> Result<Option<InboxMessageMeta>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let conn = &guard.conn;
        let rows = conn.query(
            "SELECT message_id, from_session, correlation_id, delivery_mode, expects_reply, reply_to_id, created
             FROM session_inbox_meta WHERE message_id = ?1 LIMIT 1",
            &[SqlVal::Text(message_id.to_owned())],
        )?;
        Ok(rows.first().map(parse_meta_row))
    }

    /// Loads the `MessageDeliveryMode` for every queued/claimed inbox row of
    /// `wrapper_session` in one query, avoiding nested store locks during claim planning.
    pub fn inbox_meta_modes_for_wrapper(
        &self,
        wrapper_session: &str,
    ) -> Result<std::collections::HashMap<String, MessageDeliveryMode>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let conn = &guard.conn;
        let rows = conn.query(
            "SELECT m.message_id, m.delivery_mode
             FROM session_inbox_meta m
             INNER JOIN session_inbox i ON i.id = m.message_id
             WHERE i.wrapper_session = ?1 AND i.state IN ('queued', 'claimed')",
            &[SqlVal::Text(wrapper_session.to_owned())],
        )?;
        let mut modes = std::collections::HashMap::with_capacity(rows.len());
        for row in rows {
            let id = row.get_string(0);
            let mode = MessageDeliveryMode::parse(&row.get_string(1)).unwrap_or_default();
            modes.insert(id, mode);
        }
        Ok(modes)
    }

    /// Finds the original message metadata for a `correlation_id` (earliest row)
    /// so `POST /v1/messages/{correlation_id}/reply` can route the reply back to `from_session`.
    pub fn inbox_meta_by_correlation(
        &self,
        correlation_id: &str,
    ) -> Result<Option<InboxMessageMeta>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let conn = &guard.conn;
        let rows = conn.query(
            "SELECT message_id, from_session, correlation_id, delivery_mode, expects_reply, reply_to_id, created
             FROM session_inbox_meta
             WHERE correlation_id = ?1 AND reply_to_id IS NULL
             ORDER BY created ASC
             LIMIT 1",
            &[SqlVal::Text(correlation_id.to_owned())],
        )?;
        Ok(rows.first().map(parse_meta_row))
    }

    /// Inserts or updates a tracked pull request for `(host, repo, pr)` and returns the stored row.
    pub fn tracked_pr_upsert(
        &self,
        host: &str,
        record: &TrackedPrRecord,
    ) -> Result<TrackedPrRecord, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let conn = &guard.conn;
        let repo = record.repo.to_ascii_lowercase();
        let followup_json = record
            .followup
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| format!("failed to serialize followup obligation: {e}"))?;
        let existing = conn.query(
            &format!("SELECT {TRACKED_PR_COLS} FROM tracked_prs WHERE host = ?1 AND repo = ?2 AND pr = ?3 LIMIT 1"),
            &[
                SqlVal::Text(host.to_owned()),
                SqlVal::Text(repo.clone()),
                SqlVal::Int(i64::try_from(record.pr).unwrap_or(i64::MAX)),
            ],
        )?;
        if let Some(row) = existing.first() {
            let current = parse_tracked_pr_row(row);
            let merged_origin = record
                .origin_session
                .clone()
                .or(current.origin_session.clone());
            let merged_followup = record.followup.clone().or(current.followup.clone());
            let merged_followup_json = merged_followup
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|e| format!("failed to serialize followup obligation: {e}"))?;
            conn.execute(
                "UPDATE tracked_prs
                 SET url = ?2, kind = ?3, origin_session = ?4, head_sha = ?5, is_draft = ?6,
                     conflicting = ?7, checks_failed = ?8, state = ?9, last_action = ?10,
                     last_notified_key = ?11, followup_json = ?12, updated_at_secs = ?13
                 WHERE id = ?1",
                &[
                    SqlVal::Text(current.id.clone()),
                    SqlVal::Text(record.url.clone()),
                    SqlVal::Text(record.kind.as_str().to_owned()),
                    merged_origin.map_or(SqlVal::Null, SqlVal::Text),
                    SqlVal::Text(if record.head_sha.is_empty() {
                        current.head_sha
                    } else {
                        record.head_sha.clone()
                    }),
                    SqlVal::Int(i64::from(record.is_draft)),
                    SqlVal::Int(i64::from(record.conflicting)),
                    SqlVal::Int(i64::from(record.checks_failed)),
                    SqlVal::Text(record.state.clone()),
                    SqlVal::Text(record.last_action.as_str().to_owned()),
                    record
                        .last_notified_key
                        .clone()
                        .or(current.last_notified_key)
                        .map_or(SqlVal::Null, SqlVal::Text),
                    merged_followup_json.map_or(SqlVal::Null, SqlVal::Text),
                    SqlVal::Int(i64::try_from(record.updated_at_secs).unwrap_or(i64::MAX)),
                ],
            )?;
            let updated = conn.query(
                &format!("SELECT {TRACKED_PR_COLS} FROM tracked_prs WHERE id = ?1 LIMIT 1"),
                &[SqlVal::Text(current.id)],
            )?;
            return updated
                .first()
                .map(parse_tracked_pr_row)
                .ok_or_else(|| "tracked pull request disappeared after update".to_owned());
        }
        conn.execute(
            "INSERT INTO tracked_prs
             (id, host, repo, pr, url, kind, origin_session, head_sha, is_draft, conflicting,
              checks_failed, state, last_action, last_notified_key, followup_json,
              created_at_secs, updated_at_secs)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            &[
                SqlVal::Text(record.id.clone()),
                SqlVal::Text(host.to_owned()),
                SqlVal::Text(repo),
                SqlVal::Int(i64::try_from(record.pr).unwrap_or(i64::MAX)),
                SqlVal::Text(record.url.clone()),
                SqlVal::Text(record.kind.as_str().to_owned()),
                record
                    .origin_session
                    .clone()
                    .map_or(SqlVal::Null, SqlVal::Text),
                SqlVal::Text(record.head_sha.clone()),
                SqlVal::Int(i64::from(record.is_draft)),
                SqlVal::Int(i64::from(record.conflicting)),
                SqlVal::Int(i64::from(record.checks_failed)),
                SqlVal::Text(record.state.clone()),
                SqlVal::Text(record.last_action.as_str().to_owned()),
                record
                    .last_notified_key
                    .clone()
                    .map_or(SqlVal::Null, SqlVal::Text),
                followup_json.map_or(SqlVal::Null, SqlVal::Text),
                SqlVal::Int(i64::try_from(record.created_at_secs).unwrap_or(i64::MAX)),
                SqlVal::Int(i64::try_from(record.updated_at_secs).unwrap_or(i64::MAX)),
            ],
        )?;
        let inserted = conn.query(
            &format!("SELECT {TRACKED_PR_COLS} FROM tracked_prs WHERE id = ?1 LIMIT 1"),
            &[SqlVal::Text(record.id.clone())],
        )?;
        inserted
            .first()
            .map(parse_tracked_pr_row)
            .ok_or_else(|| "tracked pull request disappeared after insert".to_owned())
    }

    /// Saves the updated sweep state of an existing tracked pull request by `id`.
    pub fn tracked_pr_save(&self, record: &TrackedPrRecord) -> Result<(), String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let conn = &guard.conn;
        let followup_json = record
            .followup
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| format!("failed to serialize followup obligation: {e}"))?;
        conn.execute(
            "UPDATE tracked_prs
             SET head_sha = ?2, is_draft = ?3, conflicting = ?4, checks_failed = ?5,
                 state = ?6, last_action = ?7, last_notified_key = ?8, followup_json = ?9,
                 updated_at_secs = ?10
             WHERE id = ?1",
            &[
                SqlVal::Text(record.id.clone()),
                SqlVal::Text(record.head_sha.clone()),
                SqlVal::Int(i64::from(record.is_draft)),
                SqlVal::Int(i64::from(record.conflicting)),
                SqlVal::Int(i64::from(record.checks_failed)),
                SqlVal::Text(record.state.clone()),
                SqlVal::Text(record.last_action.as_str().to_owned()),
                record
                    .last_notified_key
                    .clone()
                    .map_or(SqlVal::Null, SqlVal::Text),
                followup_json.map_or(SqlVal::Null, SqlVal::Text),
                SqlVal::Int(i64::try_from(record.updated_at_secs).unwrap_or(i64::MAX)),
            ],
        )?;
        Ok(())
    }

    /// Lists tracked pull requests for `host`, newest updated first.
    pub fn tracked_prs_list(
        &self,
        host: &str,
        limit: usize,
    ) -> Result<Vec<TrackedPrRecord>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let conn = &guard.conn;
        let rows = conn.query(
            &format!(
                "SELECT {TRACKED_PR_COLS} FROM tracked_prs
                 WHERE host = ?1
                 ORDER BY updated_at_secs DESC, created_at_secs DESC
                 LIMIT ?2"
            ),
            &[
                SqlVal::Text(host.to_owned()),
                SqlVal::Int(i64::try_from(limit).unwrap_or(200)),
            ],
        )?;
        Ok(rows.iter().map(parse_tracked_pr_row).collect())
    }

    /// Deletes a tracked pull request by `id` for `host`. Returns `true` if a row was removed.
    pub fn tracked_pr_delete(&self, host: &str, id: &str) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let conn = &guard.conn;
        let removed = conn.execute(
            "DELETE FROM tracked_prs WHERE host = ?1 AND id = ?2",
            &[SqlVal::Text(host.to_owned()), SqlVal::Text(id.to_owned())],
        )?;
        Ok(removed > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inbox_meta_round_trips_and_resolves_original_correlation() {
        let store = VaporStore::open_in_memory("host-1").unwrap();
        let meta = InboxMessageMeta {
            message_id: "msg/corr-1/1".into(),
            from_session: Some("sess-asker".into()),
            correlation_id: Some("corr-1".into()),
            delivery_mode: MessageDeliveryMode::BtwSideChat,
            expects_reply: true,
            reply_to_id: None,
            created: 1_000,
        };
        store.inbox_meta_put(&meta, 1_000).unwrap();
        assert_eq!(
            store.inbox_meta_get("msg/corr-1/1").unwrap(),
            Some(meta.clone())
        );
        assert_eq!(
            store.inbox_meta_by_correlation("corr-1").unwrap(),
            Some(meta)
        );
    }

    #[test]
    fn tracked_prs_upsert_save_list_and_delete() {
        let store = VaporStore::open_in_memory("host-1").unwrap();
        let rec = TrackedPrRecord {
            id: "pr-1".into(),
            repo: "ystreet/turn-proto".into(),
            pr: 121,
            url: "https://github.com/ystreet/turn-proto/pull/121".into(),
            kind: TrackedPrKind::External,
            origin_session: Some("sess-a".into()),
            head_sha: "e593057".into(),
            is_draft: false,
            conflicting: false,
            checks_failed: false,
            state: "open".into(),
            last_action: TrackedPrAction::None,
            last_notified_key: None,
            followup: Some(PrFollowupObligation {
                target_repo: "vaportown/vapor".into(),
                goal: "Bump turn-proto crate".into(),
                context_ref: None,
                triggered_at_secs: None,
            }),
            created_at_secs: 100,
            updated_at_secs: 100,
        };
        let stored = store.tracked_pr_upsert("host-1", &rec).unwrap();
        assert_eq!(stored.id, "pr-1");
        assert_eq!(store.tracked_prs_list("host-1", 50).unwrap().len(), 1);
        assert!(store.tracked_pr_delete("host-1", "pr-1").unwrap());
        assert!(store.tracked_prs_list("host-1", 50).unwrap().is_empty());
    }
}
