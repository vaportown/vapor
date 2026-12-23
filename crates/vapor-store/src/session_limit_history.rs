// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What happened to each session at a limit. Several sessions can hit the
//! same login's limit, which counts just once in the login's quota history.

use crate::VaporStore;
use crate::sqlite_ffi::SqlVal;
use sha2::{Digest, Sha256};
use vapor_proto::home::Effort;
use vapor_proto::{AccountId, ProviderKind, QUOTA_HISTORY_RETENTION_SECS, SessionId};

pub enum LimitKind {
    Session,
    Week,
    Model,
}

pub struct SessionLimit<'a> {
    pub session: &'a SessionId,
    pub account: AccountId,
    pub provider: ProviderKind,
    /// Some clients report a limit without saying which one.
    pub kind: Option<LimitKind>,
    pub model: Option<&'a str>,
    pub effort: Option<Effort>,
    pub seen_at_secs: u64,
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

// Keep a stable reference even if an older login uses an email address as its id.
fn login_id(account: &AccountId) -> SqlVal {
    if identifier(&account.0) {
        account.0.as_str().into()
    } else {
        format!("sha256:{:x}", Sha256::digest(account.0.as_bytes())).into()
    }
}

impl VaporStore {
    /// Keep the first sighting across retries, including while the session waits.
    pub fn record_session_limit_at(
        &self,
        limit: &SessionLimit<'_>,
        now_secs: u64,
    ) -> Result<(), String> {
        if !identifier(&limit.session.0) {
            return Err("Invalid session id for limit history".into());
        }
        let kind = match limit.kind {
            Some(LimitKind::Session) => "session".into(),
            Some(LimitKind::Week) => "week".into(),
            Some(LimitKind::Model) => "model".into(),
            None => SqlVal::Null,
        };
        let oldest = now_secs.saturating_sub(QUOTA_HISTORY_RETENTION_SECS);
        self.lock().conn.with_tx(|db| {
            db.execute(
                "DELETE FROM session_limit_history WHERE seen_at_secs < ?1",
                &[oldest.into()],
            )?;
            if limit.seen_at_secs >= oldest {
                db.execute(
                    "INSERT INTO session_limit_history
                        (session_id, seen_at_secs, account_id, provider, kind, model, effort)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT DO NOTHING",
                    &[
                        limit.session.0.as_str().into(),
                        limit.seen_at_secs.into(),
                        login_id(&limit.account),
                        limit.provider.as_str().into(),
                        kind,
                        limit
                            .model
                            .filter(|s| identifier(s))
                            .map_or(SqlVal::Null, SqlVal::from),
                        limit.effort.map_or(SqlVal::Null, |e| e.name().into()),
                    ],
                )?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TestDir;
    use crate::sqlite_ffi::SqlRow;

    const NOW: u64 = 1_800_000_000;

    fn limit(session: &SessionId, seen_at_secs: u64) -> SessionLimit<'_> {
        SessionLimit {
            session,
            account: AccountId("codex:first".into()),
            provider: ProviderKind::Codex,
            kind: Some(LimitKind::Week),
            model: Some("gpt-6.3-astra"),
            effort: Some(Effort::High),
            seen_at_secs,
        }
    }

    fn rows(store: &VaporStore) -> Vec<SqlRow> {
        store
            .lock()
            .conn
            .query(
                "SELECT session_id, seen_at_secs, account_id, provider, kind, model, effort,
                        action, moved_at_secs, next_account_id, next_provider, next_model,
                        next_effort, first_answer_at_secs, outcome, person_typed
                 FROM session_limit_history ORDER BY seen_at_secs, session_id",
                &[],
            )
            .unwrap()
    }

    #[test]
    fn an_older_store_gains_session_history_and_keeps_its_quota_history() {
        let dir = TestDir::new("vapor-session-limits");
        let path = dir.join("vapor.db");
        let old = VaporStore::open(&path, "test").unwrap();
        old.lock()
            .conn
            .exec_batch(
                "DROP TABLE IF EXISTS session_limit_history;
                 INSERT INTO harness_quota_history(account_id, provider, kind, observed_at_secs)
                 VALUES ('codex:first', 'codex', 'limit_reached', 123);",
            )
            .unwrap();
        drop(old);

        let session = SessionId::new(42, NOW - 60);
        let store = VaporStore::open(&path, "test").unwrap();
        assert!(rows(&store).is_empty());
        store
            .record_session_limit_at(&limit(&session, NOW), NOW)
            .unwrap();
        drop(store);

        let reopened = VaporStore::open(&path, "test").unwrap();
        assert_eq!(reopened.load_quota_marks(None, 0).unwrap().len(), 1);
        let saved = rows(&reopened);
        assert_eq!(saved.len(), 1);
        let row = &saved[0];
        assert_eq!(row.text(0), session.0);
        assert_eq!(row.get_u64(1), NOW);
        assert_eq!(row.text(2), "codex:first");
        assert_eq!(row.text(3), "codex");
        assert_eq!(row.text(4), "week");
        assert_eq!(row.text(5), "gpt-6.3-astra");
        assert_eq!(row.text(6), "high");
        assert_eq!(row.text(7), "nothing");
        assert!(row.0[8..15].iter().all(|v| *v == SqlVal::Null));
        assert_eq!(row.0[15], SqlVal::Int(0));
    }

    #[test]
    fn repeated_reports_keep_the_first_time_and_other_sessions_count_separately() {
        let store = VaporStore::open_in_memory("test").unwrap();
        let a = SessionId::new(1, NOW - 60);
        let b = SessionId::new(2, NOW - 60);
        for (session, at) in [(&a, NOW), (&a, NOW), (&a, NOW + 5), (&b, NOW + 5)] {
            store
                .record_session_limit_at(&limit(session, at), at)
                .unwrap();
        }
        let saved = rows(&store);
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0].get_u64(1), NOW);
        assert_eq!(saved[1].text(0), b.0);

        // A retry after closure must neither reopen the row nor hide a new limit.
        store
            .lock()
            .conn
            .execute(
                "UPDATE session_limit_history SET outcome = 'closed' WHERE session_id = ?1",
                &[a.0.as_str().into()],
            )
            .unwrap();
        for at in [NOW, NOW + 10] {
            store
                .record_session_limit_at(&limit(&a, at), NOW + 10)
                .unwrap();
        }
        let saved = rows(&store);
        assert_eq!(saved.len(), 3);
        assert_eq!(saved[0].text(14), "closed");
        assert_eq!(saved[2].get_u64(1), NOW + 10);
    }

    #[test]
    fn keeps_exactly_four_hundred_days_even_after_a_late_report() {
        let store = VaporStore::open_in_memory("test").unwrap();
        let oldest = NOW - 400 * 86_400;
        for (pid, at, now) in [
            (1, oldest - 1, oldest),
            (2, oldest, NOW),
            (3, oldest - 1, NOW),
        ] {
            let session = SessionId::new(pid, at - 60);
            store
                .record_session_limit_at(&limit(&session, at), now)
                .unwrap();
        }
        let saved = rows(&store);
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].get_u64(1), oldest);
    }

    #[test]
    fn keeps_private_text_out_of_identifiers() {
        let store = VaporStore::open_in_memory("test").unwrap();
        let session = SessionId::new(1, NOW - 60);
        let mut report = limit(&session, NOW);
        report.account = AccountId("name@example.invalid".into());
        report.model = Some("a sentence with /a/path");
        store.record_session_limit_at(&report, NOW).unwrap();
        let saved = rows(&store);
        assert_eq!(saved.len(), 1);
        assert!(saved[0].text(2).starts_with("sha256:"));
        assert!(!saved[0].text(2).contains('@'));
        assert_eq!(saved[0].0[5], SqlVal::Null);
        let invalid = SessionId("/a/path".into());
        assert!(
            store
                .record_session_limit_at(&limit(&invalid, NOW), NOW)
                .is_err()
        );
        assert_eq!(rows(&store), saved);
    }
}
