// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Landings and the session inbox in `vapor.db`.
//!
//! A landing is one pull request `vapord` watches until it merges: the row keeps
//! the reducer's state as JSON and when to read the forge next. The inbox holds
//! the one-line messages a session's wrapper claims, types at an empty prompt, and
//! settles.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use vapor_proto::{InboxMessage, InboxSettle, MessageDeliveryMode, MessageResolution};

use super::VaporStore;
use crate::shepherd::InboxMessageMeta;
use crate::sqlite_ffi::{SqlRow, SqlVal, SqliteConn};

/// A claim the wrapper has not settled after this long returns to the queue.
pub const INBOX_CLAIM_SECS: u64 = InboxMessage::LIVE_SECS;
/// Retention for inbox messages other than pending, unread work notices.
pub const INBOX_KEEP_SECS: u64 = 7 * 24 * 60 * 60;
/// The outcome of a message settled untyped because a newer message of the same
/// sender says more.
pub const INBOX_SUPERSEDED: &str = "superseded";
/// The outcome of a message settled untyped because it is no longer true.
pub const INBOX_STALE: &str = "stale";
/// The outcome of a message whose news another message's typed line carried.
pub const INBOX_COALESCED: &str = "coalesced";
/// A wrapper session recorded as asking for its messages is forgotten after this
/// long. The daemon records each one again when it next starts and the session asks.
pub const INBOX_READER_KEEP_SECS: u64 = 90 * 24 * 60 * 60;

const LANDING_COLUMNS: &str = "id, host, repo, pr, url, merge, merge_method, phase, head_sha, \
    merge_sha, state_json, created, updated, next_poll, cancel_requested, merge_event, withdrawals, recall_started, recall_failures, reviewed_head, reviewed_base, queue_warning, queue_published";

/// Bring existing landing and inbox tables up to date without rebuilding them.
/// Another process opening the same file may add it first, between the check and
/// this: the column is there either way.
pub(crate) fn migrate(conn: &SqliteConn) -> Result<(), String> {
    const ADD_WARNING: &str = "ALTER TABLE landings ADD COLUMN queue_warning TEXT";
    let mut legacy_queue = false;
    for column in [
        "ALTER TABLE landings ADD COLUMN reviewed_head TEXT",
        "ALTER TABLE landings ADD COLUMN reviewed_base TEXT",
        "ALTER TABLE landings ADD COLUMN cancel_requested INTEGER",
        "ALTER TABLE landings ADD COLUMN merge_event TEXT DEFAULT NULL",
        "ALTER TABLE landings ADD COLUMN recall_started INTEGER DEFAULT NULL",
        "ALTER TABLE landings ADD COLUMN recall_failures INTEGER NOT NULL DEFAULT 0",
        ADD_WARNING,
        "ALTER TABLE landings ADD COLUMN queue_published INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE landings ADD COLUMN merge_method TEXT NOT NULL DEFAULT 'squash'",
        // The message whose typed line carries this one's news: set while both
        // are claimed, so settling that message settles this one.
        "ALTER TABLE session_inbox ADD COLUMN carrier TEXT",
        // Set when a wrapper resets its conversation (/new or /clear) so earlier
        // in-flight landings keep running without messaging the new conversation.
        "ALTER TABLE landing_sessions ADD COLUMN muted INTEGER NOT NULL DEFAULT 0",
        // A session can leave without withdrawing another caller's request.
        "ALTER TABLE landing_sessions ADD COLUMN wants_merge INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE landing_sessions ADD COLUMN reviewed_through INTEGER NOT NULL DEFAULT 0",
        // A person waiting outside any session also owns a watch.
        "ALTER TABLE landings ADD COLUMN person_watch INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE landings ADD COLUMN person_merge INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE landings ADD COLUMN withdrawals INTEGER NOT NULL DEFAULT 0",
    ] {
        match conn.exec_batch(column) {
            Ok(()) if column == ADD_WARNING => legacy_queue = true,
            Err(err) if err.contains("duplicate column") => {}
            other => other?,
        }
    }
    // [land.commit] Older watches lack a reviewed target. Withdraw once and
    // wake the supervisor to recall any queued merge using its saved receipt.
    // After a rollback, 0.7.85 can change only the shared merge bit. Reconcile
    // the owners after withdrawing unbound requests. An approval granted
    // by an older daemon also retires earlier review warnings.
    conn.exec_batch(
        "UPDATE landings SET merge = 0, withdrawals = withdrawals + 1, next_poll = 0
         WHERE merge AND next_poll IS NOT NULL
           AND (reviewed_head IS NULL OR reviewed_base IS NULL);
         UPDATE landings SET person_merge = 0 WHERE NOT merge AND person_merge;
         UPDATE landing_sessions SET wants_merge = 0 WHERE wants_merge AND landing_id IN (
             SELECT id FROM landings WHERE NOT merge
         );
         UPDATE landings SET person_watch = 1, person_merge = merge
         WHERE next_poll IS NOT NULL AND NOT EXISTS (
             SELECT 1 FROM landing_sessions WHERE landing_id = landings.id
         );
         UPDATE landing_sessions AS reader SET reviewed_through = watch.withdrawals
         FROM landings AS watch
         WHERE reader.landing_id = watch.id AND watch.merge AND watch.next_poll IS NOT NULL
           AND reader.reviewed_through < watch.withdrawals;
         UPDATE landing_sessions SET wants_merge = 1 WHERE landing_id IN (
             SELECT id FROM landings WHERE next_poll IS NOT NULL AND merge
             AND NOT person_merge AND NOT EXISTS (
                 SELECT 1 FROM landing_sessions AS owner
                 WHERE owner.landing_id = landings.id AND owner.wants_merge
             )
         );",
    )?;
    // Import acknowledgments once. During later upgrades the current
    // warning ID takes precedence over detail saved before a queue exit.
    if legacy_queue {
        conn.exec_batch(
            "UPDATE landings AS l SET queue_warning = 'legacy-' || id, queue_published = 1
             WHERE phase = 'merging' AND next_poll IS NOT NULL
               AND CASE WHEN json_valid(state_json) THEN json_extract(state_json, '$.in_merge_queue') END
               AND (EXISTS (SELECT 1 FROM notifications
                            WHERE key = 'landing-queue/' || l.id AND state = 'resolved')
                 OR EXISTS (SELECT 1 FROM session_inbox AS i
                            WHERE i.source = 'landing-queue' AND i.state = 'delivered'
                              AND (i.id = 'landing-queue/' || l.id
                                   OR i.id = 'landing-queue/' || l.id || '/to/' || i.session)));",
        )?;
    }
    // Older daemons could leave an instruction to remove a pull request
    // from the queue after saving a confirmed exit. A missing or failed
    // recall, or an unreadable result, does not establish an exit.
    let warnings = conn.query(
        "SELECT key FROM notifications WHERE key GLOB 'landing-queue/*' AND state <> 'resolved'
         UNION ALL SELECT id FROM session_inbox WHERE id GLOB 'landing-queue/*'
           AND source = 'landing-queue' AND state IN ('queued', 'claimed') AND outcome IS NULL",
        &[],
    )?;
    let ids: std::collections::BTreeSet<_> = warnings
        .iter()
        .filter_map(|row| row.text(0).split('/').nth(1))
        .collect();
    for id in ids {
        if let Some(row) = conn
            .query_cached(
                "SELECT host FROM landings WHERE id = ?1 AND (
               phase IN ('merged', 'advisory') OR
               (phase = 'abandoned' AND CASE WHEN json_valid(state_json)
                 THEN json_extract(state_json, '$.recall') = 'recalled' END))",
                &[id.into()],
            )?
            .first()
        {
            clear_queue_warning(conn, row.text(0), id)?;
        } else {
            // Adopt a pending copy. A subsequent poll can prove the exit
            // even when the previous daemon discarded its merge receipt.
            conn.execute(
                "UPDATE landings SET queue_warning = 'legacy-' || id, queue_published = 1
                 WHERE id = ?1 AND queue_warning IS NULL",
                &[id.into()],
            )?;
        }
    }
    Ok(())
}

fn clear_queue_warning(conn: &SqliteConn, host: &str, id: &str) -> Result<(), String> {
    conn.execute(
        "UPDATE landings SET queue_warning = NULL, queue_published = 0 WHERE id = ?1",
        &[id.into()],
    )?;
    let key = format!("landing-queue/{id}");
    let write = crate::notifications::Write {
        host,
        request_id: None,
        writer: "",
        trust: vapor_events::Trust::Internal,
        now: vapor_events::Timestamp::from_millis(crate::now_ms()),
    };
    // A wrapper can acknowledge a live claim until it expires. Cover both
    // the original unsuffixed key and every copy of this watch's warning.
    conn.execute(
        "UPDATE session_inbox SET outcome = ?2,
           state = CASE WHEN state = 'queued' THEN 'failed' ELSE state END,
           settled_at = CASE WHEN state = 'queued' THEN ?3 END
         WHERE source = 'landing-queue' AND state IN ('queued', 'claimed')
           AND (id = ?1 OR (id >= ?1 || '/' AND id < ?1 || '0'))",
        &[
            key.as_str().into(),
            INBOX_STALE.into(),
            (write.now.millis() / 1000).into(),
        ],
    )?;
    crate::notifications::clear_in(conn, &write, &key)
}

const INBOX_ROWS: &str =
    "SELECT i.id,i.session,i.wrapper_session,i.text,i.source,i.state,i.created,
    i.claimed_at,i.settled_at,i.outcome,m.delivery_mode,m.from_session<>'',
    m.expects_reply AND m.correlation_id IS NULL
    FROM session_inbox i LEFT JOIN session_inbox_meta m ON m.message_id=i.id";

/// Registrations and waiters share this identity until a successful reset.
/// The store holds it weakly, so cancelled requests need no cleanup.
pub struct LandingRecipient {
    record: String,
    wrapper: Option<String>,
    retired: AtomicBool,
}

impl LandingRecipient {
    /// Both the task and the wrapper must still belong to this conversation.
    pub fn matches(&self, record: &str, wrapper: &str) -> bool {
        self.current_record() == Some(record) && self.wrapper.as_deref() == Some(wrapper)
    }

    /// A waiter can finish after reset, but it cannot speak for the reader.
    pub fn current_record(&self) -> Option<&str> {
        (!self.retired.load(Ordering::Acquire)).then_some(self.record.as_str())
    }
}

/// One fallback line saved with the landing step that produced it.
pub struct LandingWaitMessage<'a> {
    pub recipient: &'a LandingRecipient,
    pub key: &'a str,
    pub text: &'a str,
    pub merge_only: bool,
}

/// The unmuted conversations that were registered when a notice was published.
pub type LandingReaders = Vec<Arc<LandingRecipient>>;

/// A notice can cross a reset before the daemon queues it.
pub struct LandingNotice<'a> {
    pub id: &'a str,
    pub readers: &'a [Arc<LandingRecipient>],
}

/// One active recipient for the session list, without any inbox text.
pub struct SessionLanding {
    pub session: String,
    pub repo: String,
    pub pr: u64,
    pub phase: vapor_proto::LandingPhase,
    pub state_json: String,
    pub cancelling: bool,
    pub queued: bool,
}

/// One session record registered on a landing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandingSession {
    /// The session record's id.
    pub session: String,
    /// The wrapper session it ran as when it registered.
    pub wrapper_session: Option<String>,
    pub registered: u64,
    /// Set when the wrapper started a new conversation (`/new` or `/clear`) so
    /// this earlier landing stops messaging that terminal without cancelling.
    pub muted: bool,
    /// Review warnings up to this withdrawal predate a fresh approval or this reader.
    pub reviewed_through: u64,
}

/// The exact commit and destination authorized by a merge request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandingReview {
    pub head: String,
    pub base: String,
}

/// A warning starts with a durable ID. An interrupted delivery retries that ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueWarning {
    pub id: String,
    pub published: bool,
}

/// One stored landing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandingRow {
    pub id: String,
    pub host: String,
    /// `owner/name`.
    pub repo: String,
    pub pr: u64,
    pub url: String,
    /// Whether a caller still authorizes a merge.
    pub merge: bool,
    pub review: Option<LandingReview>,
    /// Wire name of the merge strategy (`squash`, `merge`, or `rebase`).
    pub merge_method: String,
    /// The wire name of the phase.
    pub phase: String,
    pub head_sha: Option<String>,
    /// The head commit a merge was last queued for.
    pub merge_sha: Option<String>,
    /// Only the answer to a successful enable mutation can establish ownership.
    pub merge_event: Option<String>,
    /// The first failed attempt to withdraw the current request.
    pub recall_started: Option<u64>,
    pub recall_failures: u64,
    pub queue_warning: Option<QueueWarning>,
    /// The reducer's state.
    pub state_json: String,
    pub created: u64,
    pub updated: u64,
    /// When to read the forge next. `None` once the landing is over.
    pub next_poll: Option<u64>,
    /// When a cancel was accepted that the daemon has yet to carry out. Kept
    /// here and not in memory, so a daemon started again carries it out.
    pub cancel_requested: Option<u64>,
    /// Changes when a caller leaves an otherwise active landing.
    pub withdrawals: u64,
    /// The registered session records, the newest last.
    pub sessions: Vec<LandingSession>,
}

/// A registration: the landing to create when the pull request has none running.
#[derive(Debug, Clone, Copy)]
pub struct NewLanding<'a> {
    /// The id a created landing takes. A pull request already being landed keeps its own.
    pub id: &'a str,
    pub host: &'a str,
    pub repo: &'a str,
    pub pr: u64,
    pub url: &'a str,
    pub merge: bool,
    /// Wire name of the merge strategy (`squash`, `merge`, or `rebase`).
    pub merge_method: &'a str,
    /// When `true` alongside `merge: true`, upgrades a running watch-only landing
    /// to merge mode and sets its merge strategy in place.
    pub upgrade_merge: bool,
    /// When `true` alongside `merge: false`, joining a running landing leaves its
    /// stored `merge` setting unchanged while still creating a watch-only landing
    /// when none is running.
    pub preserve_merge: bool,
    pub phase: &'a str,
    pub state_json: &'a str,
    /// The session record that asked, and the wrapper session it runs as.
    pub session: Option<(&'a str, Option<&'a str>)>,
}

/// Outcome of [`VaporStore::landing_join_checked`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LandingJoin {
    /// Created or joined the landing.
    Joined(Box<LandingRow>, bool),
    /// The pull request's running landing has a pending cancellation.
    Cancelling,
    /// The same repository and number are active under a different canonical URL.
    DifferentUrl,
    /// A session cannot implicitly upgrade another caller’s watch to a merge.
    ForeignSession,
}

/// Whether a session could leave, and whether to finish cancelling the landing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LandingLeave {
    Forbidden,
    Left,
    Last,
}

/// What one step of a landing leaves to store.
#[derive(Debug, Clone, Copy)]
pub struct LandingSave<'a> {
    pub id: &'a str,
    pub phase: &'a str,
    pub head_sha: Option<&'a str>,
    pub merge_sha: Option<&'a str>,
    pub state_json: &'a str,
    /// `None` ends the landing: it is never due again.
    pub next_poll: Option<u64>,
}

/// The result of queueing a message for one session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Queued {
    /// The message waits for the session's wrapper.
    Queued,
    /// A message was already stored under the key.
    AlreadyQueued,
    /// The recipient is unavailable or its registration was retired.
    NoSession,
}

/// A message to hold for a session.
#[derive(Debug, Clone, Copy)]
pub struct InboxPut<'a> {
    /// The sender's key. A second message under it is dropped.
    pub id: &'a str,
    /// The session record the message is for.
    pub session: &'a str,
    /// The wrapper session that will type it.
    pub wrapper_session: &'a str,
    pub text: &'a str,
    /// Who sent it, such as `landing`.
    pub source: &'a str,
}

/// What to do with the messages that wait for one wrapper session, decided by
/// the caller of [`VaporStore::inbox_claim_with`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InboxPlan {
    /// Messages to settle untyped, each with its outcome. They end `failed`.
    pub drop: Vec<(String, String)>,
    /// The message to hand to the wrapper, if any.
    pub claim: Option<InboxClaim>,
    /// The selected prompt invites the session to open the full messages.
    pub read_batch: bool,
}

/// The message a wrapper session is handed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxClaim {
    pub id: String,
    /// The line to type, which may differ from the stored text: it can carry the
    /// news of other messages too.
    pub text: String,
    /// The other messages whose news `text` carries. They are claimed with `id`,
    /// settled with it as [`INBOX_COALESCED`], and return to the queue with it.
    pub carries: Vec<String>,
}

/// One stored message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxRow {
    pub id: String,
    pub session: String,
    pub wrapper_session: String,
    pub text: String,
    pub source: String,
    /// `queued`, `claimed`, `delivered`, or `failed`. A message settled untyped
    /// is `failed` with [`INBOX_SUPERSEDED`] or [`INBOX_STALE`] as its outcome.
    pub state: String,
    pub created: u64,
    /// When it was last handed to the wrapper. Kept when an unsettled claim
    /// returns to the queue, so a message handed out before is known as such.
    pub claimed_at: Option<u64>,
    pub settled_at: Option<u64>,
    pub outcome: Option<String>,
    /// Read with the text so a concurrent insert cannot turn a side question into a main turn.
    pub delivery_mode: MessageDeliveryMode,
    /// A person's direct message has the same source, but comes without a session.
    pub from_session: bool,
}

impl InboxRow {
    /// [land.commit] The watch and withdrawal key of a request to review again.
    /// A numeric recall key warns that GitHub could not confirm cancellation.
    pub fn review_warning(&self) -> Option<(&str, &str)> {
        if self.source != "landing-recall" {
            return None;
        }
        let (id, key) = self.id.strip_prefix("landing-recall/")?.split_once('/')?;
        Some((id, key.strip_prefix("review-")?))
    }

    /// [missions.limit] Pull request and monitor updates that wait with a
    /// mission worker. A failed cancellation can need attention at any time.
    pub fn is_worker_wake(&self) -> bool {
        matches!(self.source.as_str(), "landing" | "monitor") || self.review_warning().is_some()
    }
}

fn opt_u64(row: &SqlRow, idx: usize) -> Option<u64> {
    row.0
        .get(idx)
        .and_then(SqlVal::as_i64)
        .map(|v| v.max(0) as u64)
}

fn opt(value: Option<u64>) -> SqlVal {
    value.map_or(SqlVal::Null, SqlVal::from)
}

fn opt_text(value: Option<&str>) -> SqlVal {
    value.map_or(SqlVal::Null, SqlVal::from)
}

fn landing_row(conn: &SqliteConn, row: &SqlRow) -> Result<LandingRow, String> {
    let id = row.get_string(0);
    let sessions = conn
        .query(
            "SELECT session, wrapper_session, registered, muted, reviewed_through FROM landing_sessions \
             WHERE landing_id = ?1 ORDER BY registered, session",
            &[id.as_str().into()],
        )?
        .iter()
        .map(|s| LandingSession {
            session: s.get_string(0),
            wrapper_session: s.get_opt_string(1),
            registered: s.get_u64(2),
            muted: s.get_i64(3) != 0,
            reviewed_through: s.get_u64(4),
        })
        .collect();
    Ok(LandingRow {
        id,
        host: row.get_string(1),
        repo: row.get_string(2),
        pr: row.get_u64(3),
        url: row.get_string(4),
        merge: row.get_i64(5) != 0,
        merge_method: row.get_string(6),
        phase: row.get_string(7),
        head_sha: row.get_opt_string(8),
        merge_sha: row.get_opt_string(9),
        state_json: row.get_string(10),
        created: row.get_u64(11),
        updated: row.get_u64(12),
        next_poll: opt_u64(row, 13),
        cancel_requested: opt_u64(row, 14),
        merge_event: row.get_opt_string(15),
        withdrawals: row.get_u64(16),
        recall_started: opt_u64(row, 17),
        recall_failures: row.get_u64(18),
        review: row
            .get_opt_string(19)
            .zip(row.get_opt_string(20))
            .map(|(head, base)| LandingReview { head, base }),
        queue_warning: row.get_opt_string(21).map(|id| QueueWarning {
            id,
            published: row.get_i64(22) != 0,
        }),
        sessions,
    })
}

fn landing_rows(
    conn: &SqliteConn,
    tail: &str,
    params: &[SqlVal],
) -> Result<Vec<LandingRow>, String> {
    conn.query(
        &format!("SELECT {LANDING_COLUMNS} FROM landings {tail}"),
        params,
    )?
    .iter()
    .map(|row| landing_row(conn, row))
    .collect()
}

fn inbox_row(row: &SqlRow) -> InboxRow {
    let id = row.get_string(0);
    // [work.request] Older daemons route the stored source to the mission
    // guard, which withholds every key outside the mission/ namespace.
    // Restore the work sender for both authorization and display.
    let source = match row.text(4) {
        "mission" if id.starts_with("work/") => "work",
        source => source,
    };
    InboxRow {
        id,
        session: row.get_string(1),
        wrapper_session: row.get_string(2),
        text: crate::peers::visible_text(row.text(3), row.get_i64(12) != 0),
        source: source.to_owned(),
        state: row.get_string(5),
        created: row.get_u64(6),
        claimed_at: opt_u64(row, 7),
        settled_at: opt_u64(row, 8),
        outcome: row.get_opt_string(9),
        delivery_mode: row
            .get_opt_string(10)
            .and_then(|mode| MessageDeliveryMode::parse(&mode))
            .unwrap_or_default(),
        from_session: row.get_i64(11) != 0,
    }
}

impl VaporStore {
    /// A person's saved stopping point for this destination on this device.
    pub fn landing_preference(
        &self,
        host: &str,
        repository: &str,
        base: &str,
    ) -> Result<Option<String>, String> {
        Ok(self.lock().conn.query(
            "SELECT preference FROM landing_preferences WHERE host=?1 AND repository_url=?2 AND base=?3",
            &[host.into(), repository.into(), base.into()],
        )?.first().map(|row| row.get_string(0)))
    }

    /// Updating a preference does not start a watch or authorize a merge.
    pub fn set_landing_preference(
        &self,
        host: &str,
        repository: &str,
        base: &str,
        preference: Option<&str>,
    ) -> Result<(), String> {
        let guard = self.lock();
        if let Some(value) = preference {
            guard.conn.execute(
                "INSERT INTO landing_preferences(host, repository_url, base, preference)
                 VALUES(?1,?2,?3,?4) ON CONFLICT(host, repository_url, base)
                 DO UPDATE SET preference=excluded.preference",
                &[host.into(), repository.into(), base.into(), value.into()],
            )?;
        } else {
            guard.conn.execute(
                "DELETE FROM landing_preferences WHERE host=?1 AND repository_url=?2 AND base=?3",
                &[host.into(), repository.into(), base.into()],
            )?;
        }
        self.record_commit();
        Ok(())
    }

    /// Registers a session on the landing of one pull request and returns the
    /// landing with whether it was created.
    ///
    /// A pull request that is being landed keeps its landing: the session joins it,
    /// and it is due at once. A merge needs a request from a current watcher.
    /// The person can turn merging off for everyone without ending the watch.
    /// A landing that is over is replaced by a new one under `new.id`, with only
    /// this session. Messages the old one queued stay, as [`Self::landing_remove`]
    /// leaves them.
    ///
    /// Fails for a running landing with a cancel that waits to be carried out;
    /// [`Self::landing_join`] tells that case apart.
    pub fn landing_register(
        &self,
        new: &NewLanding<'_>,
        now: u64,
    ) -> Result<(LandingRow, bool), String> {
        self.landing_join(new, now)?
            .ok_or_else(|| "the landing of this pull request is being cancelled".to_owned())
    }

    /// [`Self::landing_register`], with `None` and nothing changed when the pull
    /// request's running landing has a cancel that waits to be carried out. The
    /// cancel wins: nothing joins that landing. Decided in the transaction that
    /// registers, so a cancel stored at the same moment is not missed.
    pub fn landing_join(
        &self,
        new: &NewLanding<'_>,
        now: u64,
    ) -> Result<Option<(LandingRow, bool)>, String> {
        match self.landing_join_checked(new, false, now)? {
            LandingJoin::Joined(row, created) => Ok(Some((*row, created))),
            LandingJoin::DifferentUrl => {
                Err("the active landing has a different pull request URL".into())
            }
            LandingJoin::Cancelling | LandingJoin::ForeignSession => Ok(None),
        }
    }

    /// Session callers can join another watch with their own merge request.
    /// Only the person can withdraw everyone's permission at once.
    pub fn landing_join_checked(
        &self,
        new: &NewLanding<'_>,
        session_scoped: bool,
        now: u64,
    ) -> Result<LandingJoin, String> {
        let before = self.landing_for_pr(new.host, new.repo, new.pr)?;
        self.landing_join_after_lookup(new, session_scoped, now, None, before.as_ref(), None)
    }

    /// Capture the conversation before waiting on the forge. The pending
    /// request and its reader share the daemon's store, including across clones.
    #[must_use]
    pub fn landing_recipient(&self, record: &str, wrapper: Option<&str>) -> Arc<LandingRecipient> {
        let mut guard = self.lock();
        Self::recipient(&mut guard.landing_lookups, record, wrapper)
    }

    /// Snapshot the row and the identities together, before publishing the
    /// notice. Read wrapper IDs from a session table already locked by the
    /// caller. The wrapper saved at registration can predate recovery.
    pub fn landing_with_readers<'a>(
        &self,
        id: &str,
        wrapper_for: impl Fn(&str) -> Option<&'a str>,
    ) -> Result<Option<(LandingRow, LandingReaders)>, String> {
        let mut guard = self.lock();
        let Some(row) = landing_rows(&guard.conn, "WHERE id = ?1", &[id.into()])?.pop() else {
            return Ok(None);
        };
        let readers = row
            .sessions
            .iter()
            .filter(|s| !s.muted)
            .filter_map(|s| {
                let wrapper = wrapper_for(&s.session)?;
                Some(Self::recipient(
                    &mut guard.landing_lookups,
                    &s.session,
                    Some(wrapper),
                ))
            })
            .collect();
        Ok(Some((row, readers)))
    }

    fn recipient(
        lookups: &mut Vec<std::sync::Weak<LandingRecipient>>,
        record: &str,
        wrapper: Option<&str>,
    ) -> Arc<LandingRecipient> {
        lookups.retain(|pending| pending.strong_count() != 0);
        if let Some(reader) = lookups
            .iter()
            .filter_map(std::sync::Weak::upgrade)
            .find(|r| r.record == record && r.wrapper.as_deref() == wrapper)
        {
            return reader;
        }
        let reader = Arc::new(LandingRecipient {
            record: record.to_owned(),
            wrapper: wrapper.map(str::to_owned),
            retired: AtomicBool::new(false),
        });
        lookups.push(Arc::downgrade(&reader));
        reader
    }

    /// A reset while the forge was reading the pull request mutes the
    /// registration. A late reply must also leave a fresh registration alone.
    pub fn landing_join_after_lookup(
        &self,
        new: &NewLanding<'_>,
        session_scoped: bool,
        now: u64,
        recipient: Option<Arc<LandingRecipient>>,
        before: Option<&LandingRow>,
        review: Option<&LandingReview>,
    ) -> Result<LandingJoin, String> {
        let guard = self.lock();
        let muted = recipient.is_some_and(|reader| {
            let pending = Arc::downgrade(&reader);
            new.session != Some((reader.record.as_str(), reader.wrapper.as_deref()))
                || !guard
                    .landing_lookups
                    .iter()
                    .any(|entry| entry.ptr_eq(&pending))
        });
        let joined = guard.conn.with_tx(|conn| {
            let key: [SqlVal; 3] = [new.host.into(), new.repo.into(), new.pr.into()];
            let existing = conn.query(
                "SELECT id, next_poll IS NOT NULL, cancel_requested IS NOT NULL, url, merge, person_watch, withdrawals FROM landings \
                 WHERE host = ?1 AND repo = ?2 AND pr = ?3",
                &key,
            )?;
            let running = existing.first().filter(|row| row.get_i64(1) != 0);
            // A registration may join another fresh registration, but must
            // never replace a watch cancelled during its forge lookup.
            let changed = match (before, existing.first()) {
                (Some(old), Some(row)) if old.id == row.text(0) => {
                    old.next_poll.is_some() != running.is_some()
                        || old.withdrawals != row.get_u64(6)
                }
                (Some(old), _) if old.next_poll.is_some() => true,
                (_, Some(row)) => running.is_none() || row.get_u64(6) != 0,
                (_, None) => false,
            };
            if changed {
                return Ok(LandingJoin::Cancelling);
            }
            // The key's host identifies the local machine. Keep that key for
            // rollback, and check the forge here before changing any row.
            if running.is_some_and(|row| row.get_string(3) != new.url) {
                return Ok(LandingJoin::DifferentUrl);
            }
            if running.is_some_and(|row| row.get_i64(2) != 0) {
                return Ok(LandingJoin::Cancelling);
            }
            let (id, created) = match running {
                Some(row) => {
                    let id = row.get_string(0);
                    let mut shared = false;
                    if session_scoped {
                        let Some((caller, _)) = new.session else {
                            return Ok(LandingJoin::ForeignSession);
                        };
                        let owners = conn.query(
                            "SELECT session FROM landing_sessions WHERE landing_id = ?1",
                            &[id.as_str().into()],
                        )?;
                        let owns = owners.iter().any(|s| s.get_string(0) == caller);
                        // Everyone may watch. Changing another caller's watch
                        // to a merge requires an explicit request.
                        if !owns && new.merge && row.get_i64(4) == 0 && !new.upgrade_merge {
                            return Ok(LandingJoin::ForeignSession);
                        }
                        shared = row.get_i64(5) != 0 || owners.iter().any(|s| s.get_string(0) != caller);
                    }
                    if shared && row.get_i64(4) != 0 {
                        // A co-owner cannot change the chosen strategy or turn off another merge.
                        conn.execute("UPDATE landings SET updated = ?2, next_poll = ?2 WHERE id = ?1",
                            &[id.as_str().into(), now.into()])?;
                    } else if new.upgrade_merge && new.merge {
                        conn.execute(
                            "UPDATE landings SET merge = 1, merge_method = ?2, updated = ?3, \
                             next_poll = ?3 WHERE id = ?1",
                            &[id.as_str().into(), new.merge_method.into(), now.into()],
                        )?;
                        // [land.commit] Retire earlier warnings for every reader,
                        // even if the owner switches back to watching before delivery.
                        conn.execute(
                            "UPDATE landing_sessions SET reviewed_through = ?2 WHERE landing_id = ?1",
                            &[id.as_str().into(), row.get_u64(6).into()],
                        )?;
                    } else if !new.merge && new.preserve_merge {
                        conn.execute(
                            "UPDATE landings SET updated = ?2, next_poll = ?2 \
                             WHERE id = ?1",
                            &[id.as_str().into(), now.into()],
                        )?;
                    } else if !new.merge {
                        conn.execute(
                            "UPDATE landings SET merge = 0, updated = ?2, next_poll = ?2 \
                             WHERE id = ?1",
                            &[id.as_str().into(), now.into()],
                        )?;
                    } else {
                        conn.execute(
                            "UPDATE landings SET merge = MIN(merge, ?2), \
                             merge_method = CASE WHEN ?3 != 'squash' THEN ?3 ELSE merge_method END, \
                             updated = ?4, next_poll = ?4 WHERE id = ?1",
                            &[
                                id.as_str().into(),
                                new.merge.into(),
                                new.merge_method.into(),
                                now.into(),
                            ],
                        )?;
                    }
                    (id, false)
                }
                None => {
                    if let Some(over) = existing.first() {
                        let old = over.get_string(0);
                        conn.execute(
                            "DELETE FROM landing_sessions WHERE landing_id = ?1",
                            &[old.as_str().into()],
                        )?;
                        conn.execute("DELETE FROM landings WHERE id = ?1", &[old.into()])?;
                    }
                    conn.execute(
                        "INSERT INTO landings (id, host, repo, pr, url, merge, merge_method, \
                         phase, state_json, created, updated, next_poll) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10, ?10)",
                        &[
                            new.id.into(),
                            new.host.into(),
                            new.repo.into(),
                            new.pr.into(),
                            new.url.into(),
                            new.merge.into(),
                            new.merge_method.into(),
                            new.phase.into(),
                            new.state_json.into(),
                            now.into(),
                        ],
                    )?;
                    (new.id.to_owned(), true)
                }
            };
            let params = [id.as_str().into()];
            if let Some(review) = review && new.merge {
                // A fresh approval on a different target cannot renew any other caller's.
                let changed = conn.execute(
                    "UPDATE landings SET reviewed_head=?2, reviewed_base=?3, person_merge=0
                     WHERE id=?1 AND merge AND (reviewed_head IS NOT ?2 OR reviewed_base IS NOT ?3)",
                    &[id.as_str().into(), review.head.as_str().into(), review.base.as_str().into()])?;
                if changed != 0 {
                    conn.execute("UPDATE landing_sessions SET wants_merge=0 WHERE landing_id=?1", &params)?;
                }
            }
            if !new.merge && !new.preserve_merge && !session_scoped {
                conn.execute("UPDATE landing_sessions SET wants_merge = 0 WHERE landing_id = ?1", &params)?;
                conn.execute("UPDATE landings SET person_merge = 0 WHERE id = ?1", &params)?;
            }
            if let Some((session, wrapper)) = new.session {
                conn.execute(
                    "INSERT INTO landing_sessions (landing_id, session, wrapper_session, registered, muted, wants_merge, reviewed_through)
                     SELECT ?1, ?2, ?3, ?4, ?5, ?6 AND merge, withdrawals FROM landings WHERE id = ?1
                     ON CONFLICT(landing_id, session) DO UPDATE SET
                     wrapper_session = excluded.wrapper_session, registered = excluded.registered, muted = 0,
                     reviewed_through = CASE WHEN muted THEN excluded.reviewed_through ELSE reviewed_through END,
                     wants_merge = CASE WHEN ?7 THEN wants_merge ELSE excluded.wants_merge END
                     WHERE excluded.muted = 0",
                    &[id.as_str().into(), session.into(), opt_text(wrapper), now.into(), muted.into(),
                        new.merge.into(), new.preserve_merge.into()],
                )?;
                if session_scoped && !new.merge && !new.preserve_merge {
                    Self::retain_merge(conn, &id, now)?;
                }
            } else {
                conn.execute("UPDATE landings SET person_watch = 1,
                    person_merge = person_merge OR (merge AND ?2) WHERE id = ?1",
                    &[id.as_str().into(), new.merge.into()])?;
            }
            let row = landing_rows(conn, "WHERE id = ?1", &[id.into()])?
                .pop()
                .ok_or("the registered landing is missing")?;
            Ok(LandingJoin::Joined(Box::new(row), created))
        })?;
        self.record_commit();
        Ok(joined)
    }

    /// On startup, bring forward watches this build can no longer poll.
    /// Leave the retry schedules of all other watches alone.
    pub fn landing_wake_where(
        &self,
        host: &str,
        now: u64,
        wake: impl Fn(&str) -> bool,
    ) -> Result<(), String> {
        self.write_tx(|conn| {
            let future = conn.query(
                "SELECT id, url FROM landings WHERE host = ?1 AND next_poll > ?2",
                &[host.into(), now.into()],
            )?;
            for row in future {
                if wake(row.text(1)) {
                    conn.execute(
                        "UPDATE landings SET next_poll = ?2 WHERE id = ?1",
                        &[row.text(0).into(), now.into()],
                    )?;
                }
            }
            Ok(())
        })
    }

    /// The landings of `host` whose next poll is at or before `now`, the longest
    /// overdue first, at most `limit`.
    pub fn landing_due(
        &self,
        host: &str,
        now: u64,
        limit: usize,
    ) -> Result<Vec<LandingRow>, String> {
        self.read(|conn| {
            conn.with_snapshot(|conn| {
                landing_rows(
                    conn,
                    "WHERE host = ?1 AND next_poll IS NOT NULL AND next_poll <= ?2 \
                     ORDER BY next_poll, id LIMIT ?3",
                    &[host.into(), now.into(), (limit as u64).into()],
                )
            })
        })
    }

    /// Stores what a step left. Returns `false` when the landing is gone.
    pub fn landing_save(&self, save: &LandingSave<'_>, now: u64) -> Result<bool, String> {
        self.landing_save_with_waiters(save, now, 0, &[])
    }

    /// A step that remembers a notification must also leave its fallback
    /// somewhere durable. A reset and a session leaving use this same lock.
    pub fn landing_save_with_waiters(
        &self,
        save: &LandingSave<'_>,
        now: u64,
        seq: u64,
        waiting: &[LandingWaitMessage<'_>],
    ) -> Result<bool, String> {
        self.write_tx(|conn| {
            // A withdrawal can arrive while GitHub is enabling auto-merge.
            // Do not postpone it when the in-flight step saves its receipt.
            let changed = conn.execute(
                "UPDATE landings SET phase = ?2, head_sha = ?3, merge_sha = ?4, state_json = ?5, \
                 next_poll = CASE WHEN ?6 IS NOT NULL AND NOT merge AND ?4 IS NOT NULL
                                  THEN ?7 ELSE ?6 END, updated = ?7,
                 merge_event = CASE WHEN merge_sha = ?4 THEN merge_event END,
                 recall_started = CASE WHEN merge_sha IS ?4 THEN recall_started END,
                 recall_failures = CASE WHEN merge_sha IS ?4 THEN recall_failures ELSE 0 END WHERE id = ?1",
                &[
                    save.id.into(),
                    save.phase.into(),
                    opt_text(save.head_sha),
                    opt_text(save.merge_sha),
                    save.state_json.into(),
                    opt(save.next_poll),
                    now.into(),
                ],
            )?;
            if changed == 0 {
                return Ok(false);
            }
            for message in waiting {
                let reader = message.recipient;
                let (Some(record), Some(wrapper)) =
                    (reader.current_record(), reader.wrapper.as_deref())
                else {
                    continue;
                };
                conn.execute(
                    "INSERT INTO landing_wait_messages
                     (host, landing_id, session, wrapper_session, message_id, text, seq, merge_only, created)
                     SELECT host, id, ?2, ?3, ?4, ?5, ?6, ?7, ?8 FROM landings
                     WHERE id = ?1 AND EXISTS (SELECT 1 FROM landing_sessions
                         WHERE landing_id = ?1 AND session = ?2 AND muted = 0)
                     ON CONFLICT(landing_id, session, message_id) DO NOTHING",
                    &[
                        save.id.into(),
                        record.into(),
                        wrapper.into(),
                        message.key.into(),
                        message.text.into(),
                        seq.into(),
                        message.merge_only.into(),
                        now.into(),
                    ],
                )?;
            }
            Ok(true)
        })
    }

    /// Retire only the lines covered by this recipient's reply.
    pub fn landing_ack_waiter(
        &self,
        id: &str,
        recipient: &LandingRecipient,
        seq: u64,
        want_merge: bool,
    ) -> Result<(), String> {
        let guard = self.lock();
        if let (Some(record), Some(wrapper)) =
            (recipient.current_record(), recipient.wrapper.as_deref())
        {
            guard.conn.execute(
                "DELETE FROM landing_wait_messages WHERE landing_id = ?1 AND session = ?2
                 AND wrapper_session = ?3 AND seq <= ?4 AND (merge_only = 0 OR ?5)",
                &[
                    id.into(),
                    record.into(),
                    wrapper.into(),
                    seq.into(),
                    want_merge.into(),
                ],
            )?;
            self.record_commit();
        }
        Ok(())
    }

    /// Move unclaimed lines to the ordinary inbox atomically. The caller
    /// holds the waiter lock, so a concurrent acknowledgment cannot race this.
    pub fn landing_release_waiters(
        &self,
        host: &str,
        mut held: impl FnMut(&str, &str, &str, u64) -> bool,
    ) -> Result<(), String> {
        self.write_tx(|conn| {
            let pending = conn.query(
                "SELECT rowid, landing_id, session, wrapper_session, seq, message_id
                 FROM landing_wait_messages WHERE host = ?1 ORDER BY rowid",
                &[host.into()],
            )?;
            for row in pending {
                let record = row.text(2);
                if held(row.text(1), record, row.text(3), row.get_u64(4)) {
                    continue;
                }
                let key = Self::landing_message_id(conn, row.text(5), record)?;
                let rowid = row.get_u64(0);
                conn.execute(
                    "INSERT INTO session_inbox
                     (id, session, wrapper_session, text, source, state, created)
                     SELECT ?2, session, wrapper_session, text, 'landing', 'queued', created
                     FROM landing_wait_messages WHERE rowid = ?1 ON CONFLICT(id) DO NOTHING",
                    &[rowid.into(), key.into()],
                )?;
                conn.execute(
                    "DELETE FROM landing_wait_messages WHERE rowid = ?1",
                    &[rowid.into()],
                )?;
            }
            Ok(())
        })
    }

    fn retain_merge(conn: &SqliteConn, id: &str, now: u64) -> Result<(), String> {
        conn.execute(
            "UPDATE landings SET updated = ?2, next_poll = ?2, merge = 0
            WHERE id = ?1 AND next_poll IS NOT NULL AND merge AND NOT person_merge AND NOT EXISTS (
                SELECT 1 FROM landing_sessions WHERE landing_id = ?1 AND wants_merge
            )",
            &[id.into(), now.into()],
        )?;
        Ok(())
    }

    /// Check membership and decide whether this is the last caller in one
    /// transaction. A reset mutes messages but leaves the session free to cancel.
    /// A join racing the last cancellation sees the cancel.
    pub fn landing_leave(&self, id: &str, record: &str, now: u64) -> Result<LandingLeave, String> {
        self.write_tx(|conn| {
            let key = [id.into(), record.into()];
            let rows = conn.query(
                "SELECT next_poll IS NOT NULL AND (person_watch OR EXISTS (
                SELECT 1 FROM landing_sessions WHERE landing_id = ?1 AND session != ?2
            )) FROM landings WHERE id = ?1 AND EXISTS (
                SELECT 1 FROM landing_sessions WHERE landing_id = ?1 AND session = ?2
            )",
                &key,
            )?;
            let Some(row) = rows.first() else {
                return Ok(LandingLeave::Forbidden);
            };
            if row.get_i64(0) == 0 {
                conn.execute(
                    "UPDATE landings SET cancel_requested = COALESCE(cancel_requested, ?2),
                    next_poll = ?2 WHERE id = ?1 AND next_poll IS NOT NULL",
                    &[id.into(), now.into()],
                )?;
                return Ok(LandingLeave::Last);
            }
            conn.execute(
                "DELETE FROM landing_wait_messages WHERE landing_id = ?1 AND session = ?2",
                &key,
            )?;
            conn.execute(
                "DELETE FROM landing_sessions WHERE landing_id = ?1 AND session = ?2",
                &key,
            )?;
            conn.execute(
                "UPDATE landings SET withdrawals = withdrawals + 1 WHERE id = ?1",
                &[id.into()],
            )?;
            conn.execute(
                "UPDATE session_inbox SET state = 'failed', outcome = ?4, settled_at = ?3
                WHERE session = ?2 AND source = 'landing' AND state = 'queued'
                AND id >= 'landing/' || ?1 || '/' AND id < 'landing/' || ?1 || '0'",
                &[id.into(), record.into(), now.into(), INBOX_STALE.into()],
            )?;
            Self::retain_merge(conn, id, now)?;
            Ok(LandingLeave::Left)
        })
    }

    /// Drop requests tied to a superseded review, preserving watches and any
    /// auto-merge receipt so the supervisor can attempt withdrawal after a restart.
    /// Return this withdrawal's number before another reader can leave or reapprove.
    pub fn landing_revoke_review(
        &self,
        id: &str,
        review: &LandingReview,
        now: u64,
    ) -> Result<Option<u64>, String> {
        let guard = self.lock();
        let revoked = guard.conn.with_tx(|conn| {
            let changed = conn.query(
                "UPDATE landings SET merge=0, person_merge=0, withdrawals=withdrawals+1,
                 updated=?4, next_poll=?4
                 WHERE id=?1 AND merge AND reviewed_head=?2 AND reviewed_base=?3
                 AND cancel_requested IS NULL AND next_poll IS NOT NULL RETURNING withdrawals",
                &[
                    id.into(),
                    review.head.as_str().into(),
                    review.base.as_str().into(),
                    now.into(),
                ],
            )?;
            let Some(row) = changed.first() else {
                return Ok(None);
            };
            conn.execute(
                "UPDATE landing_sessions SET wants_merge=0 WHERE landing_id=?1",
                &[id.into()],
            )?;
            Ok(Some(row.get_u64(0)))
        })?;
        self.record_commit();
        Ok(revoked)
    }

    /// A session can withdraw its request after the last read of the forge.
    pub fn landing_begin_merge(
        &self,
        id: &str,
        sha: &str,
        base: Option<&str>,
    ) -> Result<bool, String> {
        let guard = self.lock();
        let changed = guard.conn.execute(
            "UPDATE landings SET merge_sha = ?2, merge_event = NULL, recall_started = NULL, recall_failures = 0 WHERE id = ?1
            AND merge = 1 AND next_poll IS NOT NULL AND cancel_requested IS NULL
            AND reviewed_head = ?2 AND reviewed_base = ?3",
            &[id.into(), sha.into(), opt_text(base)],
        )?;
        self.record_commit();
        Ok(changed != 0)
    }

    /// Save the receipt before the rest of the step, including when a
    /// cancellation arrived while the forge was answering.
    pub fn landing_confirm_merge(&self, id: &str, sha: &str, event: &str) -> Result<(), String> {
        let guard = self.lock();
        guard.conn.execute(
            "UPDATE landings SET merge_event = ?3 WHERE id = ?1 AND merge_sha = ?2 AND next_poll IS NOT NULL",
            &[id.into(), sha.into(), event.into()],
        )?;
        self.record_commit();
        Ok(())
    }

    /// Records a cancel of a running landing for the daemon to carry out, and
    /// makes the landing due at `now`. Returns `false` for a landing that is over
    /// or gone. [`Self::landing_save`] leaves the record alone, so a step that is
    /// stored while the cancel waits does not lose it.
    pub fn landing_cancel(&self, id: &str, now: u64) -> Result<bool, String> {
        let guard = self.lock();
        let changed = guard.conn.execute(
            "UPDATE landings SET cancel_requested = COALESCE(cancel_requested, ?2), \
             next_poll = ?2 WHERE id = ?1 AND next_poll IS NOT NULL",
            &[id.into(), now.into()],
        )?;
        self.record_commit();
        Ok(changed > 0)
    }

    /// Records the head commit a merge is about to be queued for, or was last
    /// queued for, apart from a step. Returns `false` when the landing is gone.
    pub fn landing_merge_sha(&self, id: &str, merge_sha: Option<&str>) -> Result<bool, String> {
        let guard = self.lock();
        let changed = guard.conn.execute(
            "UPDATE landings SET merge_sha = ?2, merge_event = NULL, recall_started = NULL, recall_failures = 0 WHERE id = ?1",
            &[id.into(), opt_text(merge_sha)],
        )?;
        self.record_commit();
        Ok(changed > 0)
    }

    /// [land.commit] Remember the warning before the first inbox write.
    /// Polls and approvals during one queue entry share its ID.
    pub fn landing_begin_queue_warning(&self, id: &str) -> Result<String, String> {
        let warning = crate::notifications::fresh_id()?;
        self.write_tx(|conn| {
            conn.query(
                "UPDATE landings SET queue_warning = coalesce(queue_warning, ?2)
                 WHERE id = ?1 AND next_poll IS NOT NULL RETURNING queue_warning",
                &[id.into(), warning.as_str().into()],
            )?
            .first()
            .map(|row| row.get_string(0))
            .ok_or_else(|| "The watch ended.".to_owned())
        })
    }

    /// Only the current entry can accept a publication receipt.
    pub fn landing_queue_published(&self, id: &str, warning: &str) -> Result<(), String> {
        self.write_tx(|conn| {
            conn.execute(
                "UPDATE landings SET queue_published = 1 WHERE id = ?1 AND queue_warning = ?2",
                &[id.into(), warning.into()],
            )?;
            Ok(())
        })
    }

    /// GitHub confirmed an exit. Retire the marker, pending messages, and
    /// the person's fallback together, even before the next landing save.
    pub fn landing_clear_queue_warning(&self, id: &str, warning: &str) -> Result<(), String> {
        self.write_tx(|conn| {
            if !conn
                .query_cached(
                    "SELECT 1 FROM landings WHERE id = ?1 AND queue_warning = ?2",
                    &[id.into(), warning.into()],
                )?
                .is_empty()
            {
                clear_queue_warning(conn, &self.device.host, id)?;
            }
            Ok(())
        })
    }

    /// Count only failed attempts, including those before a restart.
    pub fn landing_recall_failed(&self, id: &str, now: u64) -> Result<(), String> {
        self.lock().conn.execute(
            "UPDATE landings SET recall_started = COALESCE(recall_started, ?2),
             recall_failures = recall_failures + 1 WHERE id = ?1
             AND next_poll IS NOT NULL",
            &[id.into(), now.into()],
        )?;
        self.record_commit();
        Ok(())
    }

    /// Back off after an error without rewriting the receipt or a
    /// cancellation that arrived while the forge was answering.
    pub fn landing_retry(&self, id: &str, at: u64) -> Result<(), String> {
        self.lock().conn.execute(
            "UPDATE landings SET next_poll = ?2 WHERE id = ?1 AND next_poll IS NOT NULL",
            &[id.into(), at.into()],
        )?;
        self.record_commit();
        Ok(())
    }

    /// When the next landing of `host` is due, or `None` when none is running.
    pub fn landing_next_due(&self, host: &str) -> Result<Option<u64>, String> {
        self.read(|conn| {
            let rows = conn.query(
                "SELECT MIN(next_poll) FROM landings WHERE host = ?1 AND next_poll IS NOT NULL",
                &[host.into()],
            )?;
            Ok(rows.first().and_then(|row| opt_u64(row, 0)))
        })
    }

    /// All running watches the old CLI could select by repository and number.
    pub fn landing_urls_for_pr(
        &self,
        host: &str,
        repo: &str,
        pr: u64,
    ) -> Result<Vec<String>, String> {
        let rows = self.read(|conn| {
            conn.query(
                "SELECT url FROM landings WHERE host = ?1 AND repo = ?2 COLLATE NOCASE
                 AND pr = ?3 AND next_poll IS NOT NULL",
                &[host.into(), repo.into(), pr.into()],
            )
        })?;
        Ok(rows.iter().map(|row| row.get_string(0)).collect())
    }

    /// All current watches with a recipient, including checks after a merge.
    /// The newest facet alone can be for a different, finished pull request.
    pub fn session_landings(&self, host: &str) -> Result<Vec<SessionLanding>, String> {
        self.read(|conn| {
            let rows = conn.query_cached(
                "SELECT s.session,l.repo,l.pr,l.phase,l.state_json,l.cancel_requested,l.merge_sha
                 FROM landings l JOIN landing_sessions s ON s.landing_id=l.id
                 WHERE l.host=?1 AND l.next_poll IS NOT NULL AND NOT s.muted
                 ORDER BY l.updated DESC,l.id",
                &[host.into()],
            )?;
            Ok(rows
                .into_iter()
                .filter_map(|row| {
                    Some(SessionLanding {
                        session: row.get_string(0),
                        repo: row.get_string(1),
                        pr: row.get_u64(2),
                        phase: serde_json::from_value(serde_json::Value::String(row.get_string(3)))
                            .ok()?,
                        state_json: row.get_string(4),
                        cancelling: opt_u64(&row, 5).is_some(),
                        queued: row.get_opt_string(6).is_some(),
                    })
                })
                .collect())
        })
    }

    /// The landings of `host`, running or over, the newest first, at most `limit`.
    pub fn landings(&self, host: &str, limit: usize) -> Result<Vec<LandingRow>, String> {
        self.read(|conn| {
            conn.with_snapshot(|conn| {
                landing_rows(
                    conn,
                    "WHERE host = ?1 ORDER BY created DESC, id LIMIT ?2",
                    &[host.into(), (limit as u64).into()],
                )
            })
        })
    }

    /// [shepherd.disk] Look for active listeners before filling the remaining
    /// space with recent history, including evidence for merged worktrees.
    pub fn landings_for_sweep(&self, host: &str, limit: usize) -> Result<Vec<LandingRow>, String> {
        self.read(|conn| {
            conn.with_snapshot(|conn| {
                landing_rows(
                    conn,
                    "WHERE host=?1 ORDER BY next_poll IS NOT NULL DESC, created DESC, id LIMIT ?2",
                    &[host.into(), (limit as u64).into()],
                )
            })
        })
    }

    /// The landings of `host` that a session's conversation asked for, running or over, the
    /// newest first, at most `limit`.
    pub fn landings_of(
        &self,
        host: &str,
        session: &str,
        limit: usize,
    ) -> Result<Vec<LandingRow>, String> {
        self.read(|conn| {
            conn.with_snapshot(|conn| {
                landing_rows(
                    conn,
                    "WHERE host = ?1 AND id IN (
                         SELECT landing_id FROM landing_sessions WHERE session = ?2 AND NOT muted
                     ) ORDER BY created DESC, id LIMIT ?3",
                    &[host.into(), session.into(), (limit as u64).into()],
                )
            })
        })
    }

    /// Deletes the landings of `host` that were over before `before`, with their
    /// registrations, and returns their ids. A running landing is never deleted.
    pub fn landing_prune(&self, host: &str, before: u64) -> Result<Vec<String>, String> {
        self.write_tx(|conn| {
            let over: [SqlVal; 2] = [host.into(), before.into()];
            let ids: Vec<String> = conn
                .query(
                    "SELECT id FROM landings \
                     WHERE host = ?1 AND next_poll IS NULL AND updated < ?2 ORDER BY id",
                    &over,
                )?
                .iter()
                .map(|row| row.get_string(0))
                .collect();
            for id in &ids {
                conn.execute(
                    "DELETE FROM landing_sessions WHERE landing_id = ?1",
                    &[id.as_str().into()],
                )?;
                conn.execute("DELETE FROM landings WHERE id = ?1", &[id.as_str().into()])?;
            }
            Ok(ids)
        })
    }

    /// One landing by id.
    pub fn landing(&self, id: &str) -> Result<Option<LandingRow>, String> {
        self.read(|conn| {
            conn.with_snapshot(|conn| Ok(landing_rows(conn, "WHERE id = ?1", &[id.into()])?.pop()))
        })
    }

    /// One landing by host, repository, and pull request number.
    pub fn landing_for_pr(
        &self,
        host: &str,
        repo: &str,
        pr: u64,
    ) -> Result<Option<LandingRow>, String> {
        self.read(|conn| {
            conn.with_snapshot(|conn| {
                Ok(landing_rows(
                    conn,
                    "WHERE host = ?1 AND repo = ?2 AND pr = ?3",
                    &[host.into(), repo.into(), pr.into()],
                )?
                .pop())
            })
        })
    }

    /// Recent delivery failures for a landing's detail. The range is its exact
    /// slash-terminated key prefix in the inbox's binary primary-key index.
    /// Deliberately retired and coalesced lines are already accounted for.
    pub fn landing_failed_lines(&self, id: &str) -> Result<Vec<(String, String)>, String> {
        self.read(|conn| {
            let rows = conn.query_cached(
                "SELECT id, outcome FROM session_inbox
                 WHERE id >= ?1 AND id < ?2 AND source = 'landing' AND state = 'failed'
                   AND outcome NOT IN (?3, ?4, ?5)
                 ORDER BY settled_at DESC, id DESC LIMIT 3",
                &[
                    format!("landing/{id}/").into(),
                    format!("landing/{id}0").into(),
                    INBOX_STALE.into(),
                    INBOX_SUPERSEDED.into(),
                    INBOX_COALESCED.into(),
                ],
            )?;
            Ok(rows
                .iter()
                .map(|row| (row.get_string(0), row.get_string(1)))
                .collect())
        })
    }

    /// Deletes a landing and its registrations. Returns whether it was there.
    /// Messages already queued for its sessions stay: a merge among them is still
    /// typed, since it stays true, and the rest are settled untyped when they are
    /// claimed.
    pub fn landing_remove(&self, id: &str) -> Result<bool, String> {
        self.write_tx(|conn| {
            conn.execute(
                "DELETE FROM landing_sessions WHERE landing_id = ?1",
                &[id.into()],
            )?;
            Ok(conn.execute("DELETE FROM landings WHERE id = ?1", &[id.into()])? > 0)
        })
    }

    /// A correlation id identifies a message, but only the session it was
    /// addressed to can send a reply.
    pub fn inbox_recipient(&self, id: &str, session: &str, wrapper: &str) -> Result<bool, String> {
        self.read(|conn| {
            let rows = conn.query(
                "SELECT 1 FROM session_inbox WHERE id = ?1 AND session = ?2 AND wrapper_session = ?3",
                &[id.into(), session.into(), wrapper.into()],
            )?;
            Ok(!rows.is_empty())
        })
    }

    /// Queues a message. Returns `false`, storing nothing, when a message was
    /// already stored under `put.id`, whatever became of it. Also deletes messages
    /// older than [`INBOX_KEEP_SECS`], except recent mission claims and receipts
    /// and pending notices for unread work.
    pub fn inbox_put(&self, put: &InboxPut<'_>, now: u64) -> Result<bool, String> {
        self.inbox_put_with_meta(put, None, now)
    }

    /// Store the line and its delivery mode together. A duplicate keeps both
    /// the original line and its original routing.
    pub fn inbox_put_with_meta(
        &self,
        put: &InboxPut<'_>,
        meta: Option<&InboxMessageMeta>,
        now: u64,
    ) -> Result<bool, String> {
        Ok(self.inbox_put_checked(put, meta, None, now)? == Queued::Queued)
    }

    // Inbox IDs are global. Keep the original key for the first reader
    // and give each other record its own stable copy.
    fn landing_message_id(conn: &SqliteConn, key: &str, session: &str) -> Result<String, String> {
        let other = conn.query_cached(
            "SELECT 1 FROM session_inbox WHERE id = ?1 AND session != ?2",
            &[key.into(), session.into()],
        )?;
        Ok(if other.is_empty() {
            key.to_owned()
        } else {
            format!("{key}/to/{session}")
        })
    }

    /// A conversation reset can mute the recipient while the host is
    /// publishing the result. Serialize the registration check and insert
    /// with the reset so neither ordering can leave a stale notice queued.
    pub fn inbox_put_checked(
        &self,
        put: &InboxPut<'_>,
        meta: Option<&InboxMessageMeta>,
        landing: Option<LandingNotice<'_>>,
        now: u64,
    ) -> Result<Queued, String> {
        self.put_message(put, meta, landing, None, now)
            .map(|(state, _)| state)
    }

    pub fn inbox_put_peer(
        &self,
        put: &InboxPut<'_>,
        meta: &InboxMessageMeta,
        condition: Option<&crate::peers::Condition>,
        now: u64,
    ) -> Result<(Queued, Option<MessageResolution>), String> {
        self.put_message(put, Some(meta), None, condition, now)
    }

    fn put_message(
        &self,
        put: &InboxPut<'_>,
        meta: Option<&InboxMessageMeta>,
        landing: Option<LandingNotice<'_>>,
        condition: Option<&crate::peers::Condition>,
        now: u64,
    ) -> Result<(Queued, Option<MessageResolution>), String> {
        self.write_tx(|conn| {
            if put.source == "mission" && !crate::missions::may_tell(conn, put.session, put.id, now)? {
                return Ok((Queued::NoSession, None));
            }
            let mut message_id = put.id.to_owned();
            if let Some(notice) = landing {
                // A fresh registration can unmute the same record while
                // a notice from the old conversation is being published.
                if !notice.readers.iter().any(|r| r.matches(put.session, put.wrapper_session))
                    || conn.query_cached(
                        "SELECT 1 FROM landing_sessions WHERE landing_id = ?1 AND session = ?2 AND muted = 0",
                        &[notice.id.into(), put.session.into()],
                    )?.is_empty()
                {
                    return Ok((Queued::NoSession, None));
                }
                message_id = Self::landing_message_id(conn, put.id, put.session)?;
            }
            let cutoff = [now.saturating_sub(INBOX_KEEP_SECS).into()];
            // [missions.recover] [work.request] Work notices share the stored
            // source with mission instructions. Only instructions need recent
            // delivery evidence after a pause. Keep unread work until opened.
            conn.execute(
                "DELETE FROM session_inbox WHERE created < ?1 AND NOT (
                    source = 'mission' AND (
                        (id GLOB 'mission/*' AND (
                            (state = 'claimed' AND COALESCE(claimed_at, 0) >= ?1)
                            OR (state = 'delivered' AND COALESCE(settled_at, 0) >= ?1)
                        ))
                        OR (state IN ('queued', 'claimed') AND EXISTS (
                            SELECT 1 FROM work_delivery d JOIN work_records w ON w.id = d.work
                            WHERE d.message = session_inbox.id AND d.session = session_inbox.session
                              AND d.opened IS NULL AND w.open = 1
                        ))
                    )
                 )",
                &cutoff,
            )?;
            conn.execute("DELETE FROM session_inbox_meta WHERE created < ?1", &cutoff)?;
            let added = conn.execute(
                "INSERT OR IGNORE INTO session_inbox (id, session, wrapper_session, text, source, \
                 state, created) VALUES (?1, ?2, ?3, ?4, ?5, 'queued', ?6)",
                &[
                    message_id.as_str().into(),
                    put.session.into(),
                    put.wrapper_session.into(),
                    put.text.into(),
                    put.source.into(),
                    now.into(),
                ],
            )?;
            if added > 0
                && let Some(meta) = meta
            {
                // Even after reset clears the reply address, the exact
                // msg/<address>/ prefix reserves it until inbox pruning.
                if put.source == "msg"
                    && let Some(corr) = &meta.correlation_id
                    && !conn.query_cached(
                        "SELECT 1 FROM session_inbox WHERE id >= ?1 AND id < ?2 AND id <> ?3 LIMIT 1",
                        &[
                            format!("msg/{corr}/").into(),
                            format!("msg/{corr}0").into(),
                            message_id.as_str().into(),
                        ],
                    )?.is_empty()
                {
                    return Err(crate::peers::ADDRESS_USED.into());
                }
                crate::shepherd::put_inbox_meta(conn, &message_id, meta, now)?;
                if let Some(condition) = condition
                    && let Some(done) = crate::peers::attach(
                        conn, &self.device.host, put, meta, condition, now,
                    )?
                {
                    return Ok((Queued::AlreadyQueued, Some(done)));
                }
                if put.source == "msg" && meta.expects_reply
                    && meta.delivery_mode == MessageDeliveryMode::MainTurn
                    && meta.reply_to_id.is_none()
                    && let Some(sender) = meta.from_session.as_deref()
                    && sender != put.wrapper_session
                    && message_id.starts_with("msg/")
                    && vapor_proto::valid_peer_message_id(&message_id)
                    && message_id.split('/').nth(1) == meta.correlation_id.as_deref()
                {
                    conn.execute_cached(
                        "INSERT INTO peer_waits(message,sender,created) VALUES(?1,?2,?3)",
                        &[message_id.as_str().into(), sender.into(), now.into()],
                    )?;
                }
            }
            let result = if added > 0 { Queued::Queued } else { Queued::AlreadyQueued };
            Ok((result, None))
        })
    }

    /// Claims the oldest queued message of a wrapper session and returns its id
    /// and text.
    ///
    /// A wrapper types one message at a time: while it holds a claim it gets
    /// nothing more. A claim not settled within [`INBOX_CLAIM_SECS`] returns to
    /// the queue first, so a wrapper that died mid-delivery is asked again.
    pub fn inbox_claim(
        &self,
        wrapper_session: &str,
        now: u64,
    ) -> Result<Option<(String, String)>, String> {
        self.inbox_claim_with(wrapper_session, now, |waiting, _| {
            Ok(InboxPlan {
                read_batch: false,
                drop: Vec::new(),
                claim: waiting.first().map(|first| InboxClaim {
                    id: first.id.clone(),
                    text: first.text.clone(),
                    carries: Vec::new(),
                }),
            })
        })
    }

    /// Claims a message for a wrapper session as `plan` decides, and returns the
    /// id and the line to type.
    ///
    /// In one transaction: a claim older than [`INBOX_CLAIM_SECS`] returns to the
    /// queue, with the messages it carried, each keeping `claimed_at`; a wrapper that holds a claim gets
    /// nothing; and otherwise `plan` is given the queued messages, the oldest
    /// first, and a way to read a landing, and says which messages to settle
    /// untyped and which to hand over. A message `plan` names that is not queued
    /// for this session is left alone, and a claim of one is no claim.
    pub fn inbox_claim_with<F>(
        &self,
        wrapper_session: &str,
        now: u64,
        plan: F,
    ) -> Result<Option<(String, String)>, String>
    where
        F: FnOnce(
            &[InboxRow],
            &mut dyn FnMut(&str) -> Result<Option<LandingRow>, String>,
        ) -> Result<InboxPlan, String>,
    {
        Ok(self
            .inbox_claim_message(wrapper_session, now, plan)?
            .map(|message| (message.id, message.text)))
    }

    /// Read the selected line and its reply routing in the same transaction
    /// that checked the delivery mode. Pruning cannot split them.
    pub fn inbox_claim_message<F>(
        &self,
        wrapper_session: &str,
        now: u64,
        plan: F,
    ) -> Result<Option<InboxMessage>, String>
    where
        F: FnOnce(
            &[InboxRow],
            &mut dyn FnMut(&str) -> Result<Option<LandingRow>, String>,
        ) -> Result<InboxPlan, String>,
    {
        self.inbox_claim_or_warn(wrapper_session, now, None, plan)
    }

    /// Offer a warning only when this poll could accept a main turn and
    /// nothing else needs it. Use the same transaction and claim limit.
    pub fn inbox_claim_or_warn<F>(
        &self,
        wrapper_session: &str,
        now: u64,
        sender: Option<crate::peers::Sender<'_>>,
        plan: F,
    ) -> Result<Option<InboxMessage>, String>
    where
        F: FnOnce(
            &[InboxRow],
            &mut dyn FnMut(&str) -> Result<Option<LandingRow>, String>,
        ) -> Result<InboxPlan, String>,
    {
        self.write_tx(|conn| {
            conn.execute(
                "UPDATE session_inbox SET state = 'queued', carrier = NULL \
                 WHERE wrapper_session = ?1 AND state = 'claimed' AND claimed_at <= ?2",
                &[
                    wrapper_session.into(),
                    SqlVal::Int(now as i64 - INBOX_CLAIM_SECS as i64),
                ],
            )?;
            let held = conn.query(
                "SELECT 1 FROM session_inbox WHERE wrapper_session = ?1 AND state = 'claimed' \
                 AND claimed_at > ?2 LIMIT 1",
                &[
                    wrapper_session.into(),
                    SqlVal::Int(now as i64 - INBOX_CLAIM_SECS as i64),
                ],
            )?;
            if !held.is_empty() {
                return Ok(None);
            }
            let mut waiting: Vec<InboxRow> = conn
                .query(
                    &format!(
                        "{INBOX_ROWS} WHERE i.wrapper_session = ?1 AND i.state = 'queued'
                         ORDER BY i.created,i.rowid"
                    ),
                    &[wrapper_session.into()],
                )?
                .iter()
                .map(inbox_row)
                .collect();
            // What a mission that waits has for its workers stays queued under its key. Other
            // senders can still reach the wrapper.
            let mut withheld = std::collections::BTreeSet::new();
            for row in &waiting {
                let told = match row.source.as_str() {
                    "mission" => crate::missions::may_tell(conn, &row.session, &row.id, now)?,
                    "work" => crate::work::delivery::may_tell(conn, row, now)?,
                    _ if row.is_worker_wake() => !crate::missions::rests(conn, &row.session, now)?,
                    _ => true,
                };
                if !told {
                    withheld.insert(row.id.clone());
                }
            }
            // Expire before choosing a carrier, including after a lost claim.
            // The original row stays available with its delivery outcome.
            let mut expired = Vec::new();
            waiting.retain(|row| {
                if withheld.contains(&row.id) {
                    return false;
                }
                if row.outcome.as_deref() == Some(INBOX_STALE) {
                    expired.push((row.id.clone(), INBOX_STALE.to_owned()));
                    return false;
                }
                if InboxMessage::live_deadline(&row.id, row.delivery_mode, row.created)
                    .is_some_and(|until| now >= until)
                {
                    expired.push((row.id.clone(), InboxSettle::EXPIRED.to_owned()));
                    return false;
                }
                true
            });
            let mut landing = |id: &str| -> Result<Option<LandingRow>, String> {
                Ok(landing_rows(conn, "WHERE id = ?1", &[id.into()])?.pop())
            };
            let mut decided = if waiting.is_empty() {
                InboxPlan::default()
            } else {
                plan(&waiting, &mut landing)?
            };
            decided.drop.extend(expired);
            for (id, outcome) in &decided.drop {
                if withheld.contains(id) {
                    continue;
                }
                conn.execute(
                    "UPDATE session_inbox SET state = 'failed', outcome = ?3, settled_at = ?4 \
                     WHERE id = ?1 AND wrapper_session = ?2 AND state = 'queued'",
                    &[
                        id.as_str().into(),
                        wrapper_session.into(),
                        outcome.as_str().into(),
                        now.into(),
                    ],
                )?;
            }
            let Some(claim) = decided.claim else {
                return match sender {
                    Some(sender) => sender.unclaimed(conn, wrapper_session, now),
                    None => Ok(None),
                };
            };
            if withheld.contains(&claim.id) || claim.carries.iter().any(|id| withheld.contains(id))
            {
                return Ok(None);
            }
            let claimed = conn.execute(
                "UPDATE session_inbox SET state = 'claimed', claimed_at = ?3, carrier = NULL \
                 WHERE id = ?1 AND wrapper_session = ?2 AND state = 'queued'",
                &[claim.id.as_str().into(), wrapper_session.into(), now.into()],
            )?;
            if claimed == 0 {
                return Ok(None);
            }
            crate::missions::tell_changed(conn, &claim.id)?;
            for carried in claim.carries.iter().filter(|id| **id != claim.id) {
                conn.execute(
                    "UPDATE session_inbox SET state = 'claimed', claimed_at = ?3, carrier = ?4 \
                     WHERE id = ?1 AND wrapper_session = ?2 AND state = 'queued'",
                    &[
                        carried.as_str().into(),
                        wrapper_session.into(),
                        now.into(),
                        claim.id.as_str().into(),
                    ],
                )?;
            }
            let meta = crate::shepherd::get_inbox_meta(conn, &claim.id)?.unwrap_or_default();
            let peer_ids = if vapor_proto::valid_peer_message_id(&claim.id) {
                if decided.read_batch {
                    for id in std::iter::once(&claim.id).chain(&claim.carries) {
                        conn.execute_cached(
                            "INSERT INTO peer_batches(message,batch) VALUES(?1,?2)",
                            &[id.as_str().into(), claim.id.as_str().into()],
                        )?;
                    }
                }
                claim.carries
            } else {
                Vec::new()
            };
            // A claim that ran out leaves its time.
            let offered = |row: &InboxRow| row.id == claim.id && row.claimed_at.is_some();
            Ok(Some(InboxMessage {
                offered_before: waiting.iter().any(offered),
                peer_ids,
                read_batch: decided.read_batch,
                expires_at_secs: InboxMessage::live_deadline(
                    &claim.id,
                    meta.delivery_mode,
                    meta.created,
                ),
                id: claim.id,
                text: claim.text,
                selection_binding: None,
                from_session: meta.from_session,
                expects_reply: meta.expects_reply && meta.correlation_id.is_some(),
                correlation_id: meta.correlation_id,
                delivery_mode: meta.delivery_mode,
                reply_to_id: meta.reply_to_id,
            }))
        })
    }

    /// Records what became of a message its wrapper session claimed: `delivered`
    /// for [`InboxSettle::SENT`] or a batch prompt [`InboxSettle::NOTIFIED`],
    /// and `failed` for any other, [`InboxSettle::LEFT_IN_EDITOR`] included: a
    /// message that sits unsent in the composer has reached nobody. The outcome is
    /// kept beside the state. Returns `false` when that session has no such message
    /// waiting. A claim that timed out can still be settled, so a slow wrapper
    /// does not type its message twice. The messages the claim carried end in the
    /// same state, as [`INBOX_COALESCED`] or with the same batch notice.
    pub fn inbox_settle(
        &self,
        wrapper_session: &str,
        id: &str,
        outcome: &str,
        now: u64,
    ) -> Result<bool, String> {
        let notice = outcome == InboxSettle::NOTIFIED;
        let state = if outcome == InboxSettle::SENT || notice {
            "delivered"
        } else {
            "failed"
        };
        self.write_tx(|conn| {
            if notice
                && conn
                    .query_cached(
                        "SELECT 1 FROM peer_batches WHERE message=?1 AND revoked IS NULL",
                        &[id.into()],
                    )?
                    .is_empty()
            {
                return Ok(false);
            }
            let changed = conn.execute(
                "UPDATE session_inbox SET state = ?3, outcome = ?4, settled_at = ?5 \
                 WHERE id = ?1 AND wrapper_session = ?2 AND state IN ('queued', 'claimed')",
                &[
                    id.into(),
                    wrapper_session.into(),
                    state.into(),
                    outcome.into(),
                    now.into(),
                ],
            )?;
            if changed > 0 {
                if matches!(outcome, InboxSettle::SENT | InboxSettle::UNCONFIRMED) {
                    crate::missions::tell_changed(conn, id)?;
                }
                conn.execute(
                    "UPDATE session_inbox SET state = ?3, outcome = ?4, settled_at = ?5, \
                     carrier = NULL WHERE carrier = ?1 AND wrapper_session = ?2 \
                     AND state = 'claimed'",
                    &[
                        id.into(),
                        wrapper_session.into(),
                        state.into(),
                        if notice { outcome } else { INBOX_COALESCED }.into(),
                        now.into(),
                    ],
                )?;
            }
            Ok(changed > 0)
        })
    }

    /// Retires every waiting or claimed inbox message for `wrapper_session` and mutes
    /// its earlier `landing_sessions` registrations (including any registration still
    /// addressed by `session_record` after a task re-attach) so a fresh conversation
    /// started in the same terminal (`/new` or `/clear`) does not receive notifications
    /// from the previous conversation.
    ///
    /// Running landings keep polling and merging, and re-registering a landing from the
    /// new conversation clears `muted`.
    pub fn inbox_reset(
        &self,
        wrapper_session: &str,
        session_record: Option<&str>,
        now: u64,
    ) -> Result<usize, String> {
        let mut guard = self.lock();
        let host = self.device_hex16();
        let changed = guard.conn.with_tx(|conn| {
            // [missions.recover] A reset can overtake a receipt on its way to
            // the daemon. Even an expired claim may have submitted the text.
            let attempts = conn.query_cached(
                "SELECT id FROM session_inbox WHERE wrapper_session = ?1
                 AND state IN ('queued', 'claimed') AND source = 'mission'
                 AND claimed_at IS NOT NULL",
                &[wrapper_session.into()],
            )?;
            let retired = conn.execute(
                "UPDATE session_inbox SET state = 'failed', outcome = ?2, settled_at = ?3, \
                 carrier = NULL WHERE wrapper_session = ?1 AND state IN ('queued', 'claimed')",
                &[wrapper_session.into(), INBOX_STALE.into(), now.into()],
            )?;
            for row in &attempts {
                let id = row.text(0);
                if InboxMessage::is_worker_instruction(id) {
                    conn.execute_cached(
                        "UPDATE session_inbox SET outcome = ?2 WHERE id = ?1",
                        &[id.into(), InboxSettle::UNCONFIRMED.into()],
                    )?;
                    crate::missions::tell_changed(conn, id)?;
                }
            }
            conn.execute(
                "UPDATE session_inbox_meta SET correlation_id=NULL
                 WHERE message_id GLOB 'msg/*' AND correlation_id IS NOT NULL AND
                    (from_session=?1 OR message_id IN
                    (SELECT id FROM session_inbox WHERE wrapper_session=?1))",
                &[wrapper_session.into()],
            )?;
            conn.execute(
                "UPDATE peer_batches SET revoked=?2 WHERE revoked IS NULL AND message IN
                 (SELECT id FROM session_inbox WHERE wrapper_session=?1)",
                &[wrapper_session.into(), now.into()],
            )?;
            conn.execute(
                "DELETE FROM landing_wait_messages WHERE wrapper_session = ?1 OR session = ?2",
                &[wrapper_session.into(), opt_text(session_record)],
            )?;
            conn.execute(
                "UPDATE landing_sessions SET muted = 1 \
                 WHERE wrapper_session = ?1 OR (?2 IS NOT NULL AND session = ?2)",
                &[wrapper_session.into(), opt_text(session_record)],
            )?;
            conn.execute(
                "UPDATE session_monitors SET phase = 'cancelled', next_check_at_secs = NULL, \
                 updated_at_secs = ?3, detail = 'conversation reset' \
                 WHERE host = ?1 AND session_id = ?2 AND phase = 'active'",
                &[host.into(), wrapper_session.into(), now.into()],
            )?;
            Ok(retired)
        })?;
        self.record_commit();
        // The same lock covers the join and the successful reset. Match
        // either identity, as for registrations already stored above.
        guard.landing_lookups.retain(|entry| {
            entry.upgrade().is_some_and(|reader| {
                let retire = reader.wrapper.as_deref() == Some(wrapper_session)
                    || Some(reader.record.as_str()) == session_record;
                if retire {
                    reader.retired.store(true, Ordering::Release);
                }
                !retire
            })
        });
        Ok(changed)
    }

    /// Records that a wrapper session asks for its messages, and forgets those
    /// last recorded more than [`INBOX_READER_KEEP_SECS`] ago.
    pub fn inbox_reader_put(&self, wrapper_session: &str, now: u64) -> Result<(), String> {
        self.write_tx(|conn| {
            conn.execute(
                "DELETE FROM session_inbox_readers WHERE seen < ?1",
                &[now.saturating_sub(INBOX_READER_KEEP_SECS).into()],
            )?;
            conn.execute(
                "INSERT OR REPLACE INTO session_inbox_readers (wrapper_session, seen) \
                 VALUES (?1, ?2)",
                &[wrapper_session.into(), now.into()],
            )?;
            Ok(())
        })
    }

    /// Whether a wrapper session was recorded as asking for its messages.
    pub fn inbox_reader(&self, wrapper_session: &str) -> Result<bool, String> {
        self.read(|conn| {
            let rows = conn.query(
                "SELECT 1 FROM session_inbox_readers WHERE wrapper_session = ?1",
                &[wrapper_session.into()],
            )?;
            Ok(!rows.is_empty())
        })
    }

    /// Every stored message for one session record, the oldest first.
    pub fn inbox(&self, session: &str) -> Result<Vec<InboxRow>, String> {
        self.read(|conn| {
            Ok(conn
                .query(
                    &format!("{INBOX_ROWS} WHERE i.session=?1 ORDER BY i.created,i.rowid"),
                    &[session.into()],
                )?
                .iter()
                .map(inbox_row)
                .collect())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "0123456789abcdef";

    fn new<'a>(id: &'a str, pr: u64, session: &'a str) -> NewLanding<'a> {
        NewLanding {
            id,
            host: HOST,
            repo: "o/r",
            pr,
            url: "https://github.com/o/r/pull/84",
            merge: true,
            merge_method: "squash",
            upgrade_merge: false,
            preserve_merge: false,
            phase: "checking",
            state_json: "{}",
            session: Some((session, Some("wrapper-1"))),
        }
    }

    fn save<'a>(id: &'a str, phase: &'a str, next_poll: Option<u64>) -> LandingSave<'a> {
        LandingSave {
            id,
            phase,
            head_sha: Some("aaa1"),
            merge_sha: None,
            state_json: r#"{"n":1}"#,
            next_poll,
        }
    }

    fn put<'a>(id: &'a str, text: &'a str) -> InboxPut<'a> {
        InboxPut {
            id,
            session: "record-1",
            wrapper_session: "wrapper-1",
            text,
            source: "landing",
        }
    }

    fn warn_sender(db: &VaporStore, now: u64) -> Option<InboxMessage> {
        let sender = crate::peers::Sender {
            record: "author-task",
            line: str::to_owned,
        };
        db.inbox_claim_or_warn("author", now, Some(sender), |_, _| Ok(InboxPlan::default()))
            .unwrap()
    }

    fn question(db: &VaporStore, id: &str, meta: InboxMessageMeta) {
        db.inbox_put_peer(
            &InboxPut {
                source: "msg",
                ..put(id, "Private question")
            },
            &meta,
            None,
            100,
        )
        .unwrap();
    }

    // [sessions.open] Automatic close and a merge recap share this check.
    #[test]
    fn an_unclaimed_question_keeps_the_sender_open_until_the_warning_is_settled() {
        let now = crate::now_ms() / 1000;
        for event in ["reset", "claim", "notice", "expiry"] {
            let db = VaporStore::open_in_memory(HOST).unwrap();
            let free = || {
                db.session_can_finish(HOST, "author-task", "author")
                    .unwrap()
            };
            assert!(free());
            db.inbox_put_peer(
                &InboxPut {
                    source: "msg",
                    ..put("msg/start/1", "Please confirm")
                },
                &InboxMessageMeta {
                    from_session: Some("author".into()),
                    correlation_id: Some("start".into()),
                    expects_reply: true,
                    ..Default::default()
                },
                None,
                if event == "expiry" {
                    now - INBOX_KEEP_SECS - 1
                } else {
                    now
                },
            )
            .unwrap();
            assert!(db.session_can_finish(HOST, "other-task", "other").unwrap());
            if event != "expiry" {
                assert!(!free(), "{event}");
            }
            match event {
                "reset" => {
                    db.inbox_reset("author", None, now).unwrap();
                }
                "claim" => {
                    db.inbox_claim("wrapper-1", now).unwrap().unwrap();
                }
                "notice" => {
                    let due = now + 30 * 60;
                    let notice = warn_sender(&db, due).unwrap();
                    assert!(!free());
                    assert!(db.inbox_settle("author", &notice.id, "sent", due).unwrap());
                }
                _ => {}
            }
            assert!(free(), "{event}");
        }
    }

    // [sessions.open] An older host could reset the sender without
    // closing its address. Upgrading must never revive such a question.
    #[test]
    fn unclaimed_warning_does_not_backfill_old_questions() {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        let id = "msg/previous/7";
        let put = InboxPut {
            source: "msg",
            ..put(id, "Previous conversation")
        };
        assert!(db.inbox_put(&put, 100).unwrap());
        db.write_tx(|conn| {
            crate::shepherd::put_inbox_meta(
                conn,
                id,
                &InboxMessageMeta {
                    from_session: Some("author".into()),
                    correlation_id: Some("previous".into()),
                    expects_reply: true,
                    ..Default::default()
                },
                100,
            )
        })
        .unwrap();
        assert!(warn_sender(&db, 1900).is_none());
    }

    // [sessions.open]
    #[test]
    fn unclaimed_warning_survives_restart_and_a_lost_response_spends_it_once() {
        let dir = crate::TestDir::new("peer-delay");
        let path = dir.join("vapor.db");
        let open = || VaporStore::open(&path, HOST).unwrap();
        let db = open();
        let id = "msg/question/1";
        let ask = |name: &str| InboxMessageMeta {
            from_session: Some("author".into()),
            correlation_id: Some(name.into()),
            expects_reply: true,
            ..Default::default()
        };
        question(&db, "msg/bad;id/1", ask("bad;id"));
        question(
            &db,
            "msg/info/2",
            InboxMessageMeta {
                expects_reply: false,
                ..ask("info")
            },
        );
        question(
            &db,
            "msg/btw/3",
            InboxMessageMeta {
                delivery_mode: MessageDeliveryMode::BtwSideChat,
                ..ask("btw")
            },
        );
        question(&db, id, ask("question"));
        const DUE: u64 = 100 + 30 * 60;
        assert!(warn_sender(&db, DUE - 1).is_none());
        drop(db);
        let db = open();
        let notice = warn_sender(&db, DUE).unwrap();
        assert_eq!(notice.text, id);
        assert!(warn_sender(&db, DUE).is_none());
        drop(db);
        let db = open();
        assert!(warn_sender(&db, DUE + INBOX_CLAIM_SECS).is_none());
        assert!(
            db.inbox_claim("author", DUE + INBOX_CLAIM_SECS + 1)
                .unwrap()
                .is_none()
        );
        assert_eq!(db.inbox("author-task").unwrap().len(), 1);
    }

    // [sessions.open]
    #[test]
    fn unclaimed_warning_stops_on_reset_reply_or_first_claim() {
        for action in ["author", "wrapper-1", "reply", "claim"] {
            let db = VaporStore::open_in_memory(HOST).unwrap();
            let id = "msg/q/1";
            question(
                &db,
                id,
                InboxMessageMeta {
                    from_session: Some("author".into()),
                    correlation_id: Some("q".into()),
                    expects_reply: true,
                    ..Default::default()
                },
            );
            match action {
                "claim" => {
                    assert!(db.inbox_claim("wrapper-1", 101).unwrap().is_some());
                    db.inbox_claim_message("wrapper-1", 101 + INBOX_CLAIM_SECS, |_, _| {
                        Ok(InboxPlan::default())
                    })
                    .unwrap();
                }
                "reply" => {
                    db.inbox_put_with_meta(
                        &InboxPut {
                            source: "reply",
                            session: "author-task",
                            wrapper_session: "author",
                            id: "reply/q/2",
                            text: "Answered",
                        },
                        Some(&InboxMessageMeta {
                            reply_to_id: Some(id.into()),
                            ..Default::default()
                        }),
                        101,
                    )
                    .unwrap();
                }
                wrapper => {
                    db.inbox_reset(wrapper, None, 101).unwrap();
                }
            }
            assert!(warn_sender(&db, 1900).is_none(), "{action}");
        }
    }

    // [land.commit]
    #[test]
    fn a_peer_condition_needs_the_confirmed_head_and_survives_a_lost_claim() {
        use crate::peers::Condition;
        use vapor_proto::MessageDelivery;
        let dir = crate::TestDir::new("peer-claim");
        let path = dir.join("vapor.db");
        let watch = new("release", 84, "owner");
        let id = "msg/q/1";
        let db = VaporStore::open(&path, HOST).unwrap();
        db.landing_register(&watch, 10).unwrap();
        db.inbox_put_peer(
            &InboxPut {
                source: "msg",
                ..put(id, "Ready?")
            },
            &InboxMessageMeta::default(),
            Some(&Condition::Merged(watch.url.into())),
            11,
        )
        .unwrap();
        let head = "a".repeat(40);
        let update = |phase: &str, state: serde_json::Value| {
            assert!(
                db.landing_save(
                    &LandingSave {
                        head_sha: Some(&head),
                        merge_sha: Some(&head),
                        state_json: &state.to_string(),
                        ..save(watch.id, phase, None)
                    },
                    13
                )
                .unwrap()
            );
        };
        let mut observed = serde_json::json!({"repo":watch.repo,"url":watch.url,"pr":watch.pr,
            "head_sha":head,"merged_head":head,"phase":"advisory"});
        for (field, bad) in [
            ("merged_head", serde_json::Value::Null),
            ("repo", "different/repo".into()),
            ("pr", 85.into()),
            ("phase", "failed".into()),
            ("head_sha", "b".repeat(40).into()),
        ] {
            let mut changed = observed.clone();
            changed[field] = bad;
            update("advisory", changed);
        }
        for phase in ["checking", "merging", "abandoned", "failed"] {
            observed["phase"] = phase.into();
            update(phase, observed.clone());
        }
        assert_eq!(
            db.peer_status(id, None, 13).unwrap().unwrap().resolution,
            None
        );
        assert_eq!(db.inbox_claim("wrapper-1", 14).unwrap().unwrap().0, id);
        observed["phase"] = "advisory".into();
        update("advisory", observed);
        assert_eq!(
            db.peer_status(id, None, 14).unwrap().unwrap().delivery,
            MessageDelivery::Claimed
        );
        db.landing_remove(watch.id).unwrap();
        drop(db);

        let db = VaporStore::open(&path, HOST).unwrap();
        assert!(
            db.inbox_claim("wrapper-1", 14 + INBOX_CLAIM_SECS)
                .unwrap()
                .is_none()
        );
        let receipt = db
            .peer_status(id, None, 14 + INBOX_CLAIM_SECS)
            .unwrap()
            .unwrap();
        assert_eq!(receipt.delivery, MessageDelivery::Resolved);
        assert_eq!(receipt.resolution, Some(MessageResolution::Merged));
        db.inbox_put(&put("later", "Ready?"), 15 + INBOX_KEEP_SECS)
            .unwrap();
        assert!(
            db.peer_status(id, None, 15 + INBOX_KEEP_SECS)
                .unwrap()
                .is_none()
        );
    }

    // [land.commit]
    #[test]
    fn an_upgrade_withdraws_an_unreviewed_merge_and_keeps_its_receipt_for_recall() {
        let dir = crate::TestDir::new("landing-legacy-review");
        let path = dir.join("vapor.db");
        {
            let db = VaporStore::open(&path, HOST).unwrap();
            let request = new("watch", 84, "a");
            db.landing_register(&request, 10).unwrap();
            db.landing_register(
                &NewLanding {
                    session: None,
                    ..request
                },
                11,
            )
            .unwrap();
            let mut queued = save("watch", "merging", Some(600));
            queued.merge_sha = Some("aaa1");
            db.landing_save(&queued, 12).unwrap();
            db.landing_confirm_merge("watch", "aaa1", "receipt")
                .unwrap();
            db.lock()
                .conn
                .exec_batch(
                    "ALTER TABLE landings DROP COLUMN reviewed_head;
                     ALTER TABLE landings DROP COLUMN reviewed_base;
                     ALTER TABLE landing_sessions DROP COLUMN reviewed_through;",
                )
                .unwrap();
        }
        let db = VaporStore::open(&path, HOST).unwrap();
        let row = db.landing("watch").unwrap().unwrap();
        assert!(!row.merge);
        assert_eq!(row.withdrawals, 1);
        assert_eq!(row.sessions[0].session, "a");
        assert_eq!(row.sessions[0].reviewed_through, 0);
        assert_eq!(row.merge_sha.as_deref(), Some("aaa1"));
        assert_eq!(row.merge_event.as_deref(), Some("receipt"));
        assert_eq!(db.landing_due(HOST, 13, 1).unwrap(), [row]);
        db.landing_retry("watch", 90).unwrap();
        migrate(&db.lock().conn).unwrap();
        let watch = db.landing("watch").unwrap().unwrap();
        assert_eq!((watch.withdrawals, watch.next_poll), (1, Some(90)));
        assert_eq!(
            db.landing_leave("watch", "a", 14).unwrap(),
            LandingLeave::Left
        );
        assert!(!db.landing("watch").unwrap().unwrap().merge);
    }

    // [land.commit]
    #[test]
    fn an_unbound_request_cannot_begin_a_merge_even_before_migration() {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        db.landing_register(&new("watch", 84, "a"), 10).unwrap();
        assert!(!db.landing_begin_merge("watch", "aaa1", None).unwrap());
        db.lock()
            .conn
            .exec_batch("UPDATE landings SET reviewed_head='aaa1'")
            .unwrap();
        assert!(db.landing("watch").unwrap().unwrap().review.is_none());
        assert!(!db.landing_begin_merge("watch", "aaa1", None).unwrap());
        db.lock()
            .conn
            .exec_batch("UPDATE landings SET reviewed_head=NULL, reviewed_base='main'")
            .unwrap();
        assert!(
            !db.landing_begin_merge("watch", "aaa1", Some("main"))
                .unwrap()
        );
    }

    // [land.commit] Only a recorded exit retires a warning from an older daemon.
    #[test]
    fn an_upgrade_retires_only_queue_warnings_with_a_confirmed_outcome() {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        for (pr, phase, state_json, cleared) in [
            (1, "merged", "{}", true),
            (2, "advisory", "{}", true),
            (3, "abandoned", r#"{"recall":"recalled"}"#, true),
            (4, "abandoned", r#"{"recall":"failed"}"#, false),
            (5, "abandoned", "{", false),
            (6, "merging", "{}", false),
        ] {
            let id = format!("l-{pr}");
            db.landing_register(&new(&id, pr, "record-1"), 3).unwrap();
            let pending = (phase == "merging").then_some(30);
            let end = LandingSave {
                state_json,
                ..save(&id, phase, pending)
            };
            assert!(db.landing_save(&end, 4).unwrap());
            let key = format!("landing-queue/{id}/to/record-1");
            let warning = InboxPut {
                source: "landing-queue",
                ..put(&key, "Check the queue.")
            };
            assert!(db.inbox_put(&warning, 5).unwrap());
            migrate(&db.lock().conn).unwrap();
            let recovered = db.landing(&id).unwrap().unwrap().queue_warning;
            assert_eq!(recovered.is_some_and(|w| w.published), !cleared);
            let rows = db.inbox("record-1").unwrap();
            let row = rows.iter().find(|r| r.id == key).unwrap();
            assert_eq!(
                row.outcome.as_deref(),
                cleared.then_some(INBOX_STALE),
                "{phase} {state_json}"
            );
        }
    }

    // [land.commit] Upgrading during one queue entry cannot repeat a warning.
    #[test]
    fn an_upgrade_keeps_a_delivered_queue_warning_during_the_same_entry() {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        db.landing_register(&new("l-1", 1, "record-1"), 3).unwrap();
        let active = LandingSave {
            state_json: r#"{"in_merge_queue":true}"#,
            ..save("l-1", "merging", Some(40))
        };
        db.landing_save(&active, 4).unwrap();
        let warning = InboxPut {
            source: "landing-queue",
            ..put("landing-queue/l-1", "Check the queue.")
        };
        assert!(db.inbox_put(&warning, 5).unwrap());
        let (key, _) = db.inbox_claim("wrapper-1", 6).unwrap().unwrap();
        assert!(db.inbox_settle("wrapper-1", &key, "sent", 7).unwrap());
        {
            let guard = db.lock();
            guard
                .conn
                .exec_batch(
                    "ALTER TABLE landings DROP COLUMN queue_warning;
                 ALTER TABLE landings DROP COLUMN queue_published;",
                )
                .unwrap();
            migrate(&guard.conn).unwrap();
        }
        let saved = || db.landing("l-1").unwrap().unwrap().queue_warning;
        let current = saved().expect("the same entry");
        assert!(current.published);
        db.landing_clear_queue_warning("l-1", &current.id).unwrap();
        // A later migration after an interrupted exit must not readopt the key.
        migrate(&db.lock().conn).unwrap();
        assert_eq!(saved(), None);
    }

    // [land.commit] A previous daemon approved the next head but did not record
    // which warnings it replaced. Switching to watch-only must not revive them.
    #[test]
    fn an_upgrade_retires_review_warnings_through_the_live_approval() {
        let dir = crate::TestDir::new("landing-earlier-approval");
        let path = dir.join("vapor.db");
        let request = NewLanding {
            upgrade_merge: true,
            ..new("watch", 84, "a")
        };
        let mut review = LandingReview {
            head: "a".repeat(40),
            base: "main".into(),
        };
        {
            let db = VaporStore::open(&path, HOST).unwrap();
            db.landing_join_after_lookup(&request, true, 10, None, None, Some(&review))
                .unwrap();
            assert_eq!(
                db.landing_revoke_review("watch", &review, 10).unwrap(),
                Some(1)
            );
            let before = db.landing("watch").unwrap();
            review.head = "b".repeat(40);
            db.landing_join_after_lookup(&request, true, 10, None, before.as_ref(), Some(&review))
                .unwrap();
            db.lock()
                .conn
                .exec_batch("ALTER TABLE landing_sessions DROP COLUMN reviewed_through")
                .unwrap();
        }
        let db = VaporStore::open(&path, HOST).unwrap();
        let active = db.landing("watch").unwrap().unwrap();
        assert!(active.merge);
        assert_eq!(active.review, Some(review));
        assert_eq!(active.sessions[0].reviewed_through, 1);
        let watch = NewLanding {
            merge: false,
            upgrade_merge: false,
            ..request
        };
        db.landing_register(&watch, 10).unwrap();
        let after = db.landing("watch").unwrap().unwrap();
        assert!(!after.merge);
        assert_eq!(after.sessions[0].reviewed_through, 1);
    }

    // [land.commit]
    #[test]
    fn a_review_survives_restart_and_a_late_poll_cannot_replace_it() {
        let dir = crate::TestDir::new("landing-review");
        let path = dir.join("vapor.db");
        let request = NewLanding {
            upgrade_merge: true,
            ..new("watch", 84, "a")
        };
        let first = LandingReview {
            head: "a".repeat(40),
            base: "main".into(),
        };
        let other = LandingReview {
            head: first.head.clone(),
            base: "release".into(),
        };
        {
            let db = VaporStore::open(&path, HOST).unwrap();
            db.landing_join_after_lookup(&request, true, 10, None, None, Some(&first))
                .unwrap();
        }
        let db = VaporStore::open(&path, HOST).unwrap();
        let before = db.landing("watch").unwrap().unwrap();
        assert_eq!(before.review.as_ref(), Some(&first));
        let replacement = NewLanding {
            session: Some(("b", Some("wrapper-2"))),
            ..request
        };
        db.landing_join_after_lookup(&replacement, true, 11, None, Some(&before), Some(&other))
            .unwrap();
        assert_eq!(db.landing_revoke_review("watch", &first, 12).unwrap(), None);
        assert!(
            !db.landing_begin_merge("watch", &first.head, Some("main"))
                .unwrap()
        );
        assert!(
            !db.landing_begin_merge("watch", "b", Some("release"))
                .unwrap()
        );
        assert!(!db.landing_begin_merge("watch", &first.head, None).unwrap());
        assert!(
            db.landing_begin_merge("watch", &other.head, Some("release"))
                .unwrap()
        );
        db.landing_leave("watch", "b", 13).unwrap();
        let watch = db.landing("watch").unwrap().unwrap();
        assert!(!watch.merge);
        assert_eq!(watch.merge_sha.as_ref(), Some(&other.head));
        assert_eq!(watch.sessions.len(), 1);
    }

    #[test]
    fn landing_preferences_match_one_host_forge_repository_and_branch() {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        let repo = "https://github.com/o/r";
        db.set_landing_preference(HOST, repo, "MAIN", Some("review"))
            .unwrap();
        for (host, target, base) in [
            ("other", repo, "MAIN"),
            (HOST, repo, "main"),
            (HOST, "https://github.com/other/r", "MAIN"),
            (HOST, "https://git.example/o/r", "MAIN"),
        ] {
            assert_eq!(db.landing_preference(host, target, base).unwrap(), None);
        }
        assert_eq!(
            db.landing_preference(HOST, repo, "MAIN")
                .unwrap()
                .as_deref(),
            Some("review")
        );
        db.set_landing_preference(HOST, repo, "MAIN", Some("draft"))
            .unwrap();
        assert_eq!(
            db.landing_preference(HOST, repo, "MAIN")
                .unwrap()
                .as_deref(),
            Some("draft")
        );
        db.set_landing_preference(HOST, repo, "MAIN", None).unwrap();
        assert_eq!(db.landing_preference(HOST, repo, "MAIN").unwrap(), None);
    }

    #[test]
    fn a_failed_waiter_save_or_inbox_transfer_can_be_retried() {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        let (before, _) = db.landing_register(&new("l1", 84, "first"), 100).unwrap();
        let recipient = db.landing_recipient("first", Some("wrapper-1"));
        let waiting = [LandingWaitMessage {
            recipient: &recipient,
            key: "landing/l1/merged",
            text: "Pull request o/r#84 merged.",
            merge_only: false,
        }];
        let step = save("l1", "merged", None);
        let commit = || db.landing_save_with_waiters(&step, 110, 1, &waiting);
        let release = || db.landing_release_waiters(HOST, |_, _, _, _| false);
        let sql = |stmt: &str| db.lock().conn.exec_batch(stmt).unwrap();

        sql(
            "CREATE TEMP TRIGGER fail_save BEFORE INSERT ON landing_wait_messages
             BEGIN SELECT RAISE(ABORT, 'interrupted save'); END;",
        );
        assert!(commit().is_err());
        assert_eq!(db.landing("l1").unwrap().unwrap(), before);
        sql("DROP TRIGGER fail_save");
        assert!(commit().unwrap());
        assert!(db.inbox("first").unwrap().is_empty());

        // Fail between inserting the line and retiring the saved copy.
        sql(
            "CREATE TEMP TRIGGER fail_transfer BEFORE DELETE ON landing_wait_messages
             BEGIN SELECT RAISE(ABORT, 'interrupted transfer'); END;",
        );
        assert!(release().is_err());
        assert!(db.inbox("first").unwrap().is_empty());
        sql("DROP TRIGGER fail_transfer");
        release().unwrap();
        release().unwrap();
        let rows = db.inbox("first").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, waiting[0].key);
    }

    #[test]
    fn a_session_has_the_landings_that_its_own_conversation_asked_for() {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        let elsewhere = NewLanding {
            host: "another",
            ..new("l5", 5, "first")
        };
        for (landing, at) in [
            (new("l1", 1, "first"), 100),
            (new("l2", 2, "first"), 110),
            (new("l2", 2, "second"), 120),
            (new("l3", 3, "second"), 130),
            (elsewhere, 140),
        ] {
            db.landing_register(&landing, at).unwrap();
        }
        let of = |session: &str| -> Vec<String> {
            let rows = db.landings_of(HOST, session, 8).unwrap();
            rows.into_iter().map(|row| row.id).collect()
        };
        assert_eq!(of("first"), ["l2", "l1"]);
        assert_eq!(of("second"), ["l3", "l2"]);
        assert!(of("third").is_empty());
        assert_eq!(db.landings_of(HOST, "first", 1).unwrap()[0].id, "l2");

        // `/new` in the terminal begins another conversation.
        db.inbox_reset("elsewhere", Some("first"), 150).unwrap();
        assert!(of("first").is_empty());
        assert_eq!(of("second"), ["l3", "l2"]);
    }

    #[test]
    fn a_waiter_confirms_only_its_sequence_and_the_kind_it_requested() {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        db.landing_register(&new("l1", 84, "first"), 100).unwrap();
        let recipient = db.landing_recipient("first", Some("wrapper-1"));
        let step = save("l1", "checking", Some(120));
        for (seq, key, merge_only) in [
            (1, "landing/l1/failed/one", false),
            (2, "landing/l1/merge_failed/two", true),
            (3, "landing/l1/failed/three", false),
        ] {
            let message = LandingWaitMessage {
                recipient: &recipient,
                key,
                text: "Check failed.",
                merge_only,
            };
            db.landing_save_with_waiters(&step, 100 + seq, seq, &[message])
                .unwrap();
        }
        db.landing_ack_waiter("l1", &recipient, 2, false).unwrap();
        db.landing_release_waiters("other", |_, _, _, _| false)
            .unwrap();
        assert!(db.inbox("first").unwrap().is_empty());
        db.landing_release_waiters(HOST, |_, _, _, _| false)
            .unwrap();
        let rows = db.inbox("first").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "landing/l1/merge_failed/two");
        assert_eq!(rows[1].id, "landing/l1/failed/three");
    }

    #[test]
    fn a_registration_cannot_change_a_running_watch_on_another_forge() {
        for url in [
            "https://git.example/o/r/pull/84",
            "https://gitlab.com/o/r/-/merge_requests/84",
        ] {
            let store = VaporStore::open_in_memory(HOST).unwrap();
            let watch = NewLanding {
                url,
                merge: false,
                ..new("old", 84, "first")
            };
            let (before, _) = store.landing_register(&watch, 100).unwrap();
            let request = NewLanding {
                upgrade_merge: true,
                merge_method: "rebase",
                ..new("fresh", 84, "second")
            };
            // Another registration can win the race during the forge lookup.
            assert_eq!(
                store.landing_join_checked(&request, false, 110).unwrap(),
                LandingJoin::DifferentUrl
            );
            let watch_only = NewLanding {
                merge: false,
                upgrade_merge: false,
                ..request
            };
            assert!(store.landing_register(&watch_only, 120).is_err());
            assert_eq!(store.landing("old").unwrap().unwrap(), before);

            // Once the watch ends, the old key can serve a fresh landing.
            store
                .landing_save(&save("old", "abandoned", None), 130)
                .unwrap();
            let (after, created) = store.landing_register(&request, 140).unwrap();
            assert!(created && after.merge);
            assert_eq!(after.url, request.url);
            assert!(store.landing("old").unwrap().is_none());
        }
    }

    #[test]
    fn registering_creates_joins_and_replaces_a_finished_landing() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let (row, created) = store
            .landing_register(&new("l1", 84, "record-1"), 100)
            .unwrap();
        assert!(created);
        assert_eq!((row.id.as_str(), row.pr, row.merge), ("l1", 84, true));
        assert_eq!((row.created, row.next_poll), (100, Some(100)));
        assert_eq!(row.sessions.len(), 1);
        assert_eq!(
            row.sessions[0].wrapper_session.as_deref(),
            Some("wrapper-1")
        );

        // A second session joins the same landing, keeps its id and state, and its
        // watch-only choice applies.
        assert!(
            store
                .landing_save(&save("l1", "failed", Some(500)), 110)
                .unwrap()
        );
        let second = NewLanding {
            merge: false,
            session: Some(("record-2", None)),
            ..new("ignored", 84, "")
        };
        let (row, created) = store.landing_register(&second, 120).unwrap();
        assert!(!created);
        assert_eq!((row.id.as_str(), row.phase.as_str()), ("l1", "failed"));
        assert_eq!(row.state_json, r#"{"n":1}"#);
        assert_eq!(
            (row.merge, row.next_poll, row.created),
            (false, Some(120), 100)
        );
        let sessions: Vec<&str> = row.sessions.iter().map(|s| s.session.as_str()).collect();
        assert_eq!(sessions, ["record-1", "record-2"]);
        // The same session again moves to the end as the newest, once.
        let (row, _) = store
            .landing_register(&new("ignored", 84, "record-1"), 130)
            .unwrap();
        let sessions: Vec<&str> = row.sessions.iter().map(|s| s.session.as_str()).collect();
        assert_eq!(sessions, ["record-2", "record-1"]);
        // That registration asked to merge: a landing that only watches stays so.
        assert!(!row.merge);
        // An explicit `--merge` upgrade switches the running watch-only landing to merge
        // in place and records its merge method.
        let upgrade = NewLanding {
            merge: true,
            merge_method: "rebase",
            upgrade_merge: true,
            ..new("ignored", 84, "record-1")
        };
        let (row, created) = store.landing_register(&upgrade, 135).unwrap();
        assert!(!created);
        assert!(row.merge);
        assert_eq!(row.merge_method, "rebase");
        // A plain join with default squash keeps the existing non-default merge method.
        let (row, _) = store
            .landing_register(&new("ignored", 84, "record-2"), 138)
            .unwrap();
        assert!(row.merge);
        assert_eq!(row.merge_method, "rebase");

        // Another pull request, and the same one on another host, are their own.
        assert!(
            store
                .landing_register(&new("l2", 85, "record-1"), 140)
                .unwrap()
                .1
        );
        let elsewhere = NewLanding {
            host: "other",
            ..new("l3", 84, "record-9")
        };
        assert!(store.landing_register(&elsewhere, 150).unwrap().1);
        assert_eq!(store.landings(HOST, 10).unwrap().len(), 2);
        assert_eq!(store.landings("other", 10).unwrap().len(), 1);

        // Once over, the next registration starts a new landing under a new id.
        assert!(
            store
                .landing_save(&save("l1", "merged", None), 160)
                .unwrap()
        );
        let (row, created) = store
            .landing_register(&new("l4", 84, "record-5"), 170)
            .unwrap();
        assert!(created);
        assert_eq!((row.id.as_str(), row.phase.as_str()), ("l4", "checking"));
        assert_eq!((row.head_sha, row.created), (None, 170));
        assert_eq!(row.sessions.len(), 1);
        assert_eq!(store.landing("l1").unwrap(), None);
        // A pull request number the forge cannot have is refused by the table.
        assert!(
            store
                .landing_register(&new("l5", 0, "record-1"), 180)
                .is_err()
        );
    }

    #[test]
    fn shepherd_pr_keeps_an_older_active_watch_ahead_of_recent_merges() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        for (id, pr) in [("old", 1), ("new", 2)] {
            store
                .landing_register(&new(id, pr, "record-1"), pr)
                .unwrap();
        }
        store.landing_save(&save("new", "merged", None), 3).unwrap();
        assert_eq!(store.landings(HOST, 1).unwrap()[0].id, "new");
        assert_eq!(store.landings_for_sweep(HOST, 1).unwrap()[0].id, "old");
        assert_eq!(store.landings_for_sweep(HOST, 2).unwrap().len(), 2);
    }

    #[test]
    fn due_landings_come_longest_overdue_first_and_finished_ones_never() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        assert_eq!(store.landing_next_due(HOST).unwrap(), None);
        for (id, pr) in [("a", 1), ("b", 2), ("c", 3), ("d", 4)] {
            store
                .landing_register(&new(id, pr, "record-1"), 100)
                .unwrap();
        }
        store
            .landing_save(&save("a", "checking", Some(300)), 100)
            .unwrap();
        store
            .landing_save(&save("b", "checking", Some(200)), 100)
            .unwrap();
        store.landing_save(&save("c", "merged", None), 100).unwrap();
        store
            .landing_save(&save("d", "checking", Some(900)), 100)
            .unwrap();
        let ids = |now, limit| -> Vec<String> {
            let due = store.landing_due(HOST, now, limit).unwrap();
            due.into_iter().map(|row| row.id).collect()
        };
        assert!(ids(199, 10).is_empty());
        assert_eq!(ids(200, 10), ["b"]);
        assert_eq!(ids(5_000, 10), ["b", "a", "d"]);
        assert_eq!(ids(5_000, 2), ["b", "a"]);
        assert!(store.landing_due("other", 5_000, 10).unwrap().is_empty());
        assert_eq!(store.landing_next_due(HOST).unwrap(), Some(200));

        let stored = store.landing("a").unwrap().unwrap();
        assert_eq!(stored.head_sha.as_deref(), Some("aaa1"));
        assert_eq!((stored.updated, stored.merge_sha), (100, None));
        // Saving a landing that was removed changes nothing.
        assert!(store.landing_remove("b").unwrap());
        assert!(!store.landing_remove("b").unwrap());
        assert!(
            !store
                .landing_save(&save("b", "checking", Some(1)), 100)
                .unwrap()
        );
        assert_eq!(store.landing_next_due(HOST).unwrap(), Some(300));
        assert_eq!(store.landings(HOST, 10).unwrap().len(), 3);
        assert_eq!(store.landings(HOST, 2).unwrap().len(), 2);

        // Only landings that ended before the horizon are pruned, on their host.
        assert!(store.landing_prune(HOST, 100).unwrap().is_empty());
        assert!(store.landing_prune("other", 5_000).unwrap().is_empty());
        assert_eq!(store.landing_prune(HOST, 101).unwrap(), ["c"]);
        assert!(store.landing("c").unwrap().is_none());
        let left: Vec<String> = store
            .landings(HOST, 10)
            .unwrap()
            .into_iter()
            .map(|row| row.id)
            .collect();
        assert_eq!(left.len(), 2);
        assert!(left.contains(&"a".to_owned()) && left.contains(&"d".to_owned()));
    }

    #[test]
    fn late_session_messages_stay_in_history_without_blocking_the_next_claim() {
        use MessageDeliveryMode::{BtwSideChat, MainTurn, UrgentInterrupt};
        for (id, mode) in [("msg/q", BtwSideChat), ("reply/q/1", UrgentInterrupt)] {
            let store = VaporStore::open_in_memory(HOST).unwrap();
            let add = |key, delivery_mode, at| {
                let meta = InboxMessageMeta {
                    delivery_mode,
                    ..Default::default()
                };
                store
                    .inbox_put_with_meta(&put(key, "Status?"), Some(&meta), at)
                    .unwrap();
            };
            add(id, mode, 100);
            add("msg/main", MainTurn, 100);
            add("landing/review", BtwSideChat, 100);
            let now = 100 + INBOX_CLAIM_SECS;
            // The sender need not wait for the next wrapper poll.
            let delivery = |at| store.peer_status(id, None, at).unwrap().unwrap().delivery;
            assert_eq!(delivery(now - 1), vapor_proto::MessageDelivery::Queued);
            assert_eq!(delivery(now), vapor_proto::MessageDelivery::Expired);
            for expected in ["msg/main", "landing/review"] {
                let (key, _) = store.inbox_claim("wrapper-1", now).unwrap().unwrap();
                assert_eq!(key, expected);
                assert!(store.inbox_settle("wrapper-1", &key, "sent", now).unwrap());
            }
            let rows = store.inbox("record-1").unwrap();
            assert_eq!((&*rows[0].text, &*rows[0].state), ("Status?", "failed"));
            assert_eq!(rows[0].outcome.as_deref(), Some("expired"));
            assert_eq!(delivery(now + 1), vapor_proto::MessageDelivery::Expired);
            assert_eq!(rows[0].claimed_at, None);
        }
    }

    #[test]
    fn a_message_that_is_offered_again_says_so() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let meta = InboxMessageMeta::default();
        store
            .inbox_put_with_meta(&put("msg/q", "Status?"), Some(&meta), 100)
            .unwrap();
        let offered = |now| {
            let message = store.inbox_claim_message("wrapper-1", now, |waiting, _| {
                let claim = waiting.first().map(|first| InboxClaim {
                    id: first.id.clone(),
                    text: first.text.clone(),
                    carries: Vec::new(),
                });
                let drop = Vec::new();
                Ok(InboxPlan {
                    drop,
                    claim,
                    read_batch: false,
                })
            });
            message.unwrap().map(|message| message.offered_before)
        };
        assert_eq!(offered(101), Some(false));
        // The session can still have it.
        assert_eq!(offered(102), None);
        assert_eq!(offered(101 + INBOX_CLAIM_SECS), Some(true));
    }

    #[test]
    fn a_lost_claim_cannot_extend_an_urgent_messages_lifetime() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let meta = InboxMessageMeta {
            delivery_mode: MessageDeliveryMode::UrgentInterrupt,
            ..Default::default()
        };
        store
            .inbox_put_with_meta(&put("msg/q", "Status?"), Some(&meta), 100)
            .unwrap();
        assert!(store.inbox_claim("wrapper-1", 101).unwrap().is_some());
        assert_eq!(
            store
                .inbox_claim("wrapper-1", 101 + INBOX_CLAIM_SECS)
                .unwrap(),
            None
        );
        let rows = store.inbox("record-1").unwrap();
        assert_eq!(rows[0].claimed_at, Some(101));
        assert_eq!(rows[0].outcome.as_deref(), Some("expired"));
    }

    #[test]
    fn a_failed_side_message_cannot_reappear_as_a_main_turn() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        store
            .inner
            .lock()
            .unwrap()
            .conn
            .exec_batch(
                "CREATE TEMP TRIGGER reject_meta BEFORE INSERT ON session_inbox_meta
             BEGIN SELECT RAISE(ABORT, 'interrupted metadata write'); END",
            )
            .unwrap();
        let msg = put("msg/1", "Which build passed?");
        let meta = InboxMessageMeta {
            message_id: msg.id.into(),
            delivery_mode: MessageDeliveryMode::BtwSideChat,
            correlation_id: Some("build".into()),
            created: 100,
            ..Default::default()
        };
        assert!(store.inbox_put_with_meta(&msg, Some(&meta), 100).is_err());
        assert_eq!(store.inbox_claim("wrapper-1", 101).unwrap(), None);
        store
            .inner
            .lock()
            .unwrap()
            .conn
            .exec_batch("DROP TRIGGER reject_meta")
            .unwrap();
        assert!(store.inbox_put_with_meta(&msg, Some(&meta), 102).unwrap());
        assert!(
            !store
                .inbox_put_with_meta(&msg, Some(&InboxMessageMeta::default()), 103)
                .unwrap()
        );
        let message = store
            .inbox_claim_message("wrapper-1", 104, |waiting, _| {
                assert_eq!(waiting.len(), 1);
                assert_eq!(waiting[0].delivery_mode, MessageDeliveryMode::BtwSideChat);
                Ok(InboxPlan {
                    claim: Some(InboxClaim {
                        id: waiting[0].id.clone(),
                        text: waiting[0].text.clone(),
                        carries: vec![],
                    }),
                    ..Default::default()
                })
            })
            .unwrap()
            .unwrap();
        assert_eq!(message.delivery_mode, MessageDeliveryMode::BtwSideChat);
        assert_eq!(message.correlation_id, meta.correlation_id);
        assert_eq!(store.inbox_meta_get(msg.id).unwrap().unwrap().created, 102);
    }

    #[test]
    fn a_message_is_stored_once_per_key_and_typed_one_at_a_time() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        assert_eq!(store.inbox_claim("wrapper-1", 100).unwrap(), None);
        assert!(store.inbox_put(&put("k/1", "first"), 100).unwrap());
        assert!(!store.inbox_put(&put("k/1", "again"), 101).unwrap());
        assert!(store.inbox_put(&put("k/2", "second"), 100).unwrap());
        // Another wrapper session sees none of it.
        assert_eq!(store.inbox_claim("wrapper-2", 105).unwrap(), None);

        let first = store.inbox_claim("wrapper-1", 105).unwrap();
        assert_eq!(first, Some(("k/1".to_owned(), "first".to_owned())));
        // While one is claimed, the next waits.
        assert_eq!(store.inbox_claim("wrapper-1", 110).unwrap(), None);
        // Only the claiming session settles it.
        assert!(!store.inbox_settle("wrapper-2", "k/1", "sent", 111).unwrap());
        assert!(store.inbox_settle("wrapper-1", "k/1", "sent", 112).unwrap());
        assert!(!store.inbox_settle("wrapper-1", "k/1", "sent", 113).unwrap());
        let second = store.inbox_claim("wrapper-1", 115).unwrap();
        assert_eq!(second, Some(("k/2".to_owned(), "second".to_owned())));
        assert!(
            store
                .inbox_settle("wrapper-1", "k/2", "session ended", 116)
                .unwrap()
        );
        assert_eq!(store.inbox_claim("wrapper-1", 120).unwrap(), None);

        let rows = store.inbox("record-1").unwrap();
        let seen: Vec<(&str, &str, Option<&str>)> = rows
            .iter()
            .map(|r| (r.id.as_str(), r.state.as_str(), r.outcome.as_deref()))
            .collect();
        assert_eq!(
            seen,
            [
                ("k/1", "delivered", Some("sent")),
                ("k/2", "failed", Some("session ended")),
            ]
        );
        assert_eq!(
            (rows[0].claimed_at, rows[0].settled_at),
            (Some(105), Some(112))
        );
        // A settled key stays taken: the same event is never sent again.
        assert!(!store.inbox_put(&put("k/1", "first"), 200).unwrap());
        assert!(store.inbox_put(&put("k/3", "third"), 200).unwrap());
        assert!(
            store
                .inbox_settle("wrapper-1", "k/3", "left_in_editor", 201)
                .unwrap()
        );
        // Typed and never submitted is not a delivery, and neither is any outcome a
        // wrapper reports for a message it gave up.
        let third = &store.inbox("record-1").unwrap()[2];
        assert_eq!(
            (third.state.as_str(), third.outcome.as_deref()),
            ("failed", Some("left_in_editor"))
        );
        for (n, outcome) in ["session_ended", "write_failed", "empty", "unconfirmed"]
            .into_iter()
            .enumerate()
        {
            let key = format!("gave-up/{n}");
            assert!(store.inbox_put(&put(&key, "text"), 300).unwrap());
            let claimed = store.inbox_claim("wrapper-1", 301).unwrap().unwrap();
            assert_eq!(claimed.0, key);
            assert!(store.inbox_settle("wrapper-1", &key, outcome, 302).unwrap());
            let rows = store.inbox("record-1").unwrap();
            let row = rows.iter().find(|r| r.id == key).unwrap();
            assert_eq!(
                (row.state.as_str(), row.outcome.as_deref()),
                ("failed", Some(outcome))
            );
        }
    }

    #[test]
    fn an_unsettled_claim_returns_to_the_queue_after_two_minutes() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        store.inbox_put(&put("k/1", "first"), 100).unwrap();
        store.inbox_put(&put("k/2", "second"), 101).unwrap();
        assert!(store.inbox_claim("wrapper-1", 200).unwrap().is_some());
        assert_eq!(
            store
                .inbox_claim("wrapper-1", 200 + INBOX_CLAIM_SECS - 1)
                .unwrap(),
            None
        );
        // The wrapper never settled: the same message, before the one behind it.
        let again = store
            .inbox_claim("wrapper-1", 200 + INBOX_CLAIM_SECS)
            .unwrap();
        assert_eq!(again.unwrap().0, "k/1");
        // A clock before the epoch's first two minutes never underflows.
        assert_eq!(store.inbox_claim("wrapper-1", 0).unwrap(), None);

        // Its claim timed out and nobody claimed it since: a late settle still counts.
        let store = VaporStore::open_in_memory(HOST).unwrap();
        store.inbox_put(&put("k/1", "first"), 100).unwrap();
        store.inbox_claim("wrapper-1", 200).unwrap();
        store.inbox_put(&put("k/2", "second"), 400).unwrap();
        assert!(store.inbox_settle("wrapper-1", "k/1", "sent", 500).unwrap());
        assert_eq!(
            store.inbox_claim("wrapper-1", 500).unwrap().unwrap().0,
            "k/2"
        );
    }

    fn states(store: &VaporStore) -> Vec<(String, String, Option<String>)> {
        store
            .inbox("record-1")
            .unwrap()
            .into_iter()
            .map(|r| (r.id, r.state, r.outcome))
            .collect()
    }

    fn row(id: &str, state: &str, outcome: Option<&str>) -> (String, String, Option<String>) {
        (id.to_owned(), state.to_owned(), outcome.map(str::to_owned))
    }

    #[test]
    fn a_plan_drops_messages_untyped_and_one_line_carries_others() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        store
            .landing_register(&new("l1", 84, "record-1"), 90)
            .unwrap();
        for (id, at) in [("k/1", 100), ("k/2", 101), ("k/3", 102), ("k/4", 103)] {
            store.inbox_put(&put(id, id), at).unwrap();
        }
        let plan =
            |waiting: &[InboxRow],
             landing: &mut dyn FnMut(&str) -> Result<Option<LandingRow>, String>| {
                // The plan sees the queued messages, the oldest first, and the landings.
                let ids: Vec<&str> = waiting.iter().map(|r| r.id.as_str()).collect();
                assert_eq!(ids, ["k/1", "k/2", "k/3", "k/4"]);
                assert_eq!(landing("l1")?.unwrap().repo, "o/r");
                assert!(landing("l9")?.is_none());
                Ok(InboxPlan {
                    read_batch: false,
                    drop: vec![("k/1".into(), INBOX_STALE.into())],
                    claim: Some(InboxClaim {
                        id: "k/2".into(),
                        text: "k/2 and k/4".into(),
                        carries: vec!["k/4".into(), "k/1".into()],
                    }),
                })
            };
        let claimed = store.inbox_claim_with("wrapper-1", 200, plan).unwrap();
        assert_eq!(claimed, Some(("k/2".into(), "k/2 and k/4".into())));
        // Held: nothing more until it is settled, and the plan is not asked.
        let held = store.inbox_claim_with("wrapper-1", 201, |_, _| unreachable!());
        assert_eq!(held.unwrap(), None);
        assert!(store.inbox_settle("wrapper-1", "k/2", "sent", 202).unwrap());
        assert_eq!(
            states(&store),
            [
                row("k/1", "failed", Some(INBOX_STALE)),
                row("k/2", "delivered", Some("sent")),
                row("k/3", "queued", None),
                row("k/4", "delivered", Some(INBOX_COALESCED)),
            ]
        );
        // A carried message cannot be settled on its own once its carrier was.
        assert!(!store.inbox_settle("wrapper-1", "k/4", "sent", 203).unwrap());
        assert_eq!(
            store.inbox_claim("wrapper-1", 204).unwrap().unwrap().0,
            "k/3"
        );
        // A claim of a message that is not queued claims nothing.
        assert!(
            store
                .inbox_settle("wrapper-1", "k/3", "left_in_editor", 205)
                .unwrap()
        );
        store.inbox_put(&put("k/5", "k/5"), 206).unwrap();
        let stale = store.inbox_claim_with("wrapper-1", 207, |_, _| {
            Ok(InboxPlan {
                read_batch: false,
                drop: Vec::new(),
                claim: Some(InboxClaim {
                    id: "k/3".into(),
                    text: "again".into(),
                    carries: Vec::new(),
                }),
            })
        });
        assert_eq!(stale.unwrap(), None);
        assert_eq!(
            states(&store)[2],
            row("k/3", "failed", Some("left_in_editor"))
        );
    }

    #[test]
    fn a_carrier_that_is_never_settled_returns_with_what_it_carried() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        store.inbox_put(&put("k/1", "first"), 100).unwrap();
        store.inbox_put(&put("k/2", "second"), 101).unwrap();
        let carry =
            |_: &[InboxRow], _: &mut dyn FnMut(&str) -> Result<Option<LandingRow>, String>| {
                Ok(InboxPlan {
                    read_batch: false,
                    drop: Vec::new(),
                    claim: Some(InboxClaim {
                        id: "k/1".into(),
                        text: "both".into(),
                        carries: vec!["k/2".into()],
                    }),
                })
            };
        assert!(
            store
                .inbox_claim_with("wrapper-1", 200, carry)
                .unwrap()
                .is_some()
        );
        // Both return to the queue together, and the next plan sees both.
        let back = store
            .inbox_claim("wrapper-1", 200 + INBOX_CLAIM_SECS)
            .unwrap();
        assert_eq!(back.unwrap().0, "k/1");
        assert!(store.inbox_settle("wrapper-1", "k/1", "sent", 400).unwrap());
        // The second was not carried this time: it waits for its own turn.
        assert_eq!(states(&store)[1], row("k/2", "queued", None));
        assert!(
            store
                .inbox_settle("wrapper-1", "k/1", "sent", 401)
                .is_ok_and(|s| !s)
        );
        // A carrier that reached nobody fails what it carried.
        store.inbox_put(&put("k/3", "third"), 450).unwrap();
        let carry =
            |_: &[InboxRow], _: &mut dyn FnMut(&str) -> Result<Option<LandingRow>, String>| {
                Ok(InboxPlan {
                    read_batch: false,
                    drop: Vec::new(),
                    claim: Some(InboxClaim {
                        id: "k/2".into(),
                        text: "both".into(),
                        carries: vec!["k/3".into()],
                    }),
                })
            };
        assert!(
            store
                .inbox_claim_with("wrapper-1", 500, carry)
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .inbox_settle("wrapper-1", "k/2", "left_in_editor", 501)
                .unwrap()
        );
        assert_eq!(
            states(&store)[1..],
            [
                row("k/2", "failed", Some("left_in_editor")),
                row("k/3", "failed", Some(INBOX_COALESCED)),
            ]
        );
    }

    #[test]
    fn old_messages_are_deleted_when_a_new_one_arrives() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        store.inbox_put(&put("old/settled", "a"), 100).unwrap();
        store.inbox_claim("wrapper-1", 100).unwrap();
        store
            .inbox_settle("wrapper-1", "old/settled", "sent", 100)
            .unwrap();
        let side = InboxMessageMeta {
            delivery_mode: MessageDeliveryMode::BtwSideChat,
            ..Default::default()
        };
        store
            .inbox_put_with_meta(&put("old/queued", "b"), Some(&side), 100)
            .unwrap();
        store.inbox_put(&put("kept", "c"), 200).unwrap();
        assert_eq!(store.inbox("record-1").unwrap().len(), 3);
        store
            .inbox_put(&put("new", "d"), 199 + INBOX_KEEP_SECS)
            .unwrap();
        let ids: Vec<String> = store
            .inbox("record-1")
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(ids, ["kept", "new"]);
        assert_eq!(store.inbox_meta_get("old/queued").unwrap(), None);
    }

    #[test]
    fn a_cancel_is_stored_until_the_landing_ends_and_a_step_does_not_lose_it() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        store
            .landing_register(&new("l1", 84, "record-1"), 100)
            .unwrap();
        store
            .landing_save(&save("l1", "merging", Some(500)), 110)
            .unwrap();
        assert_eq!(store.landing("l1").unwrap().unwrap().cancel_requested, None);
        assert!(store.landing_cancel("l1", 200).unwrap());
        // Asked twice: the first time stands, and the landing is due again.
        assert!(store.landing_cancel("l1", 300).unwrap());
        let row = store.landing("l1").unwrap().unwrap();
        assert_eq!(
            (row.cancel_requested, row.next_poll),
            (Some(200), Some(300))
        );
        // A step stored meanwhile keeps the cancel, and the merge it recorded
        // apart from the step is the step's to keep or replace.
        assert!(store.landing_merge_sha("l1", Some("bbb2")).unwrap());
        store
            .landing_save(&save("l1", "merging", Some(900)), 310)
            .unwrap();
        let row = store.landing("l1").unwrap().unwrap();
        assert_eq!((row.cancel_requested, row.merge_sha), (Some(200), None));
        // The cancel wins over a registration: nothing joins, nothing changes.
        let before = store.landing("l1").unwrap();
        assert_eq!(
            store.landing_join(&new("l2", 84, "record-2"), 330).unwrap(),
            None
        );
        assert!(
            store
                .landing_register(&new("l2", 84, "record-2"), 330)
                .is_err()
        );
        assert_eq!(store.landing("l1").unwrap(), before);
        // Over: nothing is left to cancel, and the pull request has none running.
        store
            .landing_save(&save("l1", "abandoned", None), 320)
            .unwrap();
        assert!(!store.landing_cancel("l1", 400).unwrap());
        assert!(!store.landing_cancel("unknown", 400).unwrap());
        assert!(!store.landing_merge_sha("unknown", None).unwrap());
        // A landing that is over is replaced as before.
        let (row, created) = store
            .landing_join(&new("l2", 84, "record-2"), 410)
            .unwrap()
            .unwrap();
        assert_eq!(
            (row.id.as_str(), created, row.cancel_requested),
            ("l2", true, None)
        );
        // The column is added once, however often the file is opened.
        let guard = store.inner.lock().unwrap();
        migrate(&guard.conn).unwrap();
        migrate(&guard.conn).unwrap();
    }

    #[test]
    fn a_wrapper_session_that_asked_for_messages_is_remembered() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        assert!(!store.inbox_reader("wrapper-1").unwrap());
        store.inbox_reader_put("wrapper-1", 100).unwrap();
        store.inbox_reader_put("wrapper-1", 200).unwrap();
        assert!(store.inbox_reader("wrapper-1").unwrap());
        assert!(!store.inbox_reader("wrapper-2").unwrap());
        // A later put forgets the ones last recorded long before it.
        store
            .inbox_reader_put("wrapper-2", 201 + INBOX_READER_KEEP_SECS)
            .unwrap();
        assert!(!store.inbox_reader("wrapper-1").unwrap());
        assert!(store.inbox_reader("wrapper-2").unwrap());
    }

    #[test]
    fn landings_and_messages_survive_reopening_the_file() {
        let dir = std::env::temp_dir().join(format!("vapor-store-landings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("vapor.db");
        {
            let store = VaporStore::open(&path, HOST).unwrap();
            store
                .landing_register(&new("l1", 84, "record-1"), 100)
                .unwrap();
            let mut step = save("l1", "merging", Some(160));
            step.merge_sha = Some("aaa1");
            assert!(store.landing_save(&step, 140).unwrap());
            store.inbox_put(&put("k/1", "first"), 100).unwrap();
            store.inbox_put(&put("k/2", "second"), 101).unwrap();
            assert!(store.inbox_claim("wrapper-1", 150).unwrap().is_some());
        }
        // Opening twice more runs the table script again and keeps every row.
        for _ in 0..2 {
            let store = VaporStore::open(&path, HOST).unwrap();
            let row = store.landing("l1").unwrap().unwrap();
            assert_eq!((row.phase.as_str(), row.next_poll), ("merging", Some(160)));
            assert_eq!(row.merge_sha.as_deref(), Some("aaa1"));
            assert_eq!(row.state_json, r#"{"n":1}"#);
            assert_eq!(row.sessions[0].session, "record-1");
            assert_eq!(store.landing_due(HOST, 160, 4).unwrap().len(), 1);
            // The claim made before the restart still holds, then times out.
            assert_eq!(store.inbox_claim("wrapper-1", 160).unwrap(), None);
            assert!(!store.inbox_put(&put("k/1", "first"), 160).unwrap());
        }
        let store = VaporStore::open(&path, HOST).unwrap();
        let again = store
            .inbox_claim("wrapper-1", 150 + INBOX_CLAIM_SECS)
            .unwrap();
        assert_eq!(again.unwrap().0, "k/1");
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn join_reviewed(db: &VaporStore, request: &NewLanding<'_>, head: &str, now: u64) {
        let review = LandingReview {
            head: head.into(),
            base: "main".into(),
        };
        let before = db
            .landing_for_pr(request.host, request.repo, request.pr)
            .unwrap();
        let joined = db
            .landing_join_after_lookup(
                request,
                request.session.is_some(),
                now,
                None,
                before.as_ref(),
                Some(&review),
            )
            .unwrap();
        let LandingJoin::Joined(row, created) = joined else {
            panic!("reviewed request failed to join")
        };
        assert_eq!(created, before.is_none());
        assert!(row.merge);
        assert_eq!(row.review.as_ref(), Some(&review));
    }

    #[test]
    fn a_new_attempt_cannot_reuse_an_old_enable_event() {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        let request = new("watch", 84, "session");
        join_reviewed(&db, &request, "aaa1", 100);
        assert!(
            db.landing_begin_merge("watch", "aaa1", Some("main"))
                .unwrap()
        );
        db.landing_confirm_merge("watch", "aaa1", "event-1")
            .unwrap();
        let read = || db.landing("watch").unwrap().unwrap().merge_event;
        assert_eq!(read().as_deref(), Some("event-1"));
        join_reviewed(&db, &request, "bbb2", 101);
        assert!(
            db.landing_begin_merge("watch", "bbb2", Some("main"))
                .unwrap()
        );
        db.landing_confirm_merge("watch", "aaa1", "late").unwrap();
        assert_eq!(read(), None);
        db.landing_confirm_merge("watch", "bbb2", "event-2")
            .unwrap();
        assert!(
            db.landing_begin_merge("watch", "bbb2", Some("main"))
                .unwrap()
        );
        assert_eq!(read(), None);
    }

    #[test]
    fn leaving_a_finished_watch_preserves_the_record_of_who_landed_it() {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        db.landing_register(&new("done", 84, "a"), 100).unwrap();
        db.landing_register(&new("done", 84, "b"), 101).unwrap();
        db.landing_save(&save("done", "merged", None), 102).unwrap();
        let before = db.landing("done").unwrap();
        db.landing_leave("done", "a", 103).unwrap();
        assert_eq!(db.landing("done").unwrap(), before);
    }

    #[test]
    fn migration_keeps_each_reviewed_merge_with_its_sessions_or_the_person() {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        join_reviewed(&db, &new("shared", 84, "a"), "aaa1", 10);
        join_reviewed(&db, &new("shared", 84, "b"), "aaa1", 10);
        join_reviewed(
            &db,
            &NewLanding {
                session: None,
                ..new("person", 85, "")
            },
            "aaa1",
            10,
        );
        db.landing_register(
            &NewLanding {
                merge: false,
                ..new("watch", 86, "c")
            },
            10,
        )
        .unwrap();
        {
            let guard = db.lock();
            // A rollback can leave a reviewed merge without any recorded owners.
            guard
                .conn
                .exec_batch(
                    "ALTER TABLE landing_sessions DROP COLUMN wants_merge;
                 ALTER TABLE landings DROP COLUMN person_merge;
                 ALTER TABLE landings DROP COLUMN person_watch;",
                )
                .unwrap();
            migrate(&guard.conn).unwrap();
        }
        for (id, pr) in [("shared", 84), ("person", 85), ("watch", 86)] {
            let join = NewLanding {
                upgrade_merge: true,
                ..new("new", pr, "later")
            };
            join_reviewed(&db, &join, "aaa1", 11);
            // Another open must not turn the watch-only session into an owner.
            migrate(&db.lock().conn).unwrap();
            assert_eq!(
                db.landing_leave(id, "later", 12).unwrap(),
                LandingLeave::Left
            );
            assert_eq!(db.landing(id).unwrap().unwrap().merge, id != "watch");
        }
        db.landing_leave("shared", "a", 13).unwrap();
        assert!(db.landing("shared").unwrap().unwrap().merge);
    }

    #[test]
    fn a_merge_turned_off_by_0_7_85_stays_off_after_a_later_requester_leaves() {
        let dir = crate::TestDir::new("landing-rollback");
        let path = dir.join("vapor.db");
        {
            let db = VaporStore::open(&path, HOST).unwrap();
            let session = new("shared", 84, "a");
            join_reviewed(&db, &session, "head", 10);
            let person = NewLanding {
                session: None,
                ..session
            };
            join_reviewed(&db, &person, "head", 11);

            // The older build records its own schema mark. Its --no-merge
            // write knows nothing about either caller's individual request.
            db.lock()
                .conn
                .exec_batch(
                    "UPDATE _vapor_meta SET value = '0.7.85' WHERE key = 'schema_build';
                     UPDATE landings SET merge = 0, updated = 12, next_poll = 12 WHERE id = 'shared';",
                )
                .unwrap();
        }

        let db = VaporStore::open(&path, HOST).unwrap();
        let later = NewLanding {
            upgrade_merge: true,
            ..new("ignored", 84, "later")
        };
        join_reviewed(&db, &later, "head", 13);
        assert_eq!(
            db.landing_leave("shared", "later", 14).unwrap(),
            LandingLeave::Left
        );
        assert!(!db.landing("shared").unwrap().unwrap().merge);
        assert!(
            !db.landing_begin_merge("shared", "head", Some("main"))
                .unwrap()
        );
        // Both original watchers remain, even though neither wants a merge.
        assert_eq!(
            db.landing_leave("shared", "a", 15).unwrap(),
            LandingLeave::Left
        );
    }

    #[test]
    fn leaving_a_shared_landing_withdraws_only_the_callers_merge_request() {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        let watch = NewLanding {
            merge: false,
            ..new("watch", 84, "a")
        };
        db.landing_register(&watch, 100).unwrap();
        assert_eq!(
            db.landing_leave("watch", "b", 101).unwrap(),
            LandingLeave::Forbidden
        );
        for caller in ["b", "c"] {
            let request = NewLanding {
                upgrade_merge: true,
                ..new("ignored", 84, caller)
            };
            join_reviewed(&db, &request, "head", 102);
        }
        assert_eq!(
            db.landing_leave("watch", "b", 103).unwrap(),
            LandingLeave::Left
        );
        assert!(db.landing("watch").unwrap().unwrap().merge);
        let before = db.landing("watch").unwrap().unwrap();
        assert_eq!(
            db.landing_leave("watch", "c", 104).unwrap(),
            LandingLeave::Left
        );
        let upgrade = NewLanding {
            upgrade_merge: true,
            ..new("late", 84, "c")
        };
        assert_eq!(
            db.landing_join_after_lookup(&upgrade, true, 104, None, Some(&before), None)
                .unwrap(),
            LandingJoin::Cancelling
        );
        let row = db.landing("watch").unwrap().unwrap();
        assert!(!row.merge && row.cancel_requested.is_none());
        assert!(
            !db.landing_begin_merge("watch", "head", Some("main"))
                .unwrap()
        );
        assert_eq!(
            db.landing_leave("watch", "a", 105).unwrap(),
            LandingLeave::Last
        );
        assert_eq!(
            db.landing_join_checked(&watch, true, 106).unwrap(),
            LandingJoin::Cancelling
        );
    }

    #[test]
    fn a_new_watcher_neither_owns_nor_cancels_another_sessions_merge() {
        let store = VaporStore::open_in_memory(HOST).unwrap();

        // When no landing is running, `preserve_merge: true` with `merge: false` still creates watch-only.
        let watch_create = NewLanding {
            merge: false,
            preserve_merge: true,
            session: None,
            ..new("l-watch", 90, "")
        };
        let (created_watch, was_created) = store.landing_register(&watch_create, 100).unwrap();
        assert!(was_created);
        assert!(!created_watch.merge);
        assert_eq!(
            store.landing_for_pr(HOST, "o/r", 90).unwrap().unwrap().id,
            "l-watch"
        );

        // Joining to watch does not authorize a merge on someone else's watch.
        assert_eq!(
            store
                .landing_join_checked(&new("ignored", 90, "record-2"), true, 101)
                .unwrap(),
            LandingJoin::ForeignSession
        );
        let (owner_row, created) = store
            .landing_register(&new("l-merge", 91, "record-1"), 100)
            .unwrap();
        assert!(created && owner_row.merge);

        let foreign = NewLanding {
            merge: false,
            preserve_merge: true,
            session: Some(("record-2", Some("wrapper-2"))),
            ..new("ignored", 91, "")
        };
        assert!(matches!(
            store.landing_join_checked(&foreign, true, 110).unwrap(),
            LandingJoin::Joined(_, false)
        ));
        let shared = store.landing_for_pr(HOST, "o/r", 91).unwrap().unwrap();
        assert!(shared.merge);
        assert_eq!(shared.sessions.len(), 2);

        // The owning session (or an unconstrained join with `preserve_merge: true`) keeps `merge == true`.
        let same_owner_watch = NewLanding {
            merge: false,
            preserve_merge: true,
            session: Some(("record-1", Some("wrapper-1"))),
            ..new("ignored", 91, "")
        };
        match store
            .landing_join_checked(&same_owner_watch, true, 120)
            .unwrap()
        {
            LandingJoin::Joined(joined, false) => {
                assert!(joined.merge);
                assert_eq!(joined.next_poll, Some(120));
            }
            other => panic!("unexpected join outcome: {other:?}"),
        }
        assert_eq!(
            store.landing_leave("l-merge", "record-1", 130).unwrap(),
            LandingLeave::Left
        );
        let remaining = store.landing("l-merge").unwrap().unwrap();
        assert!(!remaining.merge);
        assert_eq!(remaining.sessions[0].session, "record-2");
    }

    #[test]
    fn a_landing_notice_must_match_its_recipient() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        store
            .landing_register(&new("l-1", 81, "record-1"), 100)
            .unwrap();
        let other = NewLanding {
            session: Some(("record-2", Some("wrapper-2"))),
            ..new("l-1", 81, "record-2")
        };
        store.landing_register(&other, 101).unwrap();
        let recipient = store.landing_recipient("record-2", Some("wrapper-2"));
        let notice = LandingNotice {
            id: "l-1",
            readers: &[recipient],
        };
        let queued = store
            .inbox_put_checked(
                &put("landing/l-1/failed/abc", "Check failed."),
                None,
                Some(notice),
                102,
            )
            .unwrap();
        assert_eq!(queued, Queued::NoSession);
        assert!(store.inbox("record-1").unwrap().is_empty());
    }

    #[test]
    fn a_detached_fallback_cannot_enter_a_new_conversation_with_the_same_record() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let landing = new("l-1", 81, "record-1");
        store.landing_register(&landing, 100).unwrap();
        let held = store.landing_recipient("record-1", Some("wrapper-1"));
        let same = store.landing_recipient("record-1", Some("wrapper-1"));
        assert!(Arc::ptr_eq(&held, &same));

        // The waiter expired before the reset, but the insert comes afterward.
        store.inbox_reset("wrapper-1", None, 101).unwrap();
        store.landing_register(&landing, 102).unwrap();
        let fresh = store.landing_recipient("record-1", Some("wrapper-1"));
        let queue = |reader: &Arc<LandingRecipient>| {
            let notice = LandingNotice {
                id: "l-1",
                readers: std::slice::from_ref(reader),
            };
            store
                .inbox_put_checked(
                    &put("landing/l-1/failed/abc", "Check failed."),
                    None,
                    Some(notice),
                    103,
                )
                .unwrap()
        };
        assert_eq!(queue(&held), Queued::NoSession);
        assert!(store.inbox("record-1").unwrap().is_empty());
        assert_eq!(queue(&fresh), Queued::Queued);
        assert_eq!(queue(&fresh), Queued::AlreadyQueued);
    }

    #[test]
    fn a_late_forge_reply_cannot_overwrite_a_new_readers_registration() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let stale = store.landing_recipient("record-1", Some("wrapper-1"));
        let other = store.landing_recipient("record-2", Some("wrapper-2"));
        store
            .inbox_reset("reattached", Some("record-1"), 110)
            .unwrap();
        let current = NewLanding {
            session: Some(("record-1", Some("reattached"))),
            ..new("current", 84, "record-1")
        };
        let (row, _) = store.landing_register(&current, 111).unwrap();
        let late = new("old", 84, "record-1");
        let LandingJoin::Joined(after, false) = store
            .landing_join_after_lookup(&late, false, 112, Some(stale), None, None)
            .unwrap()
        else {
            panic!("the watch should continue")
        };
        assert_eq!(after.sessions, row.sessions);
        let unrelated = NewLanding {
            session: Some(("record-2", Some("wrapper-2"))),
            ..new("other", 85, "record-2")
        };
        let LandingJoin::Joined(row, true) = store
            .landing_join_after_lookup(&unrelated, false, 113, Some(other), None, None)
            .unwrap()
        else {
            panic!("the second watch should start")
        };
        assert!(!row.sessions[0].muted);
    }

    #[test]
    fn inbox_reset_retires_waiting_messages_and_mutes_earlier_landings_until_reregistered() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let (row, created) = store
            .landing_register(&new("l-1", 81, "record-1"), 100)
            .unwrap();
        assert!(created);
        assert!(!row.sessions[0].muted);

        // Queue a delivered row, a claimed row, a queued row for wrapper-1, and one for wrapper-2.
        let put_for = |id, session, wrapper, text| InboxPut {
            id,
            session,
            wrapper_session: wrapper,
            text,
            source: "landing",
        };
        assert!(
            store
                .inbox_put(
                    &put_for("landing/l-0/merged", "record-1", "wrapper-1", "done"),
                    100
                )
                .unwrap()
        );
        assert!(store.inbox_claim("wrapper-1", 101).unwrap().is_some());
        assert!(
            store
                .inbox_settle("wrapper-1", "landing/l-0/merged", "sent", 102)
                .unwrap()
        );

        assert!(
            store
                .inbox_put(
                    &put_for("landing/l-1/failed/aaa", "record-1", "wrapper-1", "fail"),
                    110
                )
                .unwrap()
        );
        assert!(
            store
                .inbox_put(
                    &put_for("landing/l-1/merged", "record-1", "wrapper-1", "merged"),
                    111
                )
                .unwrap()
        );
        assert!(
            store
                .inbox_put(
                    &put_for("landing/l-2/merged", "record-2", "wrapper-2", "other"),
                    112
                )
                .unwrap()
        );
        // Claim one message on wrapper-1 before resetting.
        assert_eq!(
            store.inbox_claim("wrapper-1", 120).unwrap().unwrap().0,
            "landing/l-1/failed/aaa"
        );

        let retired = store
            .inbox_reset("wrapper-1", Some("record-1"), 130)
            .unwrap();
        assert_eq!(retired, 2);
        assert_eq!(store.inbox_claim("wrapper-1", 131).unwrap(), None);
        // Earlier delivered row stays delivered; queued and claimed rows become failed/stale.
        let rows = store.inbox("record-1").unwrap();
        assert_eq!(
            rows.iter()
                .map(|r| (r.id.as_str(), r.state.as_str(), r.outcome.as_deref()))
                .collect::<Vec<_>>(),
            [
                ("landing/l-0/merged", "delivered", Some("sent")),
                ("landing/l-1/failed/aaa", "failed", Some(INBOX_STALE)),
                ("landing/l-1/merged", "failed", Some(INBOX_STALE)),
            ]
        );
        // Stale retirements do not pollute landing failure details.
        assert!(store.landing_failed_lines("l-1").unwrap().is_empty());
        // Other wrappers are unaffected.
        assert_eq!(
            store.inbox_claim("wrapper-2", 131).unwrap().unwrap().0,
            "landing/l-2/merged"
        );
        // Landing keeps running, with wrapper-1's registration muted.
        let muted_row = store.landing("l-1").unwrap().unwrap();
        assert!(muted_row.sessions[0].muted);
        // Re-registering in the new conversation unmutes it.
        let (reregistered, created) = store
            .landing_register(&new("l-1", 81, "record-1"), 140)
            .unwrap();
        assert!(!created);
        assert!(!reregistered.sessions[0].muted);
        // A re-attached wrapper (`wrapper-reattached`) for `record-1` still mutes `record-1`.
        store
            .inbox_reset("wrapper-reattached", Some("record-1"), 150)
            .unwrap();
        assert!(store.landing("l-1").unwrap().unwrap().sessions[0].muted);
    }
}
