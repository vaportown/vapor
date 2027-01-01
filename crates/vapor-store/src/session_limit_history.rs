// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What happened to each session at a limit. Several sessions can hit the
//! same login's limit, which counts just once in the login's quota history.

use crate::VaporStore;
use crate::sqlite_ffi::SqlVal;
use sha2::{Digest, Sha256};
use vapor_proto::home::Effort;
use vapor_proto::pool_governor::{LimitException, LimitOutcome, SessionLimitSummary};
use vapor_proto::{
    AccountId, LimitKind, LimitProgress, PoolEvent, ProviderKind, QUOTA_HISTORY_RETENTION_SECS,
    SessionId,
};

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

// Keep a stable reference even if an older login uses an email address as its id.
fn login_id(account: &AccountId) -> SqlVal {
    if LimitProgress::identifier(&account.0) {
        account.0.as_str().into()
    } else {
        format!("sha256:{:x}", Sha256::digest(account.0.as_bytes())).into()
    }
}

impl VaporStore {
    /// [shepherd.disk] A cancelled switch can leave an idle session without an
    /// answer. A later limit on any login supersedes the earlier one.
    pub fn unresolved_session_limit(
        &self,
        session: &SessionId,
        account: &AccountId,
        provider: ProviderKind,
    ) -> Result<Option<u64>, String> {
        self.read(|db| {
            let rows = db.query_cached(
                "SELECT seen_at_secs FROM session_limit_history
                 WHERE session_id = ?1 AND account_id = ?2 AND provider = ?3
                   AND action = 'nothing' AND person_typed = 0
                   AND moved_at_secs IS NULL AND first_answer_at_secs IS NULL AND outcome IS NULL
                   AND seen_at_secs = (SELECT MAX(seen_at_secs) FROM session_limit_history
                                       WHERE session_id = ?1)",
                &[
                    session.0.as_str().into(),
                    login_id(account),
                    provider.as_str().into(),
                ],
            )?;
            Ok(rows.first().map(|row| row.get_u64(0)))
        })
    }

    /// [shepherd.disk] Old wrappers reported the same timeout for a queued
    /// message and a handoff. Only corroborate the latter on the destination
    /// of the most recent switch. A late answer can keep the outcome "stood".
    pub fn unanswered_switch(
        &self,
        session: &SessionId,
        account: &AccountId,
        provider: ProviderKind,
    ) -> Result<Option<u64>, String> {
        self.read(|db| {
            let rows = db.query_cached(
                "SELECT moved_at_secs FROM session_limit_history
                 WHERE session_id = ?1 AND next_account_id = ?2 AND next_provider = ?3
                   AND action IN ('moved', 'changed_client') AND moved_at_secs IS NOT NULL
                   AND person_typed = 0 AND first_answer_at_secs IS NULL
                   AND (outcome IS NULL OR outcome = 'stood')
                   AND seen_at_secs = (SELECT MAX(seen_at_secs) FROM session_limit_history
                                       WHERE session_id = ?1)",
                &[
                    session.0.as_str().into(),
                    login_id(account),
                    provider.as_str().into(),
                ],
            )?;
            Ok(rows.first().map(|row| row.get_u64(0)))
        })
    }

    /// Count sessions hitting a limit, even when several share a login.
    pub fn session_limits(
        &self,
        account: Option<&AccountId>,
        since: u64,
        now: u64,
    ) -> Result<SessionLimitSummary, String> {
        let rows = self.read(|conn| {
            conn.query(
                "SELECT session_id, seen_at_secs, outcome, person_typed FROM session_limit_history
                 WHERE seen_at_secs BETWEEN ?1 AND ?2 AND (?3 IS NULL OR account_id = ?3)
                 ORDER BY seen_at_secs DESC, session_id, account_id",
                &[
                    since.into(),
                    now.into(),
                    account.map_or(SqlVal::Null, login_id),
                ],
            )
        })?;
        let mut summary = SessionLimitSummary::default();
        for row in rows {
            summary.total += 1;
            let outcome = match row.text(2) {
                "went_on" if row.get_u64(3) == 0 => {
                    summary.went_on_without_you += 1;
                    continue;
                }
                "stood" => LimitOutcome::Stood,
                "closed" => LimitOutcome::Closed,
                "person_stepped_in" | "went_on" => LimitOutcome::PersonSteppedIn,
                _ => LimitOutcome::Pending,
            };
            summary.exceptions.push(LimitException {
                session_id: row.get_string(0),
                task_id: None,
                seen_at_secs: row.get_u64(1),
                outcome,
            });
        }
        Ok(summary)
    }

    /// Apply one wrapper report. The session, original sighting and destination
    /// keep a delayed activity update from settling a later move.
    pub fn observe_session_limit(
        &self,
        event: &PoolEvent,
        progress: Option<&LimitProgress>,
        now: u64,
    ) -> Result<(), String> {
        let seen = progress.map_or(now, |p| p.seen_at_secs.min(now));
        let model = || {
            progress
                .and_then(|p| p.model.as_deref())
                .filter(|s| LimitProgress::identifier(s))
        };
        let effort = || progress.and_then(|p| p.effort);
        let typed = progress.is_some_and(|p| p.person_typed);
        match event {
            PoolEvent::LimitHit {
                session_id,
                account_id,
                provider,
                resolved_by_reset,
                ..
            } => self.insert_limit(
                &SessionLimit {
                    session: session_id,
                    account: account_id.clone(),
                    provider: *provider,
                    kind: progress.and_then(|p| p.kind),
                    model: model(),
                    effort: effort(),
                    seen_at_secs: seen,
                },
                now,
                *resolved_by_reset,
                typed,
            ),
            PoolEvent::HandoffCommitted(move_to) => {
                self.add_missed_limit(&move_to.session_id, progress, now)?;
                self.lock().conn.execute(
                    "UPDATE session_limit_history SET
                        action = CASE WHEN provider = ?4 THEN 'moved' ELSE 'changed_client' END,
                        moved_at_secs = ?3, next_provider = ?4, next_account_id = ?5,
                        next_model = ?6, next_effort = ?7, person_typed = person_typed OR ?8
                     WHERE session_id = ?1 AND account_id = ?2 AND seen_at_secs <= ?3
                        AND outcome IS NULL AND moved_at_secs IS NULL",
                    &[
                        move_to.session_id.0.as_str().into(),
                        login_id(&move_to.from_account),
                        move_to.committed_at_secs.into(),
                        move_to.to_provider.as_str().into(),
                        login_id(&move_to.to_account),
                        model().map_or(SqlVal::Null, SqlVal::from),
                        effort().map_or(SqlVal::Null, |e| e.name().into()),
                        typed.into(),
                    ],
                )?;
                self.record_commit();
                Ok(())
            }
            PoolEvent::SessionStatus { session_id, .. }
            | PoolEvent::SessionEnded { session_id, .. } => {
                self.add_missed_limit(session_id, progress, now)?;
                let answer = progress
                    .and_then(|p| p.first_answer_at_secs)
                    .filter(|at| *at >= seen && *at <= now);
                let waited = progress.is_some_and(|p| p.waited);
                if let Some(progress) = progress
                    && (answer.is_some() || typed || waited)
                {
                    self.write_tx(|db| {
                        // An older wrapper only names the second. Accept that
                        // when it identifies exactly one limit for the session.
                        // An answer can also arrive after the daemon gave up on it.
                        db.execute(
                            "UPDATE session_limit_history SET
                               action = CASE WHEN ?3 AND action = 'nothing' THEN 'waited' ELSE action END,
                               person_typed = CASE WHEN ?5 IS NULL THEN person_typed OR ?4 ELSE ?4 END,
                               first_answer_at_secs = ?5,
                               outcome = CASE
                                   WHEN ?5 IS NULL THEN NULL
                                   WHEN ?5 >= moved_at_secs + ?8 THEN 'stood'
                                   WHEN ?4 THEN 'person_stepped_in'
                                   ELSE 'went_on' END,
                               next_provider = CASE WHEN ?5 IS NULL THEN next_provider ELSE coalesce(next_provider, provider) END,
                               next_account_id = CASE WHEN ?5 IS NULL THEN next_account_id ELSE coalesce(next_account_id, account_id) END,
                               next_model = CASE WHEN ?5 IS NULL THEN next_model ELSE coalesce(?6, next_model) END,
                               next_effort = CASE WHEN ?5 IS NULL THEN next_effort ELSE coalesce(?7, next_effort) END
                             WHERE session_id = ?1 AND seen_at_secs = ?2
                               AND (outcome IS NULL OR (?5 IS NOT NULL AND outcome = 'stood'
                                   AND first_answer_at_secs IS NULL))
                               AND (account_id = ?9 OR (?9 IS NULL AND 1 = (
                                   SELECT count(*) FROM session_limit_history
                                   WHERE session_id = ?1 AND seen_at_secs = ?2
                               )))",
                            &[
                                session_id.0.as_str().into(),
                                seen.into(),
                                waited.into(),
                                typed.into(),
                                answer.map_or(SqlVal::Null, SqlVal::from),
                                model().map_or(SqlVal::Null, SqlVal::from),
                                effort().map_or(SqlVal::Null, |e| e.name().into()),
                                LimitProgress::ANSWER_WAIT_SECS.into(),
                                progress.from_account.as_ref().map_or(SqlVal::Null, login_id),
                            ],
                        )?;
                        // The login after a move can be full as well, and the session moves
                        // once more. Its answer then ends the limits before this one too.
                        if let Some(at) = answer {
                            db.execute(
                                "UPDATE session_limit_history SET
                                   person_typed = person_typed OR ?4, first_answer_at_secs = ?3,
                                   outcome = CASE WHEN person_typed OR ?4
                                       THEN 'person_stepped_in' ELSE 'went_on' END
                                 WHERE session_id = ?1 AND seen_at_secs < ?2
                                   AND moved_at_secs <= ?3 AND moved_at_secs + ?5 > ?3
                                   AND first_answer_at_secs IS NULL
                                   AND (outcome IS NULL OR outcome = 'stood')",
                                &[
                                    session_id.0.as_str().into(),
                                    seen.into(),
                                    at.into(),
                                    typed.into(),
                                    LimitProgress::ANSWER_WAIT_SECS.into(),
                                ],
                            )?;
                        }
                        Ok(())
                    })?;
                }
                if matches!(event, PoolEvent::SessionEnded { .. }) {
                    self.end_session_limits(&session_id.0, now)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// The daemon can have been away when the session reached its limit. Every later report
    /// names that limit, so the first one that arrives adds its row. By then the model can be
    /// the next login's, so the row leaves it out.
    fn add_missed_limit(
        &self,
        session: &SessionId,
        progress: Option<&LimitProgress>,
        now: u64,
    ) -> Result<(), String> {
        let Some(facts) = progress else { return Ok(()) };
        let (Some(account), Some(provider)) = (facts.from_account.clone(), facts.provider) else {
            return Ok(());
        };
        let limit = SessionLimit {
            session,
            account,
            provider,
            kind: facts.kind,
            model: None,
            effort: None,
            seen_at_secs: facts.seen_at_secs.min(now),
        };
        self.insert_limit(&limit, now, false, facts.person_typed)
    }

    /// Nobody answers once the session's program is gone. A closed pane takes it away before it
    /// can say so.
    pub fn end_session_limits(&self, session: &str, now: u64) -> Result<usize, String> {
        let changed = self.lock().conn.execute(
            "UPDATE session_limit_history SET outcome =
              CASE WHEN moved_at_secs + ?3 <= ?2 THEN 'stood' ELSE 'closed' END
             WHERE session_id = ?1 AND outcome IS NULL",
            &[
                session.into(),
                now.into(),
                LimitProgress::ANSWER_WAIT_SECS.into(),
            ],
        )?;
        self.record_commit();
        Ok(changed)
    }

    /// A move that never answered survives a daemon restart. Waiting for
    /// room on the original login has no ten-minute deadline.
    pub fn expire_session_limits(&self, now: u64) -> Result<usize, String> {
        let changed = self.lock().conn.execute(
            "UPDATE session_limit_history SET outcome = 'stood'
             WHERE outcome IS NULL AND moved_at_secs <= ?1 - ?2",
            &[now.into(), LimitProgress::ANSWER_WAIT_SECS.into()],
        )?;
        self.record_commit();
        Ok(changed)
    }

    pub fn session_waiting_for_room(
        &self,
        session: &str,
        account: &AccountId,
    ) -> Result<(), String> {
        self.lock()
            .conn
            .execute(
                "UPDATE session_limit_history SET action = 'waited'
                 WHERE session_id = ?1 AND account_id = ?2 AND outcome IS NULL AND action = 'nothing'",
                &[session.into(), login_id(account)],
            )?;
        self.record_commit();
        Ok(())
    }

    /// Keep the first sighting across retries, including while the session waits.
    pub fn record_session_limit_at(
        &self,
        limit: &SessionLimit<'_>,
        now_secs: u64,
    ) -> Result<(), String> {
        self.insert_limit(limit, now_secs, false, false)
    }

    fn insert_limit(
        &self,
        limit: &SessionLimit<'_>,
        now_secs: u64,
        reset: bool,
        typed: bool,
    ) -> Result<(), String> {
        if !LimitProgress::identifier(&limit.session.0) {
            return Err("Invalid session id for limit history".into());
        }
        let kind = match limit.kind {
            Some(LimitKind::Session) => "session".into(),
            Some(LimitKind::Week) => "week".into(),
            Some(LimitKind::Model) => "model".into(),
            None => SqlVal::Null,
        };
        let oldest = now_secs.saturating_sub(QUOTA_HISTORY_RETENTION_SECS);
        self.write_tx(|db| {
            db.execute(
                "DELETE FROM session_limit_history WHERE seen_at_secs < ?1",
                &[oldest.into()],
            )?;
            if limit.seen_at_secs >= oldest {
                db.execute(
                    "INSERT INTO session_limit_history
                        (session_id, seen_at_secs, account_id, provider, kind, model, effort,
                         action, person_typed, next_account_id, next_provider, next_model, next_effort)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, CASE WHEN ?8 THEN 'claimed_reset' ELSE 'nothing' END,
                         ?9, CASE WHEN ?8 THEN ?3 END, CASE WHEN ?8 THEN ?4 END,
                         CASE WHEN ?8 THEN ?6 END, CASE WHEN ?8 THEN ?7 END) ON CONFLICT DO NOTHING",
                    &[
                        limit.session.0.as_str().into(),
                        limit.seen_at_secs.into(),
                        login_id(&limit.account),
                        limit.provider.as_str().into(),
                        kind,
                        limit
                            .model
                            .filter(|s| LimitProgress::identifier(s))
                            .map_or(SqlVal::Null, SqlVal::from),
                        limit.effort.map_or(SqlVal::Null, |e| e.name().into()),
                        reset.into(),
                        typed.into(),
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

    fn report(session: &SessionId) -> PoolEvent {
        PoolEvent::SessionStatus {
            session_id: session.clone(),
            activity: vapor_proto::SessionActivity::Idle,
            attention: None,
            detail: None,
        }
    }

    fn refused(store: &VaporStore, session: &SessionId, reset: bool) -> LimitProgress {
        let facts = LimitProgress {
            seen_at_secs: NOW,
            from_account: Some(AccountId("codex:first".into())),
            model: Some("gpt-6.3-astra".into()),
            effort: Some(Effort::Persistent),
            kind: Some(LimitKind::Session),
            ..Default::default()
        };
        let event = PoolEvent::LimitHit {
            session_id: session.clone(),
            account_id: AccountId("codex:first".into()),
            provider: ProviderKind::Codex,
            reason: "not stored".into(),
            resolved_by_reset: reset,
        };
        let before = rows(store).len();
        for now in [NOW, NOW + 1] {
            store
                .observe_session_limit(&event, Some(&facts), now)
                .unwrap();
        }
        assert_eq!(rows(store).len(), before + 1);
        facts
    }

    fn moved(store: &VaporStore, session: &SessionId) -> LimitProgress {
        moved_at(store, session, NOW + 10)
    }

    fn moved_at(store: &VaporStore, session: &SessionId, at: u64) -> LimitProgress {
        let mut facts = refused(store, session, false);
        facts.model = Some("claude-opus-5-6".into());
        facts.effort = Some(Effort::Max);
        let event = PoolEvent::HandoffCommitted(vapor_proto::HandoffReceipt {
            session_id: session.clone(),
            swap_epoch: vapor_proto::SwapEpoch(1),
            from_account: AccountId("codex:first".into()),
            to_account: AccountId("claude:second".into()),
            to_provider: ProviderKind::Claude,
            committed_at_secs: at,
            reason: None,
        });
        store
            .observe_session_limit(&event, Some(&facts), at)
            .unwrap();
        facts
    }

    // [sessions.live] A limit alone isn't a switch. Use the commit time.
    #[test]
    fn fuel_markers_follow_committed_switches() {
        let db = VaporStore::open_in_memory("test").unwrap();
        refused(&db, &SessionId("waiting".into()), false);
        moved(&db, &SessionId("worker".into()));
        db.fuel_events(NOW, NOW + 9, |_| panic!("outside the window"))
            .unwrap();
        let mut events = Vec::new();
        db.fuel_events(NOW + 10, NOW + 10, |page| events.extend(page))
            .unwrap();
        assert_eq!(
            events,
            [crate::used::FuelMark::Switch {
                wrapper: "worker".into(),
                at: NOW + 10
            }]
        );
    }

    // [shepherd.disk] A missing answer belongs to one move, even if the
    // wrapper later reports the same error about a different message.
    #[test]
    fn a_new_limit_or_person_taking_over_settles_an_old_handoff_for_the_sweep() {
        let store = VaporStore::open_in_memory("test").unwrap();
        let target = AccountId("claude:second".into());
        for (pid, typed) in [(1, true), (2, false)] {
            let session = SessionId::new(pid, NOW - 10);
            let mut facts = moved(&store, &session);
            let check = |login: &AccountId, provider| {
                store.unanswered_switch(&session, login, provider).unwrap()
            };
            assert_eq!(check(&target, ProviderKind::Claude), Some(NOW + 10));
            assert_eq!(check(&target, ProviderKind::Codex), None);
            assert_eq!(
                check(&AccountId("claude:other".into()), ProviderKind::Claude),
                None
            );
            if typed {
                facts.person_typed = true;
                store
                    .observe_session_limit(&report(&session), Some(&facts), NOW + 20)
                    .unwrap();
            } else {
                store
                    .record_session_limit_at(&limit(&session, NOW + 20), NOW + 20)
                    .unwrap();
            }
            assert_eq!(check(&target, ProviderKind::Claude), None);
        }
    }

    // [shepherd.disk] Only the latest limit on the session's current login counts.
    #[test]
    fn sweep_ignores_other_logins_and_limits_with_a_response() {
        let store = VaporStore::open_in_memory("test").unwrap();
        let session = SessionId::new(1, NOW - 10);
        let own = AccountId("codex:first".into());
        let other = AccountId("codex:other".into());
        let unresolved = |session: &SessionId| {
            store
                .unresolved_session_limit(session, &own, ProviderKind::Codex)
                .unwrap()
        };
        refused(&store, &session, false);
        assert_eq!(unresolved(&session), Some(NOW));
        assert_eq!(
            store
                .unresolved_session_limit(&session, &own, ProviderKind::Claude)
                .unwrap(),
            None
        );
        assert_eq!(
            store
                .unresolved_session_limit(&session, &other, ProviderKind::Codex)
                .unwrap(),
            None
        );
        let mut next = limit(&session, NOW + 1);
        next.account = other;
        store.record_session_limit_at(&next, NOW + 1).unwrap();
        store
            .session_waiting_for_room(&session.0, &next.account)
            .unwrap();
        assert_eq!(unresolved(&session), None);

        let reset = SessionId::new(2, NOW - 10);
        refused(&store, &reset, true);
        let switched = SessionId::new(3, NOW - 10);
        moved(&store, &switched);
        let waiting = SessionId::new(4, NOW - 10);
        refused(&store, &waiting, false);
        store.session_waiting_for_room(&waiting.0, &own).unwrap();
        let typed = SessionId::new(5, NOW - 10);
        let mut facts = refused(&store, &typed, false);
        facts.person_typed = true;
        store
            .observe_session_limit(&report(&typed), Some(&facts), NOW + 1)
            .unwrap();
        let closed = SessionId::new(6, NOW - 10);
        refused(&store, &closed, false);
        store.end_session_limits(&closed.0, NOW + 1).unwrap();
        for id in [&reset, &switched, &waiting, &typed, &closed] {
            assert_eq!(unresolved(id), None, "{id:?}");
        }
    }

    #[test]
    fn one_answer_cannot_settle_two_logins_that_hit_limits_in_the_same_second() {
        let store = VaporStore::open_in_memory("test").unwrap();
        let session = SessionId::new(1, NOW - 10);
        let mut facts = moved_at(&store, &session, NOW);
        let mut second = limit(&session, NOW);
        second.account = AccountId("claude:second".into());
        second.provider = ProviderKind::Claude;
        store.record_session_limit_at(&second, NOW).unwrap();

        facts.first_answer_at_secs = Some(NOW + 1);
        // An older wrapper can't say which of the two answered.
        facts.from_account = None;
        store
            .observe_session_limit(&report(&session), Some(&facts), NOW + 1)
            .unwrap();
        assert_eq!(
            store
                .session_limits(None, NOW, NOW + 1)
                .unwrap()
                .went_on_without_you,
            0
        );

        facts.from_account = Some(second.account.clone());
        store
            .observe_session_limit(&report(&session), Some(&facts), NOW + 1)
            .unwrap();
        let answered = store
            .session_limits(Some(&second.account), NOW, NOW + 1)
            .unwrap();
        assert_eq!(answered.went_on_without_you, 1);
        assert_eq!(store.expire_session_limits(NOW + 600).unwrap(), 1);
        let all = store.session_limits(None, NOW, NOW + 600).unwrap();
        assert_eq!((all.total, all.went_on_without_you), (2, 1));
        assert_eq!(all.exceptions[0].outcome, LimitOutcome::Stood);
    }

    #[test]
    fn a_move_without_an_answer_stands_ten_minutes_after_commit_even_across_restart() {
        let dir = TestDir::new("limit-timeout");
        let path = dir.join("vapor.db");
        let store = VaporStore::open(&path, "test").unwrap();
        let session = SessionId::new(1, NOW - 10);
        let facts = moved(&store, &session);
        store
            .observe_session_limit(&report(&session), Some(&facts), NOW + 11)
            .unwrap();
        drop(store);
        let store = VaporStore::open(&path, "test").unwrap();
        assert_eq!(store.expire_session_limits(NOW + 609).unwrap(), 0);
        assert_eq!(rows(&store)[0].0[14], SqlVal::Null);
        assert_eq!(store.expire_session_limits(NOW + 610).unwrap(), 1);
        let saved = rows(&store);
        assert_eq!(saved[0].text(14), "stood");
        assert_eq!(saved[0].0[13], SqlVal::Null);
        assert_eq!(store.expire_session_limits(NOW + 611).unwrap(), 0);
    }

    #[test]
    fn the_first_answer_after_restart_closes_just_the_move_it_belongs_to() {
        let dir = TestDir::new("limit-answer");
        let path = dir.join("vapor.db");
        let store = VaporStore::open(&path, "test").unwrap();
        let session = SessionId::new(1, NOW - 10);
        let mut facts = moved(&store, &session);
        drop(store);
        let store = VaporStore::open(&path, "test").unwrap();
        for at in [NOW + 11, NOW + 12] {
            facts.first_answer_at_secs = Some(at);
            store
                .observe_session_limit(&report(&session), Some(&facts), at)
                .unwrap();
        }
        assert_eq!(store.expire_session_limits(NOW + 610).unwrap(), 0);
        let saved = rows(&store);
        let row = &saved[0];
        assert_eq!(row.text(7), "changed_client");
        assert_eq!(row.text(9), "claude:second");
        assert_eq!(row.text(10), "claude");
        assert_eq!(row.text(11), "claude-opus-5-6");
        assert_eq!(row.text(12), "max");
        assert_eq!(row.get_u64(13), NOW + 11);
        assert_eq!(row.text(14), "went_on");
        assert_eq!(row.get_u64(15), 0);
    }

    #[test]
    fn closing_a_waiting_session_has_no_answer_and_no_move_deadline() {
        let store = VaporStore::open_in_memory("test").unwrap();
        let session = SessionId::new(1, NOW - 10);
        refused(&store, &session, false);
        store
            .session_waiting_for_room(&session.0, &AccountId("codex:first".into()))
            .unwrap();
        assert_eq!(store.expire_session_limits(NOW + 900).unwrap(), 0);
        let end = PoolEvent::SessionEnded {
            session_id: session,
            account_id: AccountId("codex:first".into()),
            provider: ProviderKind::Codex,
            cwd: String::new(),
            exit_code: 0,
            transcript_path: None,
            duration_secs: 910,
        };
        store.observe_session_limit(&end, None, NOW + 900).unwrap();
        let saved = rows(&store);
        assert_eq!(saved[0].text(7), "waited");
        assert_eq!(saved[0].0[13], SqlVal::Null);
        assert_eq!(saved[0].text(14), "closed");
    }

    #[test]
    fn typing_before_the_first_answer_is_remembered_after_an_inline_reset() {
        let store = VaporStore::open_in_memory("test").unwrap();
        let session = SessionId::new(1, NOW - 10);
        let mut facts = refused(&store, &session, true);
        facts.person_typed = true;
        store
            .observe_session_limit(&report(&session), Some(&facts), NOW + 2)
            .unwrap();
        assert_eq!(rows(&store)[0].0[14], SqlVal::Null);
        facts.first_answer_at_secs = Some(NOW + 3);
        store
            .observe_session_limit(&report(&session), Some(&facts), NOW + 4)
            .unwrap();
        let saved = rows(&store);
        assert_eq!(saved[0].text(7), "claimed_reset");
        assert_eq!(saved[0].text(9), "codex:first");
        assert_eq!(saved[0].get_u64(13), NOW + 3);
        assert_eq!(saved[0].text(14), "person_stepped_in");
        assert_eq!(saved[0].get_u64(15), 1);
    }

    // [usage.actions]
    #[test]
    fn only_unassisted_answers_count_and_exceptions_are_newest_first() {
        let store = VaporStore::open_in_memory("test").unwrap();
        let first = SessionId::new(1, NOW - 10);
        let mut facts = moved(&store, &first);
        facts.first_answer_at_secs = Some(NOW + 11);
        store
            .observe_session_limit(&report(&first), Some(&facts), NOW + 11)
            .unwrap();
        let second = SessionId::new(2, NOW);
        let third = SessionId::new(3, NOW);
        for (session, at) in [(&first, NOW - 1), (&second, NOW + 1), (&third, NOW + 2)] {
            store
                .record_session_limit_at(&limit(session, at), NOW + 12)
                .unwrap();
        }
        facts.seen_at_secs = NOW + 2;
        facts.person_typed = true;
        store
            .observe_session_limit(&report(&third), Some(&facts), NOW + 12)
            .unwrap();
        let summary = store.session_limits(None, NOW, NOW + 12).unwrap();
        assert_eq!((summary.total, summary.went_on_without_you), (3, 1));
        assert_eq!(summary.exceptions.len(), 2);
        assert_eq!(summary.exceptions[0].session_id, third.0);
        assert_eq!(summary.exceptions[0].outcome, LimitOutcome::PersonSteppedIn);
        assert_eq!(summary.exceptions[1].session_id, second.0);
        assert_eq!(summary.exceptions[1].outcome, LimitOutcome::Pending);
        let other = AccountId("claude:second".into());
        assert_eq!(
            store
                .session_limits(Some(&other), NOW, NOW + 12)
                .unwrap()
                .total,
            0
        );
        assert_eq!(store.session_limits(None, NOW, NOW + 1).unwrap().total, 2);
    }

    /// The next login can be full as well, and the session moves again. One answer within ten
    /// minutes of both moves ends both limits well, and a key before it counts for both.
    #[test]
    fn one_answer_ends_each_limit_that_the_session_moved_on_from() {
        let second = AccountId("claude:second".into());
        for (typed, answer, unassisted, first_ends) in [
            (false, NOW + 60, 2, None),
            (true, NOW + 60, 0, Some(LimitOutcome::PersonSteppedIn)),
            (false, NOW + 610, 1, Some(LimitOutcome::Stood)),
        ] {
            let store = VaporStore::open_in_memory("test").unwrap();
            let session = SessionId::new(1, NOW - 10);
            moved(&store, &session);
            let mut again = limit(&session, NOW + 40);
            again.account = second.clone();
            again.provider = ProviderKind::Claude;
            store.record_session_limit_at(&again, NOW + 40).unwrap();
            let mut facts = LimitProgress {
                seen_at_secs: NOW + 40,
                from_account: Some(second.clone()),
                ..Default::default()
            };
            let receipt = vapor_proto::HandoffReceipt {
                session_id: session.clone(),
                swap_epoch: vapor_proto::SwapEpoch(2),
                from_account: second.clone(),
                to_account: AccountId("claude:third".into()),
                to_provider: ProviderKind::Claude,
                committed_at_secs: NOW + 50,
                reason: None,
            };
            let event = PoolEvent::HandoffCommitted(receipt);
            store
                .observe_session_limit(&event, Some(&facts), NOW + 50)
                .unwrap();

            facts.person_typed = typed;
            facts.first_answer_at_secs = Some(answer);
            store.expire_session_limits(answer).unwrap();
            store
                .observe_session_limit(&report(&session), Some(&facts), answer)
                .unwrap();
            let all = store.session_limits(None, NOW, NOW + 900).unwrap();
            assert_eq!((all.total, all.went_on_without_you), (2, unassisted));
            assert_eq!(all.exceptions.last().map(|e| e.outcome), first_ends);
        }
    }

    /// The daemon was away, or busy, when the session answered. What counts is when it did.
    #[test]
    fn an_answer_that_arrives_after_the_ten_minutes_counts_by_its_own_time() {
        for (answer, outcome) in [(NOW + 100, "went_on"), (NOW + 610, "stood")] {
            let store = VaporStore::open_in_memory("test").unwrap();
            let session = SessionId::new(1, NOW - 10);
            let mut facts = moved(&store, &session);
            assert_eq!(store.expire_session_limits(NOW + 700).unwrap(), 1);
            // A status without an answer leaves the row alone.
            facts.waited = true;
            for at in [None, Some(answer)] {
                facts.first_answer_at_secs = at;
                store
                    .observe_session_limit(&report(&session), Some(&facts), NOW + 700)
                    .unwrap();
                let end = if at.is_some() { outcome } else { "stood" };
                assert_eq!(rows(&store)[0].text(14), end);
            }
        }
    }

    /// The report of the limit goes out once. When the daemon misses it, each later report
    /// still names the limit, and all of them together make one row.
    #[test]
    fn a_limit_that_the_daemon_missed_is_added_once_by_a_later_report() {
        let store = VaporStore::open_in_memory("test").unwrap();
        let session = SessionId::new(1, NOW - 10);
        let mut facts = LimitProgress {
            seen_at_secs: NOW,
            from_account: Some(AccountId("codex:first".into())),
            model: Some("claude-opus-5-6".into()),
            ..Default::default()
        };
        let tell = |facts: &LimitProgress, at| {
            store
                .observe_session_limit(&report(&session), Some(facts), at)
                .unwrap();
        };
        // An earlier wrapper doesn't name the client, and this one names it with the limit.
        tell(&facts, NOW + 1);
        assert!(rows(&store).is_empty());

        facts.provider = Some(ProviderKind::Codex);
        tell(&facts, NOW + 30);
        tell(&facts, NOW + 31);
        let open = rows(&store);
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].get_u64(1), NOW);
        assert_eq!(open[0].text(3), "codex");
        assert_eq!(
            open[0].0[5],
            SqlVal::Null,
            "the model can be the next one's"
        );
        assert_eq!(open[0].0[14], SqlVal::Null);

        facts.first_answer_at_secs = Some(NOW + 40);
        tell(&facts, NOW + 41);
        tell(&facts, NOW + 42);
        let ended = rows(&store);
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].text(14), "went_on");
        assert_eq!(store.end_session_limits(&session.0, NOW + 50).unwrap(), 0);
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
