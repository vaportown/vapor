// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The process of each session's wrapper on this host, with the moment it began. A session's
//! record can end or go while that process runs on, so this is kept beside the records.

use crate::VaporStore;

/// One stored wrapper record: `(session, pid, birth)`.
pub type StoredWrapper = (String, u32, String);

/// Result of pruning `_vapor_wrappers`: `(running, ended_session_pids)`.
pub type PrunedWrappers = (Vec<StoredWrapper>, Vec<(String, u32)>);

const TABLE: &str = "CREATE TABLE IF NOT EXISTS _vapor_wrappers(
    session TEXT PRIMARY KEY, pid INTEGER NOT NULL, birth TEXT NOT NULL) WITHOUT ROWID";

impl VaporStore {
    pub fn remember_wrapper(&self, session: &str, pid: u32, birth: &str) -> Result<(), String> {
        let inner = self.inner.lock().map_err(|_| "wrappers unavailable")?;
        inner.conn.with_tx(|db| {
            db.exec_batch(TABLE)?;
            db.execute_cached(
                "INSERT OR REPLACE INTO _vapor_wrappers(session,pid,birth) VALUES(?1,?2,?3)",
                &[session.into(), u64::from(pid).into(), birth.into()],
            )?;
            Ok(())
        })
    }

    /// Reads the stored wrapper records without pruning dead entries.
    pub fn stored_wrappers(&self) -> Result<Vec<StoredWrapper>, String> {
        let inner = self.inner.lock().map_err(|_| "wrappers unavailable")?;
        inner.conn.with_tx(|db| {
            db.exec_batch(TABLE)?;
            let mut stored = Vec::new();
            for row in db.query_cached("SELECT session,pid,birth FROM _vapor_wrappers", &[])? {
                if let Ok(pid) = u32::try_from(row.get_i64(1)) {
                    stored.push((row.get_string(0), pid, row.get_string(2)));
                }
            }
            Ok(stored)
        })
    }

    /// The wrappers for which `runs` holds, together with the `(session, pid)`
    /// pairs that were stored and pruned because their recorded process ended or
    /// its PID was recycled.
    pub fn prune_wrappers(
        &self,
        runs: impl Fn(u32, &str) -> bool,
    ) -> Result<PrunedWrappers, String> {
        let inner = self.inner.lock().map_err(|_| "wrappers unavailable")?;
        inner.conn.with_tx(|db| {
            db.exec_batch(TABLE)?;
            let mut running = Vec::new();
            let mut ended = Vec::new();
            for row in db.query_cached("SELECT session,pid,birth FROM _vapor_wrappers", &[])? {
                let (session, birth) = (row.get_string(0), row.get_string(2));
                match u32::try_from(row.get_i64(1)) {
                    Ok(pid) if runs(pid, &birth) => running.push((session, pid, birth)),
                    raw => {
                        if let Ok(pid) = raw {
                            ended.push((session.clone(), pid));
                        }
                        db.execute_cached(
                            "DELETE FROM _vapor_wrappers WHERE session=?1",
                            &[session.into()],
                        )?;
                    }
                }
            }
            Ok((running, ended))
        })
    }

    /// The wrappers for which `runs` holds, each as its session, process, and beginning. The
    /// others are forgotten.
    pub fn running_wrappers(
        &self,
        runs: impl Fn(u32, &str) -> bool,
    ) -> Result<Vec<StoredWrapper>, String> {
        self.prune_wrappers(runs).map(|(running, _)| running)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrapper_is_remembered_until_it_is_found_ended() {
        let db = VaporStore::open_in_memory("device").unwrap();
        let running = |ended: &str| {
            let runs = |_, birth: &str| birth != ended;
            db.running_wrappers(runs).unwrap()
        };
        assert!(running("").is_empty());
        for (session, pid, birth) in [("a", 7, "1"), ("b", 8, "2"), ("a", 9, "3")] {
            db.remember_wrapper(session, pid, birth).unwrap();
        }
        let a = ("a".to_owned(), 9, "3".to_owned());
        let b = ("b".to_owned(), 8, "2".to_owned());
        assert_eq!(db.stored_wrappers().unwrap(), [a.clone(), b.clone()]);
        assert_eq!(running("1"), [a.clone(), b]);
        let (kept, pruned) = db.prune_wrappers(|_, birth| birth != "2").unwrap();
        assert_eq!(kept, std::slice::from_ref(&a));
        assert_eq!(pruned, [("b".to_owned(), 8)]);
        assert_eq!(running(""), [a]);
    }
}
