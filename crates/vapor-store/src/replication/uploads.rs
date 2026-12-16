// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local upload choices apply to the desktop v1 outbox. A linked account
//! authorizes reads. Only a reviewed destination and selection allow writes.
use super::{VaporStore, queue, receipts};
use crate::{SqliteConn, hex_encode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use vapor_proto::SyncOp;

/// Fixed refusals a caller can tell apart. Each one leaves the choices as they were.
pub const UPLOADS_CHANGED: &str = "Sync choices changed. Review pending uploads again.";
pub const UPLOADS_MOVED: &str = "The database file moved while open. Restart Vapor before syncing.";
pub const UPLOADS_UNLINKED: &str =
    "No verified sync destination. Start vapord with --sync and sign in before choosing uploads.";
pub const UPLOADS_ENCRYPTED: &str =
    "This store switched to encrypted sync. Uploads the relay can read stay off.";
const CHANGED: &str = UPLOADS_CHANGED;
const MOVED: &str = UPLOADS_MOVED;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
pub enum UploadKind {
    Sessions = 1,
    Forum = 2,
    Plugins = 4,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadCategory {
    pub category: UploadKind,
    /// Includes deferred edits, which require a separate retry.
    pub queued: u64,
    /// Stored UTF-8 envelope bytes. Excludes detached objects and framing.
    pub bytes: u64,
    pub deferred: u64,
    /// Includes any approved edits waiting for a retry.
    pub approved: u64,
    pub future: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadPreview {
    pub origin: Option<String>,
    pub account: Option<String>,
    pub legacy_off: bool,
    /// An opaque, local comparison value. A choice covers the edits this view
    /// counted. Edits queued afterward follow the future set alone.
    pub revision: String,
    pub categories: Vec<UploadCategory>,
    pub unclassified: u64,
}

fn mask(kinds: &[UploadKind]) -> Result<i64, String> {
    let bits = kinds.iter().fold(0i64, |bits, &kind| bits | kind as i64);
    if bits.count_ones() as usize != kinds.len() {
        return Err("Choose each sync category once.".into());
    }
    Ok(bits)
}

// spec[impl sync.sealed.companion-cutover]
// Also runs in binaries without sealed-sync. An older pin has no verified
// legacy decision. A signed head must permit legacy writes before resuming.
fn legacy(conn: &SqliteConn) -> Result<(bool, Option<String>), String> {
    // An open handle keeps reading a renamed or unlinked file on Unix. The
    // person's choices and the signed cutover require both current files.
    if !crate::session_views::checked_epoch(conn).unwrap_or(false) {
        return Err(MOVED.into());
    }
    // A value of any other storage class reads as absent. Count it as a
    // decision that cannot be verified, which ends legacy writes.
    let state = conn.query_cached(
        "SELECT EXISTS(SELECT 1 FROM _vapor_meta WHERE key='sync_legacy_off'
                    OR (key='sync_legacy_head' AND typeof(value)<>'text')),
                (SELECT value FROM _vapor_meta WHERE key='sync_legacy_head'),
                EXISTS(SELECT 1 FROM sqlite_schema WHERE name='_vapor_sealed_head')",
        &[],
    )?;
    let state = &state[0];
    let verified = state.get_opt_string(1);
    let head = if state.get_i64(2) == 1 {
        conn.query_cached("SELECT head FROM _vapor_sealed_head WHERE id=1", &[])?
            .first()
            .map(|r| r.get_string(0))
    } else {
        None
    };
    let valid = head.as_ref().is_none_or(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    });
    Ok((state.get_i64(0) == 1 || !valid || verified != head, head))
}

/// Display only a pinned transport origin and an account identifier. Treat a
/// malformed or obsolete pin as unbound, even when its text parses as JSON.
fn destination(raw: &str) -> Option<(String, String)> {
    let (origin, account): (String, String) = serde_json::from_str(raw).ok()?;
    let uri: http::Uri = origin.parse().ok()?;
    let host = uri.host()?;
    let secure = uri.scheme_str() == Some("https")
        || (uri.scheme_str() == Some("http")
            && (host.eq_ignore_ascii_case("localhost")
                || host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())));
    (secure
        && !uri.authority()?.as_str().contains('@')
        && matches!(uri.path(), "/" | "")
        && uri.query().is_none()
        && !origin.contains('#')
        && origin.len() <= 2048
        && !host.is_empty()
        && account_id(&account))
    .then_some((origin, account))
}

/// The account identifiers an upload review can name. Binding refuses any
/// other, so a store never holds a pin that leaves uploads off for good.
pub(crate) fn account_id(account: &str) -> bool {
    (1..=256).contains(&account.len()) && account.bytes().all(|b| b.is_ascii_graphic())
}

/// Snapshot held across network waits. A pause followed by reapproval of
/// identical choices must invalidate an outstanding batch.
#[derive(PartialEq, Eq)]
pub(super) struct Permit {
    destination: Option<(String, String)>,
    generation: Option<String>,
    head: Option<String>,
    legacy_off: bool,
    active: bool,
    future: i64,
}

impl Permit {
    fn load(conn: &SqliteConn) -> Result<Self, String> {
        let (legacy_off, head) = legacy(conn)?;
        let state = conn.query_cached(
            "SELECT (SELECT value FROM _vapor_meta WHERE key='sync_account'),
                (SELECT generation FROM _vapor_upload_grant),
                (SELECT binding FROM _vapor_upload_grant),
                (SELECT future FROM _vapor_upload_grant),
                EXISTS(SELECT 1 FROM _vapor_meta WHERE key='sync_review_required'),
                EXISTS(SELECT 1 FROM _vapor_meta WHERE key='sync_account')",
            &[],
        )?;
        let row = &state[0];
        let account = row.get_opt_string(0);
        let destination = account.as_deref().and_then(destination);
        let generation = row.get_opt_string(1);
        // Only a store with no pin at all is unbound. A pin stored as a
        // blob or number has no text to read and no destination to trust.
        // A replica that never adopted review needs a readable pin alone,
        // so a pin from an earlier release keeps sending. A reviewed store
        // needs a destination the review can name before any choice.
        let readable = account
            .as_deref()
            .is_some_and(|raw| serde_json::from_str::<(String, String)>(raw).is_ok());
        let active = !legacy_off
            && (row.get_i64(5) == 0 || destination.is_some() || generation.is_none() && readable)
            && match &generation {
                Some(_) => account.is_some() && account == row.get_opt_string(2),
                None => row.get_i64(4) == 0,
            };
        Ok(Self {
            destination,
            generation,
            head,
            legacy_off,
            active,
            future: row.get_i64(3),
        })
    }

    pub(super) fn begin(db: &VaporStore) -> Result<Option<Self>, String> {
        let guard = db.inner.lock().unwrap_or_else(|p| p.into_inner());
        let _snapshot = guard.conn.read_snapshot()?;
        let current = Self::load(&guard.conn)?;
        Ok(current.active.then_some(current))
    }

    pub(super) fn reviewed(&self) -> bool {
        self.generation.is_some()
    }

    /// Check the grant, row identity, and exact bytes immediately before
    /// handing a PUT or POST to the transport. Never await with SQLite locked.
    pub(super) fn check(&self, db: &VaporStore, ops: &[SyncOp]) -> Result<(), String> {
        self.check_rows(db, &[], ops)
    }

    pub(super) fn check_blob(
        &self,
        db: &VaporStore,
        earlier: &[SyncOp],
        owner: &SyncOp,
    ) -> Result<(), String> {
        self.check_rows(db, earlier, std::slice::from_ref(owner))
    }

    fn check_rows(
        &self,
        db: &VaporStore,
        earlier: &[SyncOp],
        ops: &[SyncOp],
    ) -> Result<(), String> {
        let guard = db.inner.lock().unwrap_or_else(|p| p.into_inner());
        let conn = &guard.conn;
        let _snapshot = conn.read_snapshot()?;
        if Self::load(conn)? != *self {
            return Err(CHANGED.into());
        }
        if self.reviewed() {
            for (i, op) in ops.iter().enumerate() {
                let rows = conn.query_cached(
                    "SELECT thread,post FROM _vapor_upload_dispatch WHERE local_seq=?1",
                    &[op.local_seq.into()],
                )?;
                let row = rows.first().ok_or(CHANGED)?;
                // A concurrent retry can make a parent eligible again after
                // the packer has taken it out. Require any pending sources
                // in this request, ahead of the bytes that refer to them.
                for source in [row.get_i64(0), row.get_i64(1)] {
                    if source != 0
                        && !earlier
                            .iter()
                            .chain(&ops[..i])
                            .any(|p| p.local_seq == source)
                    {
                        return Err(CHANGED.into());
                    }
                }
                let current = queue::read_op(conn, op.local_seq)?.ok_or(CHANGED)?;
                if !receipts::matches_sent(&current, op)? {
                    return Err(CHANGED.into());
                }
            }
        }
        Ok(())
    }
}

/// Preserve the exact parent in a preview or an approved batch while its
/// posts are pending. A new title or status still replaces the queued row.
pub(crate) fn keep_thread(conn: &SqliteConn, id: &str) -> Result<bool, String> {
    Ok(!conn
        .query_cached(
            "SELECT 1 FROM _vapor_upload_grant g WHERE seen>0 AND (
            EXISTS (SELECT 1 FROM _vapor_outbox WHERE namespace='plugin:forum'
                    AND table_name='threads' AND pk=?1 AND local_seq<=g.seen)
            OR EXISTS (SELECT 1 FROM plugin_forum__posts p
                JOIN _vapor_outbox o ON o.namespace='plugin:forum'
                    AND o.table_name='posts' AND o.pk=p.id
                WHERE p.thread_id=?1 AND o.local_seq<=g.seen))",
            &[id.into()],
        )?
        .is_empty())
}

/// A copied store can carry both SQLite files. A rollback can put the original
/// file back in place after a pause. Require the file and the independent
/// authority stamp to agree before keeping either approvals or preview IDs.
pub(crate) fn reopen(conn: &SqliteConn, reset: bool) -> Result<(), String> {
    // A backup from before the first review has no grant to revoke. Copy only
    // irreversible restrictions in either direction, never an approval, head,
    // or destination. An interrupted commit can only narrow access.
    conn.exec_batch(
        "INSERT OR IGNORE INTO view_witness.sync_denials_v1(key)
             SELECT key FROM main._vapor_meta WHERE key IN ('sync_review_required','sync_legacy_off');
         INSERT OR IGNORE INTO main._vapor_meta(key,value)
             SELECT key,'1' FROM view_witness.sync_denials_v1
             WHERE key IN ('sync_review_required','sync_legacy_off');",
    )?;
    if !conn
        .query(
            "SELECT 1 FROM _vapor_meta WHERE key='sync_review_required'
         AND NOT EXISTS (SELECT 1 FROM _vapor_upload_grant)",
            &[],
        )?
        .is_empty()
    {
        initialize(conn)?;
    }
    let state = conn.query(
        "SELECT (SELECT value FROM _vapor_meta WHERE key='sync_upload_file')
         FROM _vapor_upload_grant WHERE id=1",
        &[],
    )?;
    if let Some(row) = state.first()
        && (reset
            || !row
                .get_opt_string(0)
                .is_some_and(|key| Some(key) == conn.upload_instance()))
    {
        withdraw(conn)?;
        if !reset {
            advance_authority(conn)?;
        }
    }
    Ok(())
}

fn withdraw(conn: &SqliteConn) -> Result<(), String> {
    conn.exec_batch(
        "UPDATE _vapor_upload_grant SET binding=NULL,generation=hex(randomblob(32)),
         changes=0,queued=0,future=0 WHERE id=1;
         DELETE FROM _vapor_upload_skip;
         DELETE FROM _vapor_upload_ready;
         DROP TRIGGER IF EXISTS trg_upload_ready;",
    )?;
    remember_file(conn)
}

fn remember_file(conn: &SqliteConn) -> Result<(), String> {
    conn.execute(
        "INSERT OR REPLACE INTO _vapor_meta(key,value) VALUES('sync_upload_file',?1)",
        &[conn
            .upload_instance()
            .unwrap_or_else(|| "unavailable".into())
            .as_str()
            .into()],
    )?;
    Ok(())
}

/// The same transaction changes the stamp in the primary and its witness.
/// A torn commit produces a mismatch, which retires the choice on open.
fn advance_authority(conn: &SqliteConn) -> Result<(), String> {
    conn.exec_batch("UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;")
}

fn initialize(conn: &SqliteConn) -> Result<(), String> {
    conn.execute(
        "INSERT OR IGNORE INTO _vapor_meta(key,value) VALUES('sync_review_required','1')",
        &[],
    )?;
    if conn.execute(
        "INSERT OR IGNORE INTO _vapor_upload_grant(id) VALUES(1)",
        &[],
    )? != 0
    {
        conn.exec_batch(REVIEW)?;
        remember_file(conn)?;
        conn.exec_batch(
            "INSERT OR IGNORE INTO view_witness.sync_denials_v1(key)
                         VALUES('sync_review_required');",
        )?;
    }
    Ok(())
}

// SQLite compiles an outbox trigger for every writer, even when its WHEN
// clause is false. Install the upload rules when this store adopts review.
const REVIEW: &str = include_str!("uploads.sql");
const READY: &str = "CREATE TRIGGER IF NOT EXISTS trg_upload_ready AFTER INSERT ON _vapor_outbox
     WHEN EXISTS(SELECT 1 FROM _vapor_upload_grant WHERE NEW.local_seq>through AND future<>0)
     BEGIN
        INSERT OR IGNORE INTO _vapor_upload_ready
            SELECT local_seq FROM _vapor_upload_selection
            WHERE local_seq=NEW.local_seq AND approved;
     END;";

/// `CREATE ... IF NOT EXISTS` keeps the body a store was created with. Replace
/// the compiled views and triggers whenever their text changes, so a later
/// category or a corrected rule reaches every store at its next open.
///
/// `fresh` marks a database this open created: its bodies are this build's.
pub(crate) fn migrate(conn: &SqliteConn, fresh: bool) -> Result<(), String> {
    let scripts = [
        include_str!("queue.sql"),
        include_str!("../forum_answers.sql"),
    ];
    static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let version = VERSION.get_or_init(|| {
        hex_encode(&Sha256::digest(
            [scripts[0], scripts[1], REVIEW, READY].concat(),
        ))
    });
    let record = |conn: &SqliteConn| {
        conn.execute_cached(
            "INSERT OR REPLACE INTO _vapor_meta(key,value) VALUES('upload_schema',?1)",
            &[version.as_str().into()],
        )
        .map(drop)
    };
    if fresh {
        return record(conn);
    }
    let stored = conn.query_cached(
        "SELECT 1 FROM _vapor_meta WHERE key='upload_schema' AND value=?1",
        &[version.as_str().into()],
    )?;
    if !stored.is_empty() {
        return Ok(());
    }
    // Every view and trigger the scripts define, so none keeps an earlier body.
    let mut drops = String::new();
    for line in scripts
        .iter()
        .chain([&REVIEW, &READY])
        .flat_map(|sql| sql.lines())
    {
        let mut words = line.split_whitespace();
        if let (Some("CREATE"), Some(kind @ ("VIEW" | "TRIGGER")), Some(name)) =
            (words.next(), words.next(), words.nth(3))
        {
            drops.push_str(&format!("DROP {kind} IF EXISTS {name};"));
        }
    }
    conn.exec_batch(&drops)?;
    if conn
        .query(
            "SELECT 1 FROM pragma_table_info('_vapor_upload_grant') WHERE name='seen'",
            &[],
        )?
        .is_empty()
    {
        conn.exec_batch(&format!(
            "ALTER TABLE _vapor_upload_grant ADD COLUMN seen INTEGER NOT NULL DEFAULT 0;
             UPDATE _vapor_upload_grant SET seen=max(through,{HIGH});"
        ))?;
    }
    for sql in scripts {
        conn.exec_batch(sql)?;
    }
    if let Some(grant) = conn
        .query("SELECT future FROM _vapor_upload_grant", &[])?
        .first()
    {
        conn.exec_batch(REVIEW)?;
        if grant.get_i64(0) != 0 {
            conn.exec_batch(READY)?;
        }
    }
    record(conn)
}

const HIGH: &str = "coalesce((SELECT seq FROM sqlite_sequence WHERE name='_vapor_outbox'),0)";

/// The sequence high-water a preview ID was issued at.
fn previewed(revision: &str) -> Option<i64> {
    let hex = |b: u8| b.is_ascii_digit() || matches!(b, b'a'..=b'f');
    (revision.len() == 64 && revision.bytes().all(hex))
        .then(|| i64::from_str_radix(&revision[..16], 16).ok())
        .flatten()
}

/// Record the high-water before handing out an ID, so a later repair at or
/// below it invalidates the ID. A newer edit leaves the ID valid.
fn issue(conn: &SqliteConn) -> Result<UploadPreview, String> {
    conn.execute(
        &format!("UPDATE _vapor_upload_grant SET seen={HIGH} WHERE id=1 AND seen<{HIGH}"),
        &[],
    )?;
    preview(conn, None).map(|p| p.0)
}

/// Counts describe the whole queue. The ID binds the destination, the grant,
/// and the edits at or below `upto`, or below the high-water when absent.
fn preview(conn: &SqliteConn, upto: Option<i64>) -> Result<(UploadPreview, i64), String> {
    let permit = Permit::load(conn)?;
    let (origin, account) = permit.destination.unzip();
    let mut view = UploadPreview {
        origin,
        account,
        legacy_off: permit.legacy_off,
        revision: String::new(),
        unclassified: 0,
        categories: [UploadKind::Sessions, UploadKind::Forum, UploadKind::Plugins]
            .into_iter()
            .map(|category| UploadCategory {
                category,
                queued: 0,
                bytes: 0,
                deferred: 0,
                approved: 0,
                future: permit.active && permit.future & category as i64 != 0,
            })
            .collect(),
    };
    for row in conn.query_cached(
        "SELECT category, count(*), sum(length(CAST(q.envelope_json AS BLOB))),
                count(d.local_seq), sum(approved AND r.local_seq IS NOT NULL)
         FROM _vapor_upload_selection s JOIN _vapor_outbox q USING(local_seq)
         LEFT JOIN _vapor_upload_ready r USING(local_seq)
         LEFT JOIN _vapor_sync_deferred d USING(local_seq) GROUP BY category",
        &[],
    )? {
        if let Some(group) = view
            .categories
            .iter_mut()
            .find(|g| g.category as i64 == row.get_i64(0))
        {
            group.queued = row.get_u64(1);
            group.bytes = row.get_u64(2);
            group.deferred = row.get_u64(3);
            if permit.active {
                group.approved = row.get_u64(4);
            }
        } else {
            view.unclassified += row.get_u64(1);
        }
    }
    let high = conn.query_cached(
        &format!("SELECT {HIGH}, changes, seen FROM _vapor_upload_grant WHERE id=1"),
        &[],
    )?;
    let counters = high.first().ok_or(CHANGED)?;
    let through = upto.unwrap_or(counters.get_i64(0));
    if through < 0 || through > counters.get_i64(0) || upto.is_some_and(|n| n > counters.get_i64(2))
    {
        return Err(CHANGED.into());
    }
    // A pull can supply a missing post or revision without changing the
    // outbox. Bind the sequences that were outside every displayed category
    // so an older preview can never authorize that newly recognized edit.
    // A later insertion above the preview's ceiling leaves the ID valid.
    let mut unknown = Sha256::new();
    if view.unclassified > 0 {
        for row in conn.query_cached(
            "SELECT local_seq FROM _vapor_upload_selection
             WHERE category=0 AND local_seq<=?1 ORDER BY local_seq",
            &[through.into()],
        )? {
            unknown.update(row.get_i64(0).to_be_bytes());
        }
    }
    // Never hash private content into the ID. A grant nonce, destination,
    // high-water, and repair counter identify the edits a person reviewed.
    // Counts stay out: an edit that leaves the queue narrows the approval.
    let raw = serde_json::to_vec(&(
        &view.origin,
        &view.account,
        view.legacy_off,
        through,
        counters.get_i64(1),
        permit.generation,
        permit.head,
        hex_encode(&unknown.finalize()),
    ))
    .map_err(|_| CHANGED)?;
    let digest = hex_encode(&Sha256::digest(raw));
    view.revision = format!("{through:016x}{}", &digest[..48]);
    Ok((view, through))
}

impl VaporStore {
    /// The live and durable senders share a one-way cutover. A build without
    /// the optional verifier must honor the last verified decision too.
    // spec[impl sync.sealed.companion-cutover]
    pub fn legacy_content_allowed(&self) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let _snapshot = guard.conn.read_snapshot()?;
        Ok(!legacy(&guard.conn)?.0)
    }

    /// Adopt once, including on a read-only first cycle. The ordinary paired
    /// exchange cannot bypass an adopted desktop's choices.
    pub(super) fn require_upload_review(&self) -> Result<(), String> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if guard
            .conn
            .query_cached(
                "SELECT 1 FROM _vapor_upload_grant WHERE id=1
             AND EXISTS(SELECT 1 FROM _vapor_meta WHERE key='sync_review_required')",
                &[],
            )?
            .is_empty()
        {
            guard.conn.with_tx(initialize)?;
        }
        Ok(())
    }

    /// Count pending records locally without disclosing keys or their contents.
    pub fn sync_upload_preview(&self) -> Result<UploadPreview, String> {
        self.require_upload_review()?;
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        {
            // A poll takes no write lock once the high-water is recorded.
            let _snapshot = guard.conn.read_snapshot()?;
            let current = guard.conn.query_cached(
                &format!("SELECT 1 FROM _vapor_upload_grant WHERE id=1 AND seen>={HIGH}"),
                &[],
            )?;
            if !current.is_empty() {
                return preview(&guard.conn, None).map(|p| p.0);
            }
        }
        guard.conn.with_tx(issue)
    }

    /// Replace both sets in the same transaction that checks the preview. The
    /// queued set covers the edits the preview counted. An edit queued after
    /// it follows the future set, and waits for the next review otherwise.
    /// A category chosen for future edits alone keeps every record queued
    /// at the choice here, including one that arrived after the preview: a
    /// declined record replaced since the preview carries a new sequence.
    pub fn set_sync_uploads(
        &self,
        revision: &str,
        queued: &[UploadKind],
        future: &[UploadKind],
    ) -> Result<UploadPreview, String> {
        let (queued, future) = (mask(queued)?, mask(future)?);
        let upto = previewed(revision).ok_or(CHANGED)?;
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.conn.with_tx(|conn| {
            let (prior, through) = preview(conn, Some(upto))?;
            if prior.revision != revision {
                return Err(CHANGED.into());
            }
            if queued | future != 0 && prior.legacy_off {
                return Err(UPLOADS_ENCRYPTED.into());
            }
            if queued | future != 0 && prior.account.is_none() {
                return Err(UPLOADS_UNLINKED.into());
            }
            if queued | future == 0 {
                withdraw(conn)?;
                advance_authority(conn)?;
                return issue(conn);
            }
            if conn.upload_instance().is_none() {
                return Err(MOVED.into());
            }
            advance_authority(conn)?;
            conn.execute("DELETE FROM _vapor_upload_skip", &[])?;
            if future & !queued != 0 {
                conn.execute(
                    "INSERT OR IGNORE INTO _vapor_upload_skip(record)
                     SELECT record FROM _vapor_upload_sources WHERE (category & ?1)<>0
                     UNION ALL SELECT source FROM _vapor_upload_sources
                     WHERE source IS NOT NULL AND (category & ?1)<>0",
                    &[(future & !queued).into()],
                )?;
            }
            conn.execute(
                "UPDATE _vapor_upload_grant SET binding=(SELECT value FROM _vapor_meta WHERE key='sync_account'),
                 generation=hex(randomblob(32)),changes=0,through=?1,queued=?2,future=?3 WHERE id=1",
                &[through.into(), queued.into(), future.into()],
            )?;
            conn.execute("DELETE FROM _vapor_upload_ready", &[])?;
            if queued | future != 0 {
                conn.execute(
                    "INSERT INTO _vapor_upload_ready SELECT local_seq FROM _vapor_upload_selection WHERE approved",
                    &[],
                )?;
            }
            // Compiling a trigger that reads the selection costs every writer.
            // Install it only when the person chooses future edits.
            if future != 0 {
                conn.exec_batch(READY)?;
            } else {
                conn.exec_batch("DROP TRIGGER IF EXISTS trg_upload_ready;")?;
            }
            issue(conn)
        })
    }

    /// Withdrawal never depends on a preview that can go stale during a sync.
    pub fn pause_sync_uploads(&self) -> Result<UploadPreview, String> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.conn.with_tx(|conn| {
            initialize(conn)?;
            withdraw(conn)?;
            // A missing witness already prevents sending. Keep a withdrawal
            // independent of an unreadable secondary file.
            if crate::session_views::checked_epoch(conn).unwrap_or(false) {
                advance_authority(conn)?;
            }
            Ok(())
        })?;
        // An unreadable destination must not roll back a withdrawal.
        guard.conn.with_tx(issue)
    }

    pub fn has_approved_ops(&self) -> Result<bool, String> {
        self.has_uploads(true)
    }

    /// A paired subscriber must stop scheduling writes after cutover, even
    /// with a nonempty v1 outbox. Reviewed stores also exclude skipped rows.
    pub fn has_sendable_ops(&self) -> Result<bool, String> {
        self.has_uploads(false)
    }

    fn has_uploads(&self, require_review: bool) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let _snapshot = guard.conn.read_snapshot()?;
        let permit = Permit::load(&guard.conn)?;
        if !permit.active || require_review && !permit.reviewed() {
            return Ok(false);
        }
        let sql = if permit.reviewed() {
            "SELECT 1 FROM _vapor_upload_dispatch LIMIT 1"
        } else {
            "SELECT 1 FROM _vapor_outbox WHERE local_seq NOT IN
             (SELECT local_seq FROM _vapor_sync_deferred) LIMIT 1"
        };
        Ok(!guard.conn.query_cached(sql, &[])?.is_empty())
    }
}
