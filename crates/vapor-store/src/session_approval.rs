// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A person's local choice for a specific session. Only an explicit change writes a row.

use crate::{SqlVal, SqliteConn, VaporStore};
use vapor_proto::session_approval::Subject;

const TABLE: &str = "CREATE TABLE IF NOT EXISTS _vapor_session_approve(
    host TEXT NOT NULL, task TEXT NOT NULL, created INTEGER NOT NULL,
    revision INTEGER NOT NULL CHECK(revision BETWEEN 1 AND 4294967295),
    enabled INTEGER NOT NULL CHECK(enabled IN (0,1)),
    PRIMARY KEY(host,task,created)) WITHOUT ROWID";

fn read(conn: &SqliteConn, subject: &Subject) -> Result<(u32, bool), String> {
    let exists = conn.query_cached(
        "SELECT 1 FROM sqlite_schema WHERE type='table' AND name='_vapor_session_approve'",
        &[],
    )?;
    if exists.is_empty() {
        return Ok((1, true));
    }
    let args = [
        SqlVal::from(subject.host_id.as_str()),
        subject.task_id.as_str().into(),
        subject.created_at_secs.into(),
    ];
    let row = conn.query_cached("SELECT revision,enabled FROM _vapor_session_approve WHERE host=?1 AND task=?2 AND created=?3", &args)?;
    let Some(row) = row.first() else {
        return Ok((1, true));
    };
    let revision = u32::try_from(row.get_i64(0))
        .ok()
        .filter(|r| *r > 0)
        .ok_or("invalid Vapor Approve revision")?;
    match row.get_i64(1) {
        0 => Ok((revision, false)),
        1 => Ok((revision, true)),
        _ => Err("invalid Vapor Approve setting".into()),
    }
}

impl VaporStore {
    pub fn session_approval(&self, subject: &Subject) -> Result<(u32, bool), String> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| "session settings unavailable")?;
        read(&inner.conn, subject)
    }

    /// A successful duplicate selection is a no-op. A stale change must be reviewed again.
    pub fn change_session_approval(
        &self,
        subject: &Subject,
        seen: u32,
        enabled: bool,
    ) -> Result<Option<(u32, bool)>, String> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| "session settings unavailable")?;
        inner.conn.with_tx(|db| {
            let (revision, current) = read(db, subject)?;
            if revision != seen {
                return Ok(None);
            }
            if current == enabled {
                return Ok(Some((revision, current)));
            }
            let revision = revision
                .checked_add(1)
                .ok_or("session policy revisions exhausted")?;
            db.exec_batch(TABLE)?;
            db.execute_cached(
                "INSERT INTO _vapor_session_approve(host,task,created,revision,enabled)
                 VALUES(?1,?2,?3,?4,?5) ON CONFLICT(host,task,created) DO UPDATE SET
                 revision=excluded.revision,enabled=excluded.enabled",
                &[
                    subject.host_id.as_str().into(),
                    subject.task_id.as_str().into(),
                    subject.created_at_secs.into(),
                    i64::from(revision).into(),
                    i64::from(enabled).into(),
                ],
            )?;
            Ok(Some((revision, enabled)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_session_choice_survives_restart_and_an_older_page_cannot_replace_it() {
        let dir =
            std::env::temp_dir().join(format!("vapor-session-approve-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("vapor.db");
        let s = Subject {
            host_id: "host".into(),
            task_id: "task".into(),
            created_at_secs: 4,
            session_id: "wrapper".into(),
        };
        let db = VaporStore::open(&path, "device").unwrap();
        assert_eq!(db.session_approval(&s).unwrap(), (1, true));
        assert_eq!(
            db.change_session_approval(&s, 1, false).unwrap(),
            Some((2, false))
        );
        drop(db);
        let db = VaporStore::open(&path, "device").unwrap();
        assert_eq!(db.session_approval(&s).unwrap(), (2, false));
        assert_eq!(db.change_session_approval(&s, 1, true).unwrap(), None);
        assert_eq!(
            db.change_session_approval(&s, 2, false).unwrap(),
            Some((2, false))
        );
        assert_eq!(
            db.session_approval(&Subject {
                created_at_secs: 5,
                ..s
            })
            .unwrap(),
            (1, true)
        );
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
