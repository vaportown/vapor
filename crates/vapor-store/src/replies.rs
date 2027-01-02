// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] Read receipts stay on the computer with the conversation.
//! No text, native file names, or session titles belong in this table.

use crate::{SqliteConn, VaporStore};

/// Zero means no receipt. A mark changes only on a toggle, so odd revisions are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark(u64);

impl Mark {
    pub fn read(self) -> bool {
        self.0 % 2 == 1
    }

    pub fn revision(self) -> u64 {
        self.0
    }
}

fn get(db: &SqliteConn, id: &[u8; 32]) -> Result<Mark, String> {
    let rows = db.query_cached(
        "SELECT revision FROM reply_reads WHERE id=?1",
        &[id.to_vec().into()],
    )?;
    Ok(Mark(rows.first().map_or(0, |row| row.get_u64(0))))
}

impl VaporStore {
    /// Only the visible page needs marks. Keep them in request order on one snapshot.
    pub fn reply_marks(&self, ids: &[[u8; 32]]) -> Result<Vec<Mark>, String> {
        self.read(|db| db.with_snapshot(|db| ids.iter().map(|id| get(db, id)).collect()))
    }

    /// Compare and set on the writer. A retry of the last toggle is harmless.
    /// An older view cannot undo a later mark, even after a restart.
    pub fn mark_reply(
        &self,
        id: [u8; 32],
        expected: u64,
        read: bool,
    ) -> Result<Option<Mark>, String> {
        self.write_tx(|db| {
            let current = get(db, &id)?;
            if current.read() == read {
                let retry = expected.checked_add(1) == Some(current.0);
                return Ok((expected == current.0 || retry).then_some(current));
            }
            if current.0 != expected || expected >= i64::MAX as u64 {
                return Ok(None);
            }
            let next = expected + 1;
            db.execute_cached(
                "INSERT INTO reply_reads(id,revision) VALUES(?1,?2)
                 ON CONFLICT(id) DO UPDATE SET revision=excluded.revision",
                &[id.to_vec().into(), next.into()],
            )?;
            Ok(Some(Mark(next)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TestDir;

    // [sessions.open] The response may be lost after the transaction commits.
    #[test]
    fn only_a_retry_of_the_last_change_can_reuse_its_revision() {
        let dir = TestDir::new("vapor-replies");
        let path = dir.join("store.db");
        let open = || VaporStore::open(&path, "here").unwrap();
        let (first, other) = ([33; 32], [44; 32]);
        let store = open();
        assert_eq!(
            store.reply_marks(&[first, other]).unwrap(),
            [Mark(0), Mark(0)]
        );
        assert_eq!(store.mark_reply(first, 0, false).unwrap(), Some(Mark(0)));
        assert_eq!(store.mark_reply(first, 0, true).unwrap(), Some(Mark(1)));
        drop(store);
        let store = open();
        let second = open();
        assert_eq!(store.mark_reply(first, 0, true).unwrap(), Some(Mark(1)));
        assert_eq!(second.mark_reply(first, 0, false).unwrap(), None);
        assert_eq!(second.mark_reply(first, u64::MAX, false).unwrap(), None);
        assert_eq!(second.mark_reply(first, 1, false).unwrap(), Some(Mark(2)));
        assert_eq!(store.mark_reply(first, 0, true).unwrap(), None);
        assert_eq!(store.mark_reply(first, 2, true).unwrap(), Some(Mark(3)));
        assert_eq!(second.mark_reply(first, 0, true).unwrap(), None);
        let marks = second.reply_marks(&[other, first]).unwrap();
        assert_eq!(marks, [Mark(0), Mark(3)]);
        assert!(!marks[0].read());
        assert!(marks[1].read());
    }
}
