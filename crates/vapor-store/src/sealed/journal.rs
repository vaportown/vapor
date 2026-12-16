// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A signed writer chain and the relay's delivery cursor are separate orders.
//! Receipts bind the two orders but never advance the cursor. Keep losing
//! ciphertexts so a device removal can change a winner without rewriting data.

use super::{Field, Item, Pairing, Reader, Writer, group, hex, pairing::Access};
use crate::{
    SqlVal, SqliteConn, VaporStore,
    sqlite_ffi::SqlRow,
    sync_clock::{HoldLimits, SKEW_BOUND_MS},
};
use vapor_proto::HlcStamp;

const PAGE: usize = 40;
const MAX_COUNTER: u64 = (1 << 53) - 1;
const MAX_MS: u64 = 9_999_999_999_999;
const LEAD_MS: u64 = 24 * 60 * 60 * 1000;
const BAD_HEAD: &str = "Check the sync account and verified device group.";
const BAD_CHAIN: &str = "The sealed writer history does not match.";
const BAD_SEQ: &str = "The sealed relay sequence does not match.";
const STALE: &str =
    "Recover the pending edits from the previous device group version before sending.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SealedProgress {
    pub cursor: u64,
    pub held: usize,
    pub pending: usize,
    /// Pending originals also represented by an explicitly approved new edit.
    pub reissued: usize,
    pub waiting_for_freeze: usize,
    pub conflicting_freezes: usize,
    pub excluded: usize,
}

fn progress(conn: &SqliteConn) -> Result<SealedProgress, String> {
    let rows = conn.query(
        "SELECT h.cursor,
           (SELECT count(*) FROM _vapor_sealed_item WHERE held=1),
           (SELECT count(*) FROM _vapor_sealed_item WHERE server_seq IS NULL),
           (SELECT count(*) FROM _vapor_sealed_freeze f WHERE f.ictr>0 AND NOT EXISTS(
              SELECT 1 FROM _vapor_sealed_item i WHERE i.author=f.author AND i.ictr=f.ictr)),
           (SELECT count(*) FROM _vapor_sealed_freeze f JOIN _vapor_sealed_item i
              ON i.author=f.author AND i.ictr=f.ictr WHERE i.digest<>f.digest),
           (SELECT coalesce(sum((SELECT count(*) FROM _vapor_sealed_item i
              WHERE i.author=f.author AND i.ictr>f.ictr)),0) FROM _vapor_sealed_freeze f),
           (SELECT count(*) FROM _vapor_sealed_item i INDEXED BY idx_sealed_pending
              JOIN _vapor_sealed_reissue r ON r.original=i.digest WHERE i.server_seq IS NULL)
         FROM _vapor_sealed_head h WHERE id=1",
        &[],
    )?;
    let row = rows.first().ok_or(BAD_HEAD)?;
    Ok(SealedProgress {
        cursor: row.get_u64(0),
        held: row.get_u64(1) as usize,
        pending: row.get_u64(2) as usize,
        waiting_for_freeze: row.get_u64(3) as usize,
        conflicting_freezes: row.get_u64(4) as usize,
        excluded: row.get_u64(5) as usize,
        reissued: row.get_u64(6) as usize,
    })
}

fn adopt(conn: &SqliteConn) -> Result<(), String> {
    // A missing freeze terminal keeps the whole prefix out of the clock too.
    conn.execute(
        "UPDATE _vapor_sealed_head SET clock=max(clock,coalesce((
         SELECT stamp FROM _vapor_sealed_valid ORDER BY stamp DESC LIMIT 1),-1)) WHERE id=1",
        &[],
    )?;
    Ok(())
}

fn load(row: &SqlRow) -> Result<Item, String> {
    let item: Item = row.json(0).map_err(|_| BAD_CHAIN)?;
    if item.hash() != row.get_string(1) {
        return Err(BAD_CHAIN.into());
    }
    Ok(item)
}

fn fields(field: &Field) -> [SqlVal; 5] {
    [
        &field.namespace,
        &field.table_name,
        &field.pk,
        &field.col_name,
        &field.col_hlc,
    ]
    .map(|s| s.as_str().into())
}

fn stamp(field: &Field) -> Result<u64, String> {
    let hlc = HlcStamp(field.col_hlc.clone());
    let (ms, ctr, _) = hlc.parse_parts().ok_or(BAD_CHAIN)?;
    Ok(ms * 10_000 + u64::from(ctr))
}

fn store_item(conn: &SqliteConn, item: &Item, seq: Option<u64>, held: bool) -> Result<(), String> {
    let [ns, table, pk, col, hlc] = fields(&item.field);
    conn.execute(
        "INSERT INTO _vapor_sealed_item
          (author,ictr,digest,payload,server_seq,namespace,table_name,pk,col_name,col_hlc,stamp,held)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        &[
            item.author.as_str().into(),
            item.ictr.into(),
            item.hash().into(),
            serde_json::to_string(item).map_err(|_| BAD_CHAIN)?.into(),
            seq.map_or(SqlVal::Null, SqlVal::from),
            ns, table, pk, col, hlc,
            stamp(&item.field)?.into(),
            held.into(),
        ],
    )?;
    Ok(())
}

// Without the partial index SQLite may search the writer's complete history
// on every quiet poll and before every new local write.
const PENDING_SQL: &str =
    "SELECT payload,digest FROM _vapor_sealed_item INDEXED BY idx_sealed_pending
     WHERE author=?1 AND ictr>?2 AND server_seq IS NULL ORDER BY ictr LIMIT ?3";

fn pending(conn: &SqliteConn, author: &str, after: u64, limit: usize) -> Result<Vec<Item>, String> {
    if after > MAX_COUNTER {
        return Err(BAD_SEQ.into());
    }
    conn.query(
        PENDING_SQL,
        &[author.into(), after.into(), (limit.min(PAGE) as i64).into()],
    )?
    .iter()
    .map(load)
    .collect()
}

// A row trigger in the source table may enqueue plaintext indirectly. Observe
// all three mutations, including replacement of a previously queued v1 row.
// TEMP keeps this guard on the connection running the transaction. Its slot
// exists only for the duration of the edit and rolls back with it.
fn private_edit(
    conn: &SqliteConn,
    edit: impl FnOnce(&SqliteConn) -> Result<(), String>,
) -> Result<(), String> {
    conn.exec_batch(
        "CREATE TEMP TABLE IF NOT EXISTS sealed_guard (
             id INTEGER PRIMARY KEY CHECK(id=1), touched INTEGER NOT NULL
         );
         CREATE TEMP TRIGGER IF NOT EXISTS sealed_guard_insert AFTER INSERT ON main._vapor_outbox
             WHEN EXISTS(SELECT 1 FROM sealed_guard)
             BEGIN UPDATE sealed_guard SET touched=1 WHERE id=1; END;
         CREATE TEMP TRIGGER IF NOT EXISTS sealed_guard_update AFTER UPDATE ON main._vapor_outbox
             WHEN EXISTS(SELECT 1 FROM sealed_guard)
             BEGIN UPDATE sealed_guard SET touched=1 WHERE id=1; END;
         CREATE TEMP TRIGGER IF NOT EXISTS sealed_guard_delete AFTER DELETE ON main._vapor_outbox
             WHEN EXISTS(SELECT 1 FROM sealed_guard)
             BEGIN UPDATE sealed_guard SET touched=1 WHERE id=1; END;
         INSERT INTO temp.sealed_guard VALUES(1,0);",
    )?;
    edit(conn)?;
    if conn.execute(
        "DELETE FROM temp.sealed_guard WHERE id=1 AND touched=0",
        &[],
    )? != 1
    {
        return Err("A sealed edit attempted a plaintext sync write.".into());
    }
    Ok(())
}

fn current_pending(
    conn: &SqliteConn,
    writer: &Writer<'_>,
    limit: usize,
) -> Result<Vec<Item>, String> {
    let items = pending(conn, &writer.author(), 0, limit)?;
    if items.iter().any(|i| {
        i.head != writer.head()
            || i.key_epoch != writer.key_epoch()
            || i.group_id != writer.group_id()
            || i.author != writer.author()
    }) {
        return Err(STALE.into());
    }
    Ok(items)
}

fn reserve_stamp(conn: &SqliteConn, writer: &Writer<'_>, now_ms: u64) -> Result<String, String> {
    let rows = conn.query(
        "UPDATE _vapor_sealed_head SET clock=max(clock+1,?1) WHERE id=1 RETURNING clock",
        &[(now_ms.min(MAX_MS) * 10_000).into()],
    )?;
    let packed = rows.first().ok_or(BAD_HEAD)?.get_u64(0);
    if packed / 10_000 > MAX_MS {
        return Err("The sealed clock is full.".into());
    }
    Ok(HlcStamp::format(
        packed / 10_000,
        (packed % 10_000) as u16,
        &writer.stamp_suffix(),
    )
    .0)
}

fn append(
    conn: &SqliteConn,
    writer: &Writer<'_>,
    field: Field,
    clear: &[u8],
) -> Result<Item, String> {
    let author = writer.author();
    current_pending(conn, writer, 1)?;
    let tail = conn.query(
        "SELECT ictr,digest FROM _vapor_sealed_item WHERE author=?1
        ORDER BY ictr DESC LIMIT 1",
        &[author.as_str().into()],
    )?;
    let (ictr, prev) = tail.first().map_or_else(
        || (1, "0".repeat(64)),
        |r| (r.get_u64(0) + 1, r.get_string(1)),
    );
    if ictr > MAX_COUNTER {
        return Err(BAD_CHAIN.into());
    }
    let item = writer.seal(field, clear, ictr, &prev)?;
    store_item(conn, &item, None, false)?;
    Ok(item)
}

/// Resolve activation and the pin in the same SQLite snapshot. A device can
/// install a signed removal while suspended, but cannot use that installation
/// to read a file if it signs in again.
fn account(conn: &SqliteConn, reader: Option<&Reader<'_>>) -> Result<(String, Access), String> {
    let rows = conn.query_cached(
        "SELECT a.value, s.value, g.value FROM _vapor_meta a
         LEFT JOIN _vapor_meta s ON s.key='paired_last_sync'
         LEFT JOIN _vapor_meta g ON g.key='paired_generation'
         WHERE a.key='sync_account' AND (?1 IS NULL OR (
            EXISTS(SELECT 1 FROM _vapor_sealed_head WHERE id=1
                   AND group_id=?1 AND head=?2 AND binding=a.value)
            AND EXISTS(SELECT 1 FROM view_witness.sealed_head_v1 WHERE id=1 AND head=?2)
            AND NOT EXISTS(SELECT 1 FROM _vapor_meta
                           WHERE key='sync_sealed_device' AND value<>?3)))",
        &[
            reader.map(Reader::group_id).into(),
            reader.map(Reader::head).into(),
            reader.map(Reader::author).into(),
        ],
    )?;
    let row = rows.first().ok_or(BAD_HEAD)?;
    let access = match (&row.0[1], &row.0[2]) {
        (SqlVal::Null, SqlVal::Null) => Access::Local,
        (SqlVal::Text(last), generation) if last.parse::<u64>().is_ok_and(|t| t > 0) => {
            match generation {
                SqlVal::Null => Access::Paired(0),
                SqlVal::Text(value) => value
                    .parse::<i64>()
                    .ok()
                    .filter(|n| *n >= 0)
                    .map_or(Access::Suspended, Access::Paired),
                _ => Access::Suspended,
            }
        }
        _ => Access::Suspended,
    };
    Ok((row.get_string(0), access))
}

fn head_binding(conn: &SqliteConn, reader: &Reader<'_>) -> Result<String, String> {
    // An open handle keeps reading a renamed or unlinked file on Unix. The
    // pin authorizes the file at this path, never a detached copy of it.
    if !crate::session_views::checked_epoch(conn)? {
        return Err(BAD_HEAD.into());
    }
    let (binding, access) = account(conn, Some(reader))?;
    if access == Access::Suspended || access != reader.access {
        return Err(BAD_HEAD.into());
    }
    Ok(binding)
}

impl VaporStore {
    // Check the pin inside every transaction, including reads. Another handle
    // can install a removal after this caller constructs a reader or writer.
    fn sealed_tx<T>(
        &self,
        reader: &Reader<'_>,
        apply: impl FnOnce(&SqliteConn) -> Result<T, String>,
    ) -> Result<T, String> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.conn.with_tx(|conn| {
            head_binding(conn, reader)?;
            apply(conn)
        })
    }

    /// Local chain fixtures also exercise the legacy path before cutover.
    /// Production admission uses install_sealed_group with a trusted account.
    #[cfg(any(test, feature = "test-template"))]
    pub fn pin_sealed_head(
        &self,
        reader: &Reader<'_>,
        expected: Option<&str>,
    ) -> Result<(), String> {
        self.pin_group(reader.chain, expected, None).map(drop)
    }

    pub(super) fn pin_group(
        &self,
        chain: &vapor_device::Chain,
        expected: Option<&str>,
        pairing: Option<Pairing<'_>>,
    ) -> Result<Access, String> {
        let group = hex(chain.group_id());
        let head = hex(chain.head().hash());
        let freezes = group::freezes(chain);
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.conn.with_tx(|conn| {
            conn.exec_batch(include_str!("journal.sql"))?;
            // Neither an old primary nor an old witness may shorten a signed
            // history. A chain extending both can repair an interrupted pin.
            if !crate::session_views::checked_epoch(conn)? {
                return Err(BAD_HEAD.into());
            }
            let witness = conn.query(
                "SELECT head FROM view_witness.sealed_head_v1 WHERE id=1",
                &[],
            )?;
            if let Some(row) = witness.first() {
                let accepted = row.get_string(0);
                if !chain.versions().iter().any(|v| hex(v.hash()) == accepted) {
                    return Err(BAD_HEAD.into());
                }
            }
            conn.execute(
                "INSERT INTO view_witness.sealed_head_v1(id,head) VALUES(1,?1)
                 ON CONFLICT(id) DO UPDATE SET head=excluded.head WHERE head<>excluded.head",
                &[head.as_str().into()],
            )?;
            let (binding, access) = account(conn, None)?;
            if let Some(pairing) = pairing {
                let account = serde_json::to_string(&(pairing.origin, pairing.account))
                    .map_err(|_| BAD_HEAD)?;
                if account != binding {
                    return Err(BAD_HEAD.into());
                }
                conn.execute(
                    "INSERT OR IGNORE INTO _vapor_meta(key,value) VALUES('sync_sealed_device',?1)",
                    &[pairing.device.as_str().into()],
                )?;
                if conn
                    .query(
                        "SELECT 1 FROM _vapor_meta WHERE key='sync_sealed_device' AND value=?1",
                        &[pairing.device.as_str().into()],
                    )?
                    .is_empty()
                {
                    return Err(BAD_HEAD.into());
                }
            }
            let pin = conn.query(
                "SELECT binding,group_id,head FROM _vapor_sealed_head WHERE id=1",
                &[],
            )?;
            match (pin.first(), expected) {
                (None, None) => {
                    conn.execute(
                        "INSERT INTO _vapor_sealed_head(id,binding,group_id,head)
                         VALUES(1,?1,?2,?3)",
                        &[binding.into(), group.as_str().into(), head.as_str().into()],
                    )?;
                }
                (Some(row), Some(old))
                    if binding == row.get_string(0)
                        && group == row.get_string(1)
                        && row.get_string(2) == old
                        && chain.versions().iter().any(|v| hex(v.hash()) == old) =>
                {
                    conn.execute(
                        "UPDATE _vapor_sealed_head SET head=?1 WHERE id=1",
                        &[head.as_str().into()],
                    )?;
                }
                _ => return Err(BAD_HEAD.into()),
            }
            // Keep this decision readable by the v1 sender even in a build
            // without the group verifier. A crash cannot advance the pin and
            // leave the previous upload authorization in place.
            // spec[impl sync.sealed.companion-cutover]
            if group::legacy_ended(chain) {
                conn.exec_batch(
                    "INSERT OR IGNORE INTO view_witness.sync_denials_v1(key)
                                 VALUES('sync_legacy_off');",
                )?;
                conn.execute(
                    "INSERT OR IGNORE INTO _vapor_meta(key,value) VALUES('sync_legacy_off','1')",
                    &[],
                )?;
                conn.execute("DELETE FROM _vapor_meta WHERE key='sync_legacy_head'", &[])?;
            } else {
                conn.execute(
                    "INSERT OR REPLACE INTO _vapor_meta(key,value) VALUES('sync_legacy_head',?1)",
                    &[head.as_str().into()],
                )?;
            }
            for row in conn.query("SELECT author,ictr,digest FROM _vapor_sealed_freeze", &[])? {
                if freezes.get(&row.get_string(0)).cloned()
                    != Some((row.get_u64(1), row.get_string(2)))
                {
                    return Err(BAD_HEAD.into());
                }
            }
            for (author, (end, digest)) in freezes {
                if end > MAX_COUNTER {
                    return Err(BAD_HEAD.into());
                }
                conn.execute(
                    "INSERT OR IGNORE INTO _vapor_sealed_freeze(author,ictr,digest)
                     VALUES(?1,?2,?3)",
                    &[author.as_str().into(), end.into(), digest.into()],
                )?;
                // Excluded tails stay available for recovery. They cannot
                // occupy the bounded future-clock allowance forever.
                conn.execute(
                    "UPDATE _vapor_sealed_item SET held=0
                     WHERE author=?1 AND ictr>?2 AND held=1",
                    &[author.as_str().into(), end.into()],
                )?;
            }
            adopt(conn)?;
            Ok(access)
        })
    }

    pub fn sealed_progress(&self, reader: &Reader<'_>) -> Result<SealedProgress, String> {
        self.sealed_tx(reader, progress)
    }

    /// Reserve a stamp even if the caller crashes before the subsequent edit.
    pub fn sealed_next_stamp(&self, writer: &Writer<'_>, now_ms: u64) -> Result<String, String> {
        self.sealed_tx(writer.reader(), |conn| reserve_stamp(conn, writer, now_ms))
    }

    pub fn queue_sealed_field(
        &self,
        writer: &Writer<'_>,
        field: Field,
        clear: &[u8],
    ) -> Result<Item, String> {
        self.queue_sealed_edit(writer, field, clear, |_| Ok(()))
    }

    /// Commit the local edit and its signed, retryable ciphertext together.
    /// The closure runs only on the first submission. Use its connection
    /// directly and keep network calls outside the transaction. Changes to
    /// the plaintext outbox roll back the whole transaction.
    // spec[impl crypto.sync.column-sealed]
    pub fn queue_sealed_edit(
        &self,
        writer: &Writer<'_>,
        field: Field,
        clear: &[u8],
        edit: impl FnOnce(&SqliteConn) -> Result<(), String>,
    ) -> Result<Item, String> {
        self.sealed_tx(writer.reader(), |conn| {
            let author = writer.author();
            let prior = conn.query(
                "SELECT payload,digest FROM _vapor_sealed_item WHERE namespace=?1
                AND table_name=?2 AND pk=?3 AND col_name=?4 AND col_hlc=?5",
                &fields(&field),
            )?;
            if let Some(row) = prior.first() {
                let item = load(row)?;
                if item.author != author || item.field != field || !writer.matches(&item, clear)? {
                    return Err("This field stamp already identifies another edit.".into());
                }
                return Ok(item);
            }
            let item = append(conn, writer, field, clear)?;
            private_edit(conn, edit)?;
            adopt(conn)?;
            Ok(item)
        })
    }

    pub fn pending_sealed(&self, writer: &Writer<'_>, limit: usize) -> Result<Vec<Item>, String> {
        self.sealed_tx(writer.reader(), |conn| current_pending(conn, writer, limit))
    }

    /// Read the original signed bytes for explicit recovery. A relay cannot
    /// prove a lost reply meant a failed write. Never reuse its counter.
    pub fn sealed_recovery(
        &self,
        reader: &Reader<'_>,
        author: &str,
        after_ictr: u64,
        limit: usize,
    ) -> Result<Vec<Item>, String> {
        self.sealed_tx(reader, |conn| pending(conn, author, after_ictr, limit))
    }

    /// Resolve an exact prior revision, including one that lost to a later
    /// value. Held items and writes outside an authenticated cut are hidden.
    pub fn sealed_version(
        &self,
        reader: &Reader<'_>,
        digest: &str,
    ) -> Result<Option<Item>, String> {
        if !super::digest(digest) {
            return Err(BAD_CHAIN.into());
        }
        self.sealed_tx(reader, |conn| {
            let rows = conn.query(
                "SELECT payload,digest FROM _vapor_sealed_valid WHERE digest=?1",
                &[digest.into()],
            )?;
            let Some(row) = rows.first() else {
                return Ok(None);
            };
            let item = load(row)?;
            reader.open(&item)?;
            Ok(Some(item))
        })
    }

    /// Recover a local attachment receipt without appending an item or
    /// acknowledging delivery. A newer winner need not hide this revision.
    // spec[impl crypto.sync.column-sealed]
    pub fn sealed_attachment_receipt(
        &self,
        reader: &Reader<'_>,
        field: &Field,
        reviewed: Option<&str>,
        clear: &[u8],
    ) -> Result<Option<Item>, String> {
        field.validate(&reader.author())?;
        if field.blob_refs.len() != 1 || reviewed.is_some_and(|hash| !super::digest(hash)) {
            return Err(BAD_CHAIN.into());
        }
        self.sealed_tx(reader, |conn| {
            let rows = conn.query(
                "SELECT i.payload,i.digest,r.original FROM _vapor_sealed_valid i
                 LEFT JOIN _vapor_sealed_reissue r ON r.replacement=i.digest
                 WHERE i.namespace=?1 AND i.table_name=?2 AND i.pk=?3 AND i.col_name=?4 AND i.col_hlc=?5",
                &fields(field),
            )?;
            let Some(row) = rows.first() else {
                return Ok(None);
            };
            let item = load(row)?;
            if item.author != reader.author()
                || item.field != *field
                || row.get_opt_string(2).as_deref() != reviewed
                || reader.open(&item)?.as_slice() != clear
            {
                return Err(BAD_CHAIN.into());
            }
            Ok(Some(item))
        })
    }

    /// Read the most recent eligible value for this column, regardless of the
    /// caller's stamp. Authenticate it before handing it to a projection.
    pub fn sealed_winner(
        &self,
        reader: &Reader<'_>,
        field: &Field,
    ) -> Result<Option<Item>, String> {
        self.sealed_field(reader, field, None, false)
    }

    /// A push reply can arrive before the item or its predecessors. Test
    /// the exact winner and the contiguous pull cursor in the same snapshot.
    // spec[impl crypto.sync.column-sealed]
    pub fn sealed_delivered(&self, reader: &Reader<'_>, item: &Item) -> Result<bool, String> {
        Ok(self.sealed_field(reader, &item.field, None, true)?.as_ref() == Some(item))
    }

    /// Return one page of independently retrievable file references. Choose
    /// the winner before checking delivery so a pending edit hides the old
    /// reference. The ordering key is a random identifier, never a file name.
    // spec[impl files.sync.encrypted-blocks+2]
    pub fn sealed_files_after(
        &self,
        reader: &Reader<'_>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Item>, String> {
        if !(1..=100).contains(&limit) || after.is_some_and(|k| !super::digest(k)) {
            return Err(BAD_SEQ.into());
        }
        self.sealed_tx(reader, |conn| {
            let rows = conn.query(
                "SELECT i.payload,i.digest,i.pk,i.col_hlc FROM _vapor_sealed_valid i
                 WHERE i.namespace='personal' AND i.table_name='file' AND i.col_name='manifest'
                   AND i.pk>?1
                   AND json_array_length(i.payload,'$.field.blob_refs')=1
                   AND i.server_seq BETWEEN 1 AND (SELECT cursor FROM _vapor_sealed_head WHERE id=1)
                   AND NOT EXISTS (SELECT 1 FROM _vapor_sealed_valid n
                       WHERE n.namespace=i.namespace AND n.table_name=i.table_name
                         AND n.pk=i.pk AND n.col_name=i.col_name AND n.col_hlc>i.col_hlc)
                 ORDER BY i.pk LIMIT ?2",
                &[after.unwrap_or("").into(), (limit as u64).into()],
            )?;
            rows.iter()
                .map(|row| {
                    let item = load(row)?;
                    let field = &item.field;
                    if field.namespace != "personal"
                        || field.table_name != "file"
                        || field.col_name != "manifest"
                        || field.pk != row.get_string(2)
                        || field.col_hlc != row.get_string(3)
                        || field.blob_refs.len() != 1
                    {
                        return Err(BAD_CHAIN.into());
                    }
                    reader.open(&item)?;
                    Ok(item)
                })
                .collect()
        })
    }

    /// A delayed replacement can arrive between an attachment and its
    /// retirement. Authenticate both versions in one snapshot. A stale or
    /// substituted winner cannot establish a predecessor.
    pub fn sealed_predecessor(
        &self,
        reader: &Reader<'_>,
        item: &Item,
    ) -> Result<Option<Item>, String> {
        self.sealed_field(reader, &item.field, Some(item), false)
    }

    fn sealed_field(
        &self,
        reader: &Reader<'_>,
        field: &Field,
        before: Option<&Item>,
        delivered: bool,
    ) -> Result<Option<Item>, String> {
        self.sealed_tx(reader, |conn| {
            let mut params = fields(field);
            params[4] = (1 + u64::from(before.is_some())).into();
            let rows = conn.query(
                "SELECT payload,digest,col_hlc,
                 server_seq BETWEEN 1 AND (SELECT cursor FROM _vapor_sealed_head WHERE id=1)
                 FROM _vapor_sealed_valid WHERE namespace=?1
                AND table_name=?2 AND pk=?3 AND col_name=?4 ORDER BY col_hlc DESC LIMIT ?5",
                &params,
            )?;
            if delivered && rows.first().is_none_or(|row| row.get_u64(3) != 1) {
                return Ok(None);
            }
            let mut versions = rows.iter().map(|row| -> Result<Item, String> {
                let item = load(row)?;
                if fields(&item.field)[..4] != params[..4]
                    || item.field.col_hlc != row.get_string(2)
                {
                    return Err(BAD_CHAIN.into());
                }
                reader.open(&item)?;
                Ok(item)
            });
            if let Some(expected) = before
                && versions.next().transpose()?.as_ref() != Some(expected)
            {
                return Ok(None);
            }
            versions.next().transpose()
        })
    }
}

fn previous(conn: &SqliteConn, item: &Item, seq: u64) -> Result<(), String> {
    let expected = match item.ictr {
        1 => "0".repeat(64),
        2..=MAX_COUNTER => conn
            .query(
                "SELECT digest FROM _vapor_sealed_item
            WHERE author=?1 AND ictr=?2 AND server_seq<?3",
                &[
                    item.author.as_str().into(),
                    (item.ictr - 1).into(),
                    seq.into(),
                ],
            )?
            .first()
            .ok_or(BAD_CHAIN)?
            .get_string(0),
        _ => return Err(BAD_CHAIN.into()),
    };
    if item.prev != expected {
        return Err(BAD_CHAIN.into());
    }
    Ok(())
}

fn accept(
    conn: &SqliteConn,
    reader: &Reader<'_>,
    seq: u64,
    item: &Item,
    cap: u64,
) -> Result<(), String> {
    let excluded = reader
        .freeze(&item.author)
        .is_some_and(|(n, _)| item.ictr > n);
    if excluded {
        // A valid historical item beyond a signed cut must not block later
        // unrelated deliveries. It will never enter the projection or clock.
        reader.authenticate(item)?;
    } else {
        reader.open(item)?;
    }
    previous(conn, item, seq)?;
    if let Some(row) = conn
        .query(
            "SELECT payload,digest FROM _vapor_sealed_item WHERE author=?1 AND ictr=?2",
            &[item.author.as_str().into(), item.ictr.into()],
        )?
        .first()
    {
        // Only a contiguous, authenticated echo can confirm a local edit.
        // A successful push can arrive before an earlier page, or be lost.
        if load(row)? != *item {
            return Err(BAD_CHAIN.into());
        }
        if conn.execute(
            "UPDATE _vapor_sealed_item SET server_seq=?1 WHERE digest=?2 AND server_seq IS NULL",
            &[seq.into(), item.hash().into()],
        )? != 1
        {
            return Err(BAD_SEQ.into());
        }
        return Ok(());
    }
    let held = !excluded && stamp(&item.field)? > cap;
    store_item(conn, item, Some(seq), held)?;
    Ok(())
}

impl VaporStore {
    /// A missing pin, an account change, or a storage error denies the read.
    pub fn sealed_head_matches(&self, reader: &Reader<'_>) -> bool {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        head_binding(&guard.conn, reader).is_ok()
    }

    /// A separate library handle must see the same live primary and must
    /// have released any transaction before the next object request.
    pub fn sealed_source_matches(
        &self,
        reader: &Reader<'_>,
        source: &vapor_os::rusqlite::Connection,
    ) -> bool {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.conn.same_primary(source) && head_binding(&guard.conn, reader).is_ok()
    }

    /// Match an outbound request to the origin and account pinned by
    /// bind_sync_account. A request can never establish a missing pin.
    pub fn sealed_origin_matches(&self, reader: &Reader<'_>, origin: &str, account: &str) -> bool {
        if origin.is_empty() || account.is_empty() {
            return false;
        }
        let Ok(expected) = serde_json::to_string(&(origin, account)) else {
            return false;
        };
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        head_binding(&guard.conn, reader).is_ok_and(|binding| binding == expected)
    }

    /// Pull pages must be contiguous. Reapplying a committed page is safe.
    /// Empty pages release eligible held items. Both a future item and its
    /// cursor survive a crash, and neither can commit without the other.
    pub fn receive_sealed(
        &self,
        reader: &Reader<'_>,
        page: &[(u64, Item)],
        device_now_ms: u64,
        relay_time_ms: u64,
    ) -> Result<SealedProgress, String> {
        self.receive_sealed_bounded(
            reader,
            page,
            device_now_ms,
            relay_time_ms,
            HoldLimits::DEFAULT,
        )
    }

    fn receive_sealed_bounded(
        &self,
        reader: &Reader<'_>,
        page: &[(u64, Item)],
        device_now_ms: u64,
        relay_time_ms: u64,
        limits: HoldLimits,
    ) -> Result<SealedProgress, String> {
        if page.len() > PAGE {
            return Err(BAD_SEQ.into());
        }
        // The relay cannot advance this device's adoption clock by more
        // than a day plus the skew bound. Leave room for a subsequent tick.
        let device = device_now_ms.min(MAX_MS);
        let cap_ms = device
            .max(relay_time_ms.min(device + LEAD_MS))
            .saturating_add(SKEW_BOUND_MS)
            .min(MAX_MS - 1);
        let cap = cap_ms * 10_000 + 9_999;
        self.sealed_tx(reader, |conn| {
            conn.execute(
                "UPDATE _vapor_sealed_item SET held=0 WHERE held=1 AND stamp<=?1",
                &[cap.into()],
            )?;
            let mut cursor = conn
                .query("SELECT cursor FROM _vapor_sealed_head WHERE id=1", &[])?
                .first()
                .ok_or(BAD_HEAD)?
                .get_u64(0);
            let mut preceding = None;
            for (seq, item) in page {
                if !(1..=MAX_COUNTER).contains(seq)
                    || preceding.is_some_and(|s| *seq != s + 1)
                    || *seq > cursor + 1
                {
                    return Err(BAD_SEQ.into());
                }
                preceding = Some(*seq);
                if *seq <= cursor {
                    if conn
                        .query(
                            "SELECT 1 FROM _vapor_sealed_item WHERE server_seq=?1 AND digest=?2",
                            &[(*seq).into(), item.hash().into()],
                        )?
                        .is_empty()
                    {
                        return Err(BAD_SEQ.into());
                    }
                    continue;
                }
                accept(conn, reader, *seq, item, cap)?;
                cursor = *seq;
            }
            let totals = conn.query(
                "SELECT count(*),coalesce(sum(length(CAST(payload AS BLOB))),0)
                FROM _vapor_sealed_item WHERE held=1",
                &[],
            )?;
            if totals[0].get_u64(0) > limits.rows || totals[0].get_u64(1) > limits.bytes {
                return Err(
                    "The sealed clock queue is full. Retry with a smaller page or a later clock."
                        .into(),
                );
            }
            conn.execute(
                "UPDATE _vapor_sealed_head SET cursor=?1 WHERE id=1",
                &[cursor.into()],
            )?;
            adopt(conn)?;
            progress(conn)
        })
    }
}

#[path = "reissue.rs"]
mod reissue;

#[cfg(test)]
#[path = "journal_tests.rs"]
mod tests;
