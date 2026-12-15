// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Only an explicit choice can copy a pending local winner. A lost reply
//! cannot establish whether the relay accepted it. Keep both author chains
//! intact and remember the exact copy in the same transaction as the new edit.

use super::*;
use crate::sealed::group::replica;
use zeroize::Zeroizing;

struct Review {
    original: Item,
    clear: Zeroizing<Vec<u8>>,
    copy: Option<Item>,
}

impl Review {
    fn load(conn: &SqliteConn, writer: &Writer<'_>, digest: &str) -> Result<Self, String> {
        let reader = writer.reader();
        if !reader.legacy_ended() || !crate::sealed::digest(digest) {
            return Err(STALE.into());
        }
        let rows = conn.query(
            "SELECT i.payload,i.digest,i.server_seq IS NULL,r.replacement
             FROM _vapor_sealed_valid i LEFT JOIN _vapor_sealed_reissue r ON i.digest=r.original
             WHERE i.digest=?1",
            &[digest.into()],
        )?;
        let row = rows.first().ok_or(STALE)?;
        let original = load(row)?;
        if original.head == reader.head()
            || original.author == writer.author()
            || reader.freeze(&original.author).is_some()
            || !reader
                .chain
                .head()
                .active()
                .any(|m| m.device.as_str() == original.author && replica(m))
        {
            return Err(STALE.into());
        }
        let clear = reader.open(&original)?;
        let copy = if let Some(hash) = row.get_opt_string(3) {
            let result = conn.query(
                "SELECT payload,digest FROM _vapor_sealed_valid WHERE digest=?1",
                &[hash.into()],
            )?;
            Some(load(result.first().ok_or(BAD_CHAIN)?)?)
        } else {
            // An intervening edit or even the original's own echo cancels
            // an outstanding approval. Check this inside the same transaction.
            let params = fields(&original.field);
            let newest = conn.query(
                "SELECT digest FROM _vapor_sealed_valid
                 WHERE namespace=?1 AND table_name=?2 AND pk=?3 AND col_name=?4
                 ORDER BY col_hlc DESC LIMIT 1",
                &params[..4],
            )?;
            if row.get_u64(2) != 1 || newest.first().ok_or(STALE)?.get_string(0) != digest {
                return Err(STALE.into());
            }
            None
        };
        Ok(Self {
            original,
            clear,
            copy,
        })
    }

    fn commit(
        &self,
        conn: &SqliteConn,
        writer: &Writer<'_>,
        field: Field,
        clear: &[u8],
        edit: impl FnOnce(&SqliteConn) -> Result<(), String>,
    ) -> Result<Item, String> {
        if fields(&field)[..4] != fields(&self.original.field)[..4]
            || field.col_hlc <= self.original.field.col_hlc
        {
            return Err(STALE.into());
        }
        if let Some(copy) = &self.copy {
            if copy.field != field || !writer.matches(copy, clear)? {
                return Err(BAD_CHAIN.into());
            }
            return Ok(copy.clone());
        }
        let copy = append(conn, writer, field, clear)?;
        private_edit(conn, edit)?;
        conn.execute(
            "INSERT INTO _vapor_sealed_reissue(original,replacement) VALUES(?1,?2)",
            &[self.original.hash().into(), copy.hash().into()],
        )?;
        adopt(conn)?;
        Ok(copy)
    }
}

impl VaporStore {
    /// Check a pending local winner before staging bytes for another enrolled
    /// author. Publication must repeat this check in the commit transaction.
    pub fn sealed_reissue_source(
        &self,
        writer: &Writer<'_>,
        reviewed_digest: &str,
    ) -> Result<Item, String> {
        self.sealed_tx(writer.group_id(), writer.head(), |conn| {
            let review = Review::load(conn, writer, reviewed_digest)?;
            if review.copy.is_some() {
                return Err(STALE.into());
            }
            Ok(review.original)
        })
    }

    /// Reissue a reviewed field with a fresh stamp and a different writer.
    /// Never call on a background retry or use this to copy a file reference.
    // spec[impl crypto.sync.column-sealed]
    pub fn reissue_sealed_field(
        &self,
        writer: &Writer<'_>,
        reviewed: &Item,
        now_ms: u64,
    ) -> Result<Item, String> {
        if !reviewed.field.blob_refs.is_empty()
            || matches!(reviewed.field.col_name.as_str(), "attachment" | "manifest")
        {
            return Err(STALE.into());
        }
        self.sealed_tx(writer.group_id(), writer.head(), |conn| {
            let review = Review::load(conn, writer, &reviewed.hash())?;
            if review.original != *reviewed {
                return Err(BAD_CHAIN.into());
            }
            let mut field = reviewed.field.clone();
            field.col_hlc = match &review.copy {
                Some(copy) => copy.field.col_hlc.clone(),
                None => reserve_stamp(conn, writer, now_ms)?,
            };
            review.commit(conn, writer, field, &review.clear, |_| Ok(()))
        })
    }

    /// Reissue an attachment after checking its content and publishing its
    /// verified graph under the current key. The caller must compare the
    /// original file manifest with the source during staging and inside edit.
    // spec[impl crypto.sync.opaque-keys-and-blobs]
    pub fn reissue_sealed_attachment(
        &self,
        writer: &Writer<'_>,
        reviewed_digest: &str,
        field: Field,
        clear: &[u8],
        edit: impl FnOnce(&SqliteConn) -> Result<(), String>,
    ) -> Result<Item, String> {
        self.sealed_tx(writer.group_id(), writer.head(), |conn| {
            let review = Review::load(conn, writer, reviewed_digest)?;
            let original = &review.original;
            if !matches!(field.col_name.as_str(), "attachment" | "manifest")
                || original.field.blob_refs.len() != 1
                || field.blob_refs.len() != 1
                || (original.key_epoch != writer.key_epoch()
                    && original.field.blob_refs == field.blob_refs)
            {
                return Err(STALE.into());
            }
            review.commit(conn, writer, field, clear, edit)
        })
    }
}
