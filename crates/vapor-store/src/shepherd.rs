// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Host-local SQLite persistence for courteous session messaging metadata
//! (`session_inbox_meta`) and tracked pull requests (`tracked_prs`).

use vapor_proto::{
    ForgeKind, MessageDeliveryMode, PrFollowupObligation, RevivalPacket, TrackedPrAction,
    TrackedPrKind, TrackedPrRecord,
};

use super::VaporStore;
use crate::sqlite_ffi::{SqlRow, SqlVal, SqliteConn};

/// Upgrades existing v1 `tracked_prs` tables (created before `forge` / `forge_host`
/// columns and the widened `UNIQUE(host, forge, forge_host, repo, pr)` constraint)
/// atomically inside a transaction.
pub(crate) fn migrate(conn: &SqliteConn) -> Result<(), String> {
    let columns = conn.query("PRAGMA table_info(tracked_prs)", &[])?;
    let has_col = |name: &str| columns.iter().any(|row| row.get_string(1) == name);
    if !has_col("forge")
        && let Err(e) = conn
            .exec_batch("ALTER TABLE tracked_prs ADD COLUMN forge TEXT NOT NULL DEFAULT 'github'")
        && !e.contains("duplicate column")
    {
        return Err(e);
    }
    if !has_col("forge_host")
        && let Err(e) = conn
            .exec_batch("ALTER TABLE tracked_prs ADD COLUMN forge_host TEXT NOT NULL DEFAULT ''")
        && !e.contains("duplicate column")
    {
        return Err(e);
    }
    let ddl = conn
        .query(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'tracked_prs'",
            &[],
        )?
        .into_iter()
        .next()
        .map(|row| row.get_string(0))
        .unwrap_or_default();
    if !ddl.contains("UNIQUE(host, forge, forge_host, repo, pr)") {
        conn.with_tx(|tx| {
            tx.exec_batch(
                "CREATE TABLE tracked_prs_v2 (
                    id                      TEXT PRIMARY KEY,
                    host                    TEXT NOT NULL,
                    forge                   TEXT NOT NULL DEFAULT 'github',
                    forge_host              TEXT NOT NULL DEFAULT '',
                    repo                    TEXT NOT NULL,
                    pr                      INTEGER NOT NULL,
                    url                     TEXT NOT NULL,
                    kind                    TEXT NOT NULL,
                    origin_session          TEXT,
                    head_sha                TEXT NOT NULL,
                    is_draft                INTEGER NOT NULL DEFAULT 0,
                    conflicting             INTEGER NOT NULL DEFAULT 0,
                    checks_failed           INTEGER NOT NULL DEFAULT 0,
                    state                   TEXT NOT NULL,
                    last_action             TEXT NOT NULL DEFAULT 'none',
                    last_notified_key       TEXT,
                    last_review_notified_at INTEGER NOT NULL DEFAULT 0,
                    followup_json           TEXT,
                    created_at_secs         INTEGER NOT NULL,
                    updated_at_secs         INTEGER NOT NULL,
                    UNIQUE(host, forge, forge_host, repo, pr)
                );
                INSERT INTO tracked_prs_v2 (
                    id, host, forge, forge_host, repo, pr, url, kind, origin_session,
                    head_sha, is_draft, conflicting, checks_failed, state, last_action,
                    last_notified_key, last_review_notified_at, followup_json,
                    created_at_secs, updated_at_secs
                )
                SELECT
                    id, host, forge, forge_host, repo, pr, url, kind, origin_session,
                    head_sha, is_draft, conflicting, checks_failed, state, last_action,
                    last_notified_key, last_review_notified_at, followup_json,
                    created_at_secs, updated_at_secs
                FROM tracked_prs;
                DROP TABLE tracked_prs;
                ALTER TABLE tracked_prs_v2 RENAME TO tracked_prs;
                CREATE INDEX IF NOT EXISTS tracked_prs_host_state
                    ON tracked_prs (host, state, updated_at_secs DESC);",
            )
        })?;
    }
    Ok(())
}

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
        .get_opt_string(16)
        .and_then(|json| serde_json::from_str::<PrFollowupObligation>(&json).ok());
    TrackedPrRecord {
        id: row.get_string(0),
        forge: ForgeKind::parse(&row.get_string(1)).unwrap_or_default(),
        forge_host: row.get_string(2),
        repo: row.get_string(3),
        pr: u64::try_from(row.get_i64(4)).unwrap_or(0),
        url: row.get_string(5),
        kind: TrackedPrKind::parse(&row.get_string(6)).unwrap_or_default(),
        origin_session: row.get_opt_string(7),
        head_sha: row.get_string(8),
        is_draft: row.get_i64(9) != 0,
        conflicting: row.get_i64(10) != 0,
        checks_failed: row.get_i64(11) != 0,
        state: row.get_string(12),
        last_action: TrackedPrAction::parse(&row.get_string(13)).unwrap_or_default(),
        last_notified_key: row.get_opt_string(14),
        last_review_notified_at: u64::try_from(row.get_i64(15)).unwrap_or(0),
        followup,
        created_at_secs: u64::try_from(row.get_i64(17)).unwrap_or(0),
        updated_at_secs: u64::try_from(row.get_i64(18)).unwrap_or(0),
    }
}

const TRACKED_PR_COLS: &str = "id, forge, forge_host, repo, pr, url, kind, origin_session, \
    head_sha, is_draft, conflicting, checks_failed, state, last_action, last_notified_key, \
    last_review_notified_at, followup_json, created_at_secs, updated_at_secs";

/// Called inside the inbox insert transaction, with the line's own key and timestamp.
pub(crate) fn put_inbox_meta(
    conn: &SqliteConn,
    id: &str,
    meta: &InboxMessageMeta,
    now: u64,
) -> Result<(), String> {
    conn.execute(
        "INSERT OR REPLACE INTO session_inbox_meta
         (message_id, from_session, correlation_id, delivery_mode, expects_reply, reply_to_id, created)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        &[
            id.into(),
            meta.from_session
                .clone()
                .map_or(SqlVal::Null, SqlVal::Text),
            meta.correlation_id
                .clone()
                .map_or(SqlVal::Null, SqlVal::Text),
            SqlVal::Text(meta.delivery_mode.as_str().to_owned()),
            SqlVal::Int(i64::from(meta.expects_reply)),
            meta.reply_to_id.clone().map_or(SqlVal::Null, SqlVal::Text),
            now.into(),
        ],
    )?;
    Ok(())
}

pub(crate) fn get_inbox_meta(
    conn: &SqliteConn,
    message_id: &str,
) -> Result<Option<InboxMessageMeta>, String> {
    let rows = conn.query(
        "SELECT message_id, from_session, correlation_id, delivery_mode, expects_reply, reply_to_id, created
         FROM session_inbox_meta WHERE message_id = ?1 LIMIT 1",
        &[message_id.into()],
    )?;
    Ok(rows.first().map(parse_meta_row))
}

impl VaporStore {
    /// [shepherd.disk] Delayed merge receipts, without message text. Match
    /// both the original reader and the extra readers of a shared watch.
    pub fn waiting_merge_receipts(
        &self,
        host: &str,
        through: u64,
        limit: usize,
    ) -> Result<Vec<(String, String, String)>, String> {
        self.read(|conn| {
            let rows = conn.query_cached(
                "SELECT l.id, s.session, s.wrapper_session FROM landings l
                 JOIN landing_sessions s ON s.landing_id=l.id
                 JOIN session_inbox i ON i.id IN ('landing/'||l.id||'/merged',
                                                  'landing/'||l.id||'/merged/to/'||s.session)
                 WHERE l.host=?1 AND l.phase='merged' AND l.next_poll IS NULL AND NOT s.muted
                   AND i.session=s.session AND i.wrapper_session=s.wrapper_session
                   AND i.source='landing' AND i.state IN ('queued','claimed') AND i.outcome IS NULL AND i.created<=?2
                 ORDER BY i.created, i.id LIMIT ?3",
                &[host.into(), through.into(), (limit as u64).into()],
            )?;
            Ok(rows
                .iter()
                .map(|row| (row.get_string(0), row.get_string(1), row.get_string(2)))
                .collect())
        })
    }

    /// Reads messaging v2 metadata for one inbox message id, if stored.
    pub fn inbox_meta_get(&self, message_id: &str) -> Result<Option<InboxMessageMeta>, String> {
        self.read(|conn| get_inbox_meta(conn, message_id))
    }

    /// An older host could accept two questions under one address. Never
    /// guess which sender should receive an answer.
    pub fn inbox_meta_by_correlation(
        &self,
        correlation_id: &str,
    ) -> Result<Option<InboxMessageMeta>, String> {
        self.read(|conn| {
            let rows = conn.query(
                "SELECT message_id, from_session, correlation_id, delivery_mode, expects_reply, reply_to_id, created
                 FROM session_inbox_meta
                 WHERE correlation_id = ?1 AND reply_to_id IS NULL
                 LIMIT 2",
                &[SqlVal::Text(correlation_id.to_owned())],
            )?;
            Ok(match rows.as_slice() {
                [row] => Some(parse_meta_row(row)),
                _ => None,
            })
        })
    }

    /// Inserts or updates a tracked pull/merge request for `(host, forge, forge_host, repo, pr)`
    /// and returns the stored row.
    pub fn tracked_pr_upsert(
        &self,
        host: &str,
        record: &TrackedPrRecord,
    ) -> Result<TrackedPrRecord, String> {
        let guard = self.lock();
        let conn = &guard.conn;
        let repo = record.repo.to_ascii_lowercase();
        let forge_str = record.forge.as_str().to_owned();
        let forge_host = record.forge_host.to_ascii_lowercase();
        let followup_json = record
            .followup
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| format!("failed to serialize followup obligation: {e}"))?;
        let existing = conn.query(
            &format!(
                "SELECT {TRACKED_PR_COLS} FROM tracked_prs
                 WHERE host = ?1 AND forge = ?2 AND forge_host = ?3 AND repo = ?4 AND pr = ?5
                 LIMIT 1"
            ),
            &[
                SqlVal::Text(host.to_owned()),
                SqlVal::Text(forge_str.clone()),
                SqlVal::Text(forge_host.clone()),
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
            // Preserve live sweep state when re-tracking an existing pull request.
            conn.execute(
                "UPDATE tracked_prs
                 SET url = ?2, kind = ?3, origin_session = ?4, followup_json = ?5,
                     updated_at_secs = ?6
                 WHERE id = ?1",
                &[
                    SqlVal::Text(current.id.clone()),
                    SqlVal::Text(record.url.clone()),
                    SqlVal::Text(record.kind.as_str().to_owned()),
                    merged_origin.map_or(SqlVal::Null, SqlVal::Text),
                    merged_followup_json.map_or(SqlVal::Null, SqlVal::Text),
                    SqlVal::Int(i64::try_from(record.updated_at_secs).unwrap_or(i64::MAX)),
                ],
            )?;
            let updated = conn.query(
                &format!("SELECT {TRACKED_PR_COLS} FROM tracked_prs WHERE id = ?1 LIMIT 1"),
                &[SqlVal::Text(current.id)],
            )?;
            self.record_commit();
            return updated
                .first()
                .map(parse_tracked_pr_row)
                .ok_or_else(|| "tracked pull request disappeared after update".to_owned());
        }
        conn.execute(
            "INSERT INTO tracked_prs
             (id, host, forge, forge_host, repo, pr, url, kind, origin_session, head_sha,
              is_draft, conflicting, checks_failed, state, last_action, last_notified_key,
              last_review_notified_at, followup_json, created_at_secs, updated_at_secs)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
            &[
                SqlVal::Text(record.id.clone()),
                SqlVal::Text(host.to_owned()),
                SqlVal::Text(forge_str),
                SqlVal::Text(forge_host),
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
                SqlVal::Int(i64::try_from(record.last_review_notified_at).unwrap_or(i64::MAX)),
                followup_json.map_or(SqlVal::Null, SqlVal::Text),
                SqlVal::Int(i64::try_from(record.created_at_secs).unwrap_or(i64::MAX)),
                SqlVal::Int(i64::try_from(record.updated_at_secs).unwrap_or(i64::MAX)),
            ],
        )?;
        let inserted = conn.query(
            &format!("SELECT {TRACKED_PR_COLS} FROM tracked_prs WHERE id = ?1 LIMIT 1"),
            &[SqlVal::Text(record.id.clone())],
        )?;
        self.record_commit();
        inserted
            .first()
            .map(parse_tracked_pr_row)
            .ok_or_else(|| "tracked pull request disappeared after insert".to_owned())
    }

    /// Inserts a newly discovered pull/merge request only if not yet tracked.
    /// Returns `true` if a new row was inserted, `false` if already tracked (never clobbers).
    pub fn tracked_pr_insert_if_missing(
        &self,
        host: &str,
        record: &TrackedPrRecord,
    ) -> Result<bool, String> {
        let guard = self.lock();
        let conn = &guard.conn;
        let repo = record.repo.to_ascii_lowercase();
        let forge_str = record.forge.as_str().to_owned();
        let forge_host = record.forge_host.to_ascii_lowercase();
        let followup_json = record
            .followup
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| format!("failed to serialize followup obligation: {e}"))?;
        let inserted = conn.execute(
            "INSERT OR IGNORE INTO tracked_prs
             (id, host, forge, forge_host, repo, pr, url, kind, origin_session, head_sha,
              is_draft, conflicting, checks_failed, state, last_action, last_notified_key,
              last_review_notified_at, followup_json, created_at_secs, updated_at_secs)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
            &[
                SqlVal::Text(record.id.clone()),
                SqlVal::Text(host.to_owned()),
                SqlVal::Text(forge_str),
                SqlVal::Text(forge_host),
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
                SqlVal::Int(i64::try_from(record.last_review_notified_at).unwrap_or(i64::MAX)),
                followup_json.map_or(SqlVal::Null, SqlVal::Text),
                SqlVal::Int(i64::try_from(record.created_at_secs).unwrap_or(i64::MAX)),
                SqlVal::Int(i64::try_from(record.updated_at_secs).unwrap_or(i64::MAX)),
            ],
        )?;
        self.record_commit();
        Ok(inserted > 0)
    }

    /// Saves the updated sweep state of an existing tracked pull request by `id`.
    pub fn tracked_pr_save(&self, record: &TrackedPrRecord) -> Result<(), String> {
        let guard = self.lock();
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
                 state = ?6, last_action = ?7, last_notified_key = ?8,
                 last_review_notified_at = ?9, followup_json = ?10, updated_at_secs = ?11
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
                SqlVal::Int(i64::try_from(record.last_review_notified_at).unwrap_or(i64::MAX)),
                followup_json.map_or(SqlVal::Null, SqlVal::Text),
                SqlVal::Int(i64::try_from(record.updated_at_secs).unwrap_or(i64::MAX)),
            ],
        )?;
        self.record_commit();
        Ok(())
    }

    /// [missions.recover] Look up an explicitly linked PR without polling
    /// a forge, advancing a sweep, or dropping results outside the list page.
    pub fn linked_pull_request(
        &self,
        host: &str,
        forge_host: &str,
        repo: &str,
        number: u64,
    ) -> Result<Option<TrackedPrRecord>, String> {
        self.read(|conn| {
            let rows = conn.query_cached(
                &format!(
                    "SELECT {TRACKED_PR_COLS} FROM tracked_prs
                    WHERE host=?1 AND forge='github' AND repo=?3 AND pr=?4
                      AND (forge_host=?2 OR (forge_host='' AND ?2='github.com'))
                    ORDER BY forge_host DESC LIMIT 1"
                ),
                &[host.into(), forge_host.into(), repo.into(), number.into()],
            )?;
            Ok(rows.first().map(parse_tracked_pr_row))
        })
    }

    /// List open pull requests before history, newest updates first in each group.
    pub fn tracked_prs_list(
        &self,
        host: &str,
        limit: usize,
    ) -> Result<Vec<TrackedPrRecord>, String> {
        self.read(|conn| {
            let rows = conn.query(
                &format!(
                    "SELECT {TRACKED_PR_COLS} FROM tracked_prs
                     WHERE host = ?1
                     ORDER BY state='open' DESC, updated_at_secs DESC, created_at_secs DESC, id
                     LIMIT ?2"
                ),
                &[
                    SqlVal::Text(host.to_owned()),
                    SqlVal::Int(i64::try_from(limit).unwrap_or(200)),
                ],
            )?;
            Ok(rows.iter().map(parse_tracked_pr_row).collect())
        })
    }

    /// Select the next batch for the background watcher. Advance even on a
    /// failed forge read, without changing any PR's last observation. The
    /// read-only health check and the person's list never move this cursor.
    pub fn tracked_prs_to_inspect(
        &self,
        host: &str,
        limit: usize,
    ) -> Result<Vec<TrackedPrRecord>, String> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let key = format!("pr_sweep/{host}");
        let guard = self.lock();
        let (batch, advanced) = guard.conn.with_tx(|conn| {
            let rows = conn.query(
                &format!(
                    "SELECT {TRACKED_PR_COLS} FROM tracked_prs
                     WHERE host=?1 AND forge='github' AND
                        (state='open' OR (state='merged' AND CASE WHEN json_valid(followup_json)
                          THEN json_extract(followup_json,'$.triggered_at_secs') IS NULL ELSE 0 END))
                     ORDER BY id <= coalesce((SELECT value FROM _vapor_meta WHERE key=?2),''), id
                     LIMIT ?3"
                ),
                &[
                    host.into(),
                    key.as_str().into(),
                    (limit.saturating_add(1) as u64).into(),
                ],
            )?;
            let advanced = rows.len() > limit;
            if advanced {
                conn.execute(
                    "INSERT OR REPLACE INTO _vapor_meta(key,value) VALUES(?1,?2)",
                    &[key.as_str().into(), rows[limit - 1].text(0).into()],
                )?;
            }
            Ok((
                rows.iter().take(limit).map(parse_tracked_pr_row).collect(),
                advanced,
            ))
        })?;
        if advanced {
            self.record_commit();
        }
        Ok(batch)
    }

    /// Deletes a tracked change request by `id`, full `url`, `group/project!number`
    /// (GitLab), or unambiguous `repo#number` for `host`.
    /// Returns `true` if a row was removed.
    pub fn tracked_pr_delete(&self, host: &str, id_or_ref: &str) -> Result<bool, String> {
        let guard = self.lock();
        let conn = &guard.conn;
        let removed = conn.execute(
            "DELETE FROM tracked_prs WHERE host = ?1 AND (id = ?2 OR url = ?2)",
            &[
                SqlVal::Text(host.to_owned()),
                SqlVal::Text(id_or_ref.to_owned()),
            ],
        )?;
        if removed > 0 {
            self.record_commit();
            return Ok(true);
        }
        if let Some((repo, num)) = id_or_ref.rsplit_once('!')
            && let Ok(pr) = num.parse::<i64>()
            && pr > 0
        {
            let matches = conn.query(
                "SELECT id FROM tracked_prs WHERE host = ?1 AND forge = 'gitlab' AND repo = ?2 AND pr = ?3",
                &[
                    SqlVal::Text(host.to_owned()),
                    SqlVal::Text(repo.to_ascii_lowercase()),
                    SqlVal::Int(pr),
                ],
            )?;
            if matches.len() > 1 {
                return Err(format!(
                    "multiple tracked GitLab merge requests match `{id_or_ref}`; pass the tracked id or full URL"
                ));
            }
            if let Some(row) = matches.first() {
                let by_id = conn.execute(
                    "DELETE FROM tracked_prs WHERE host = ?1 AND id = ?2",
                    &[
                        SqlVal::Text(host.to_owned()),
                        SqlVal::Text(row.get_string(0)),
                    ],
                )?;
                if by_id > 0 {
                    self.record_commit();
                }
                return Ok(by_id > 0);
            }
            return Ok(false);
        }
        if let Some((repo, num)) = id_or_ref.rsplit_once('#')
            && let Ok(pr) = num.parse::<i64>()
            && pr > 0
        {
            let repo_lc = repo.to_ascii_lowercase();
            let narrowed_forge = if repo_lc.starts_with('~') {
                Some("sourcehut")
            } else if repo_lc.starts_with('@') {
                Some("tangled")
            } else {
                None
            };
            let matches = match narrowed_forge {
                Some(forge) => conn.query(
                    "SELECT id FROM tracked_prs WHERE host = ?1 AND forge = ?2 AND repo = ?3 AND pr = ?4",
                    &[
                        SqlVal::Text(host.to_owned()),
                        SqlVal::Text(forge.to_owned()),
                        SqlVal::Text(repo_lc),
                        SqlVal::Int(pr),
                    ],
                )?,
                None => conn.query(
                    "SELECT id FROM tracked_prs WHERE host = ?1 AND repo = ?2 AND pr = ?3",
                    &[
                        SqlVal::Text(host.to_owned()),
                        SqlVal::Text(repo_lc),
                        SqlVal::Int(pr),
                    ],
                )?,
            };
            if matches.len() > 1 {
                return Err(format!(
                    "multiple tracked requests match `{id_or_ref}` across forges; pass the tracked id or full URL"
                ));
            }
            if let Some(row) = matches.first() {
                let by_id = conn.execute(
                    "DELETE FROM tracked_prs WHERE host = ?1 AND id = ?2",
                    &[
                        SqlVal::Text(host.to_owned()),
                        SqlVal::Text(row.get_string(0)),
                    ],
                )?;
                if by_id > 0 {
                    self.record_commit();
                }
                return Ok(by_id > 0);
            }
        }
        Ok(false)
    }

    /// Durably stores a [`RevivalPacket`] keyed by `packet.event_key` so background
    /// sweeps never drop revival packets or post-merge follow-up obligations.
    pub fn pr_revival_put(
        &self,
        host: &str,
        packet: &RevivalPacket,
        now: u64,
    ) -> Result<bool, String> {
        let guard = self.lock();
        let conn = &guard.conn;
        let event_key = if packet.event_key.is_empty() {
            format!("revival/{}/{}/{}", packet.repo, packet.pr, now)
        } else {
            packet.event_key.clone()
        };
        let packet_json = serde_json::to_string(packet)
            .map_err(|e| format!("failed to serialize revival packet: {e}"))?;
        let inserted = conn.execute(
            "INSERT OR IGNORE INTO pr_revivals
             (event_key, host, repo, pr, packet_json, created_at_secs, acked_at_secs)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL)",
            &[
                SqlVal::Text(event_key),
                SqlVal::Text(host.to_owned()),
                SqlVal::Text(packet.repo.to_ascii_lowercase()),
                SqlVal::Int(i64::try_from(packet.pr).unwrap_or(i64::MAX)),
                SqlVal::Text(packet_json),
                SqlVal::Int(i64::try_from(now).unwrap_or(i64::MAX)),
            ],
        )?;
        self.record_commit();
        Ok(inserted > 0)
    }

    /// Lists unacknowledged [`RevivalPacket`]s for `host`, oldest first.
    pub fn pr_revivals_list(&self, host: &str, limit: usize) -> Result<Vec<RevivalPacket>, String> {
        Ok(self
            .pr_revivals_with_created(host, limit)?
            .into_iter()
            .map(|(packet, _)| packet)
            .collect())
    }

    /// Lists unacknowledged [`RevivalPacket`]s with their persisted `created_at_secs`, oldest first.
    pub fn pr_revivals_with_created(
        &self,
        host: &str,
        limit: usize,
    ) -> Result<Vec<(RevivalPacket, u64)>, String> {
        self.read(|conn| {
            let rows = conn.query(
                "SELECT packet_json, created_at_secs FROM pr_revivals
                 WHERE host = ?1 AND acked_at_secs IS NULL
                 ORDER BY created_at_secs ASC
                 LIMIT ?2",
                &[
                    SqlVal::Text(host.to_owned()),
                    SqlVal::Int(i64::try_from(limit).unwrap_or(200)),
                ],
            )?;
            Ok(rows
                .iter()
                .filter_map(|row| {
                    let packet = serde_json::from_str::<RevivalPacket>(&row.get_string(0)).ok()?;
                    Some((packet, row.get_u64(1)))
                })
                .collect())
        })
    }

    /// [shepherd.disk] Keep the latest reminder for the current head and
    /// separate post-merge obligations. Leave the delivery queue untouched.
    pub fn pr_revivals_for_sweep(
        &self,
        host: &str,
        limit: usize,
    ) -> Result<Vec<(RevivalPacket, u64)>, String> {
        self.read(|conn| {
            let rows = conn.query(
                "WITH tracked AS MATERIALIZED (
                    SELECT id, url, state, head_sha FROM tracked_prs WHERE host=?1
                 ), pending AS (
                    SELECT event_key, created_at_secs, packet_json,
                           json_extract(packet_json,'$.url') COLLATE NOCASE AS url,
                           json_extract(packet_json,'$.head_sha') AS head,
                           json_extract(packet_json,'$.action')='merged_followup' AS followup
                    FROM pr_revivals WHERE host=?1 AND acked_at_secs IS NULL
                 ), current AS (
                    SELECT p.packet_json, p.created_at_secs, p.event_key,
                           row_number() OVER (PARTITION BY p.url, p.followup
                             ORDER BY p.created_at_secs DESC, p.event_key DESC) AS priority
                    FROM pending p LEFT JOIN tracked t ON p.url=t.url
                    WHERE p.followup OR t.id IS NULL OR
                       (t.state='open' AND (t.head_sha='' OR t.head_sha=p.head))
                 )
                 SELECT packet_json, created_at_secs FROM current WHERE priority=1
                 ORDER BY created_at_secs, event_key LIMIT ?2",
                &[host.into(), (limit as u64).into()],
            )?;
            rows.iter()
                .map(|row| {
                    let packet = serde_json::from_str(row.text(0))
                        .map_err(|_| "Invalid pull request reminder.".to_owned())?;
                    Ok((packet, row.get_u64(1)))
                })
                .collect()
        })
    }

    /// Marks a persisted [`RevivalPacket`] acknowledged by `event_key`.
    pub fn pr_revival_ack(&self, host: &str, event_key: &str, now: u64) -> Result<bool, String> {
        let guard = self.lock();
        let conn = &guard.conn;
        let updated = conn.execute(
            "UPDATE pr_revivals SET acked_at_secs = ?3
             WHERE host = ?1 AND event_key = ?2 AND acked_at_secs IS NULL",
            &[
                SqlVal::Text(host.to_owned()),
                SqlVal::Text(event_key.to_owned()),
                SqlVal::Int(i64::try_from(now).unwrap_or(i64::MAX)),
            ],
        )?;
        self.record_commit();
        Ok(updated > 0)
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
        let put = crate::landings::InboxPut {
            id: &meta.message_id,
            session: "session",
            wrapper_session: "wrapper",
            text: "Which build passed?",
            source: "msg",
        };
        store.inbox_put_with_meta(&put, Some(&meta), 1_000).unwrap();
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
    fn shepherd_pr_rotation_survives_failed_reads_and_keeps_merge_obligations() {
        let store = VaporStore::open_in_memory("host-1").unwrap();
        for n in 1..=7 {
            let mut row = watched(n);
            if n <= 3 {
                row.state = "merged".into();
                if n == 1 {
                    row.followup = None;
                } else if n == 2 {
                    row.followup.as_mut().unwrap().triggered_at_secs = Some(10);
                }
            }
            if n == 4 {
                row.state = "closed".into();
            }
            if n == 5 {
                row.forge = ForgeKind::GitLab;
            }
            store.tracked_pr_upsert("host-1", &row).unwrap();
        }
        store.tracked_pr_upsert("elsewhere", &watched(8)).unwrap();
        let take = || {
            store
                .tracked_prs_to_inspect("host-1", 2)
                .unwrap()
                .into_iter()
                .map(|row| row.pr)
                .collect::<Vec<_>>()
        };
        assert_eq!(take(), [3, 6]);
        // Neither inspection succeeded. The next batch must advance anyway.
        assert_eq!(take(), [7, 3]);
        assert_eq!(take(), [6, 7]);
        assert!(
            store
                .tracked_prs_list("host-1", 10)
                .unwrap()
                .iter()
                .all(|row| row.updated_at_secs == 100)
        );
    }

    // [shepherd.disk]
    #[test]
    fn shepherd_pr_history_cannot_crowd_out_current_heads_or_consume_reminders() {
        let store = VaporStore::open_in_memory("host-1").unwrap();
        for n in 1..=4 {
            let mut row = watched(n);
            row.updated_at_secs = n;
            if n > 2 {
                row.state = "merged".into();
            }
            store.tracked_pr_upsert("host-1", &row).unwrap();
            for attempt in 1..=4 {
                let packet = RevivalPacket {
                    event_key: format!("event-{n}-{attempt}"),
                    forge: row.forge,
                    repo: row.repo.clone(),
                    pr: n,
                    url: row.url.clone(),
                    head_sha: if attempt == 4 {
                        "old".into()
                    } else {
                        row.head_sha.clone()
                    },
                    action: if (n, attempt) == (4, 3) {
                        TrackedPrAction::MergedFollowup
                    } else {
                        TrackedPrAction::ChecksFailed
                    },
                    summary: String::new(),
                    evaluation_prompt: String::new(),
                    origin_session: None,
                };
                store.pr_revival_put("host-1", &packet, attempt).unwrap();
            }
        }
        let rows = store.tracked_prs_list("host-1", 2).unwrap();
        assert_eq!(rows.iter().map(|r| r.pr).collect::<Vec<_>>(), [2, 1]);
        let packets = store.pr_revivals_for_sweep("host-1", 3).unwrap();
        let mut events = packets
            .into_iter()
            .map(|(p, _)| p.event_key)
            .collect::<Vec<_>>();
        events.sort();
        assert_eq!(events, ["event-1-3", "event-2-3", "event-4-3"]);
        assert_eq!(store.pr_revivals_list("host-1", 20).unwrap().len(), 16);
    }

    #[test]
    fn tracked_prs_upsert_save_list_and_delete() {
        let store = VaporStore::open_in_memory("host-1").unwrap();
        let rec = watched(1);
        let stored = store.tracked_pr_upsert("host-1", &rec).unwrap();
        assert_eq!(stored.id, "pr-1");
        assert_eq!(store.tracked_prs_list("host-1", 50).unwrap().len(), 1);
        assert!(store.tracked_pr_delete("host-1", "pr-1").unwrap());
        assert!(store.tracked_prs_list("host-1", 50).unwrap().is_empty());
    }

    fn watched(pr: u64) -> TrackedPrRecord {
        TrackedPrRecord {
            id: format!("pr-{pr}"),
            forge: ForgeKind::GitHub,
            forge_host: String::new(),
            repo: "ystreet/turn-proto".into(),
            pr,
            url: format!("https://github.com/ystreet/turn-proto/pull/{pr}"),
            kind: TrackedPrKind::External,
            origin_session: Some("sess-a".into()),
            head_sha: "e593057".into(),
            is_draft: false,
            conflicting: false,
            checks_failed: false,
            state: "open".into(),
            last_action: TrackedPrAction::None,
            last_notified_key: None,
            last_review_notified_at: 0,
            followup: Some(PrFollowupObligation {
                target_repo: "vaportown/vapor".into(),
                goal: "Bump turn-proto crate".into(),
                context_ref: None,
                triggered_at_secs: None,
            }),
            created_at_secs: 100,
            updated_at_secs: 100,
        }
    }

    #[test]
    fn v1_schema_migrates_unique_constraint_and_isolates_cross_forge_rows() {
        let store = VaporStore::open_in_memory("host-1").unwrap();
        // Simulate a pre-multi-forge v1 tracked_prs table with UNIQUE(host, repo, pr).
        {
            let guard = store.inner.lock().unwrap();
            guard
                .conn
                .exec_batch(
                    "DROP TABLE tracked_prs;
                     CREATE TABLE tracked_prs (
                         id                      TEXT PRIMARY KEY,
                         host                    TEXT NOT NULL,
                         repo                    TEXT NOT NULL,
                         pr                      INTEGER NOT NULL,
                         url                     TEXT NOT NULL,
                         kind                    TEXT NOT NULL,
                         origin_session          TEXT,
                         head_sha                TEXT NOT NULL,
                         is_draft                INTEGER NOT NULL DEFAULT 0,
                         conflicting             INTEGER NOT NULL DEFAULT 0,
                         checks_failed           INTEGER NOT NULL DEFAULT 0,
                         state                   TEXT NOT NULL,
                         last_action             TEXT NOT NULL DEFAULT 'none',
                         last_notified_key       TEXT,
                         last_review_notified_at INTEGER NOT NULL DEFAULT 0,
                         followup_json           TEXT,
                         created_at_secs         INTEGER NOT NULL,
                         updated_at_secs         INTEGER NOT NULL,
                         UNIQUE(host, repo, pr)
                     );
                     INSERT INTO tracked_prs (
                         id, host, repo, pr, url, kind, head_sha, state, created_at_secs, updated_at_secs
                     ) VALUES (
                         'pr-gh', 'host-1', 'acme/api', 7,
                         'https://github.com/acme/api/pull/7', 'internal', 'aaa111', 'open', 10, 10
                     );",
                )
                .unwrap();
            migrate(&guard.conn).unwrap();
        }

        // Same repo & pr on GitLab and GHE must coexist with the migrated GitHub row.
        let gl = TrackedPrRecord {
            id: "pr-gl".into(),
            forge: ForgeKind::GitLab,
            forge_host: String::new(),
            repo: "acme/api".into(),
            pr: 7,
            url: "https://gitlab.com/acme/api/-/merge_requests/7".into(),
            kind: TrackedPrKind::Internal,
            origin_session: None,
            head_sha: "bbb222".into(),
            is_draft: false,
            conflicting: false,
            checks_failed: false,
            state: "open".into(),
            last_action: TrackedPrAction::None,
            last_notified_key: None,
            last_review_notified_at: 0,
            followup: None,
            created_at_secs: 20,
            updated_at_secs: 20,
        };
        let ghe = TrackedPrRecord {
            id: "pr-ghe".into(),
            forge: ForgeKind::GitHub,
            forge_host: "git.corp.example".into(),
            url: "https://git.corp.example/acme/api/pull/7".into(),
            ..gl.clone()
        };
        store.tracked_pr_upsert("host-1", &gl).unwrap();
        store.tracked_pr_upsert("host-1", &ghe).unwrap();
        assert_eq!(store.tracked_prs_list("host-1", 50).unwrap().len(), 3);

        // Ambiguous shorthand must error instead of deleting across forges.
        assert!(store.tracked_pr_delete("host-1", "acme/api#7").is_err());
        // GitLab `!` shorthand removes ONLY the GitLab row.
        assert!(store.tracked_pr_delete("host-1", "acme/api!7").unwrap());
        assert_eq!(store.tracked_prs_list("host-1", 50).unwrap().len(), 2);
        // Deleting by full URL removes ONLY the GHE row.
        assert!(
            store
                .tracked_pr_delete("host-1", "https://git.corp.example/acme/api/pull/7")
                .unwrap()
        );
        let remaining = store.tracked_prs_list("host-1", 50).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, "pr-gh");
    }
}
