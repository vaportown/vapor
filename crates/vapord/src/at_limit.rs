// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What only the daemon knows about each login when a session is at its limit: how many sessions
//! work there, and the free reset that Vapor may claim or is claiming.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use vapor_core::lease::{LeaseSelection, PoolLedger};
use vapor_core::order::{FreeReset, has_room};
use vapor_core::ranking;
use vapor_proto::{
    AccountId, AccountRecord, AcquireLeaseRequest, Lease, PoolSnapshot, ProviderKind, SessionId,
    TaskState,
};
use vapor_providers::at_limit::{Notes, describe};
use vapor_providers::codex_rpc::automatic_claim_blocked;

use crate::auto_claim::unattended_allowed;
use crate::state::DaemonState;

#[cfg(test)]
thread_local! {
    static JOURNAL_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The sessions between two turns, each with its login.
pub(crate) type Resting = BTreeMap<SessionId, Option<AccountId>>;

/// Tells every session that a claim of this login is under way, for as long as it lives.
pub(crate) struct Claiming {
    state: DaemonState,
    /// Nothing when another claim of the same login began before this one.
    login: Option<AccountId>,
}

impl Drop for Claiming {
    fn drop(&mut self) {
        if let Some(login) = &self.login {
            self.state.usage_notes().claims().remove(login);
        }
    }
}

impl DaemonState {
    pub(crate) fn claiming(&self, login: &AccountId) -> Claiming {
        let mut claims = self.usage_notes().claims();
        let first = !claims.contains_key(login);
        if first {
            claims.insert(login.clone(), Self::now_secs());
        }
        Claiming {
            state: self.clone(),
            login: first.then(|| login.clone()),
        }
    }

    pub(crate) fn note_for_limits(&self, snapshot: &mut PoolSnapshot) {
        let now = snapshot.generated_at_secs;
        let at_work = at_work(&snapshot.leases, &self.resting());
        let may_claim = self.claims_resets();
        for row in &mut snapshot.accounts {
            let notes = Notes {
                at_work: at_work.get(&row.id).copied().unwrap_or(0),
                reset: self.free_reset(row, may_claim, now),
            };
            notes.put_on(row);
        }
    }

    /// Leases a login of the request's own client, else of another one, and of Antigravity last,
    /// because one login serves all of its sessions. Of those that can carry one more session
    /// for a while, the pool takes the one that resets first. After them, each session gets
    /// about as much as the others. So many sessions don't crowd on one login. A login billed per
    /// token comes after all of these. A session that saw fewer than there are now at work on its
    /// login gets none. `resting` is read before the ledger is locked, or a wait for the sessions
    /// would hold up every lease.
    pub(crate) fn lease_in_order(
        &self,
        ledger: &mut PoolLedger,
        req: &AcquireLeaseRequest,
        now: u64,
        selection: LeaseSelection<'_>,
        resting: &Resting,
        saw: Option<u32>,
    ) -> Option<Lease> {
        let leases = ledger.leases().filter(|lease| lease.expires_at_secs > now);
        let starting_agy = ledger.starting_agy(req, now);
        let at_work = at_work(&leases.cloned().collect::<Vec<_>>(), resting);
        // Below, each place leaves out all other logins. The pool would take that for the
        // person's choice of a separate login, so this looks at the request as it came.
        let (apart, rows): (Vec<_>, Vec<_>) = {
            let is_apart = ledger.kept_apart_for_slot(req, now, selection.slot);
            ledger.accounts().partition(|row| is_apart(row))
        };
        let apart: Vec<_> = apart.into_iter().map(|row| row.id.clone()).collect();
        let mut places = BTreeMap::<_, Vec<AccountId>>::new();
        let some_included = rows.iter().any(|row| !ranking::per_token(row));
        for row in rows {
            let mut login = describe(row, None, now);
            login.at_work = at_work.get(&row.id).copied().unwrap_or(0);
            // The session wants to leave its client if it allows another one.
            let named = (row.provider != req.provider) == req.allow_cross_provider
                && !req.exclude_accounts.contains(&row.id);
            if named && saw.is_some_and(|saw| login.at_work > saw) {
                return None;
            }
            let limits = login.five_hour.iter().chain(&login.week);
            let left = limits.map(|limit| u32::from(limit.used.remaining())).min();
            let share = left.unwrap_or(0) / (login.at_work + 1);
            let little = (!has_room(&login, now)).then_some(Reverse(share));
            let last = row.provider == ProviderKind::Antigravity;
            let costs = some_included && ranking::per_token(row) && !ranking::unread(row);
            let prefer = starting_agy && row.agy_default();
            let place = (costs, row.provider != req.provider, last, !prefer, little);
            places.entry(place).or_default().push(row.id.clone());
        }
        places.values().find_map(|place| {
            let mut only = req.clone();
            let others = places.values().flatten().filter(|id| !place.contains(id));
            only.exclude_accounts.extend(others.chain(&apart).cloned());
            ledger.acquire_with_selection(&only, now, self.policy(), selection)
        })
    }

    pub(crate) fn resting(&self) -> Resting {
        let resting = self.with_tasks(|tasks| {
            let rests = |state| matches!(state, TaskState::Waiting | TaskState::Idle);
            let tasks = tasks.records().filter(|task| rests(task.state));
            let on = tasks.filter_map(|t| Some((t.session_id.clone()?, t.account_id.clone())));
            on.collect()
        });
        resting.unwrap_or_default()
    }

    fn free_reset(&self, row: &AccountRecord, may_claim: bool, now: u64) -> Option<FreeReset> {
        let offer = self.usage_notes().offer(&row.id, now);
        let ends = offer.and_then(|(ends, _)| ends);
        let claimed_at = self.usage_notes().claims().get(&row.id).copied();
        if claimed_at.is_some() {
            return Some(FreeReset { ends, claimed_at });
        }
        // The Codex journal is read in full for each login that can use a reset.
        let by_vapor = offer.is_some_and(|(_, by_vapor)| by_vapor);
        if !by_vapor || !may_claim || !unattended_allowed(row) {
            return None;
        }
        let journal = || {
            #[cfg(test)]
            JOURNAL_READS.set(JOURNAL_READS.get() + 1);
            self.state_dir().join("codex-resets.json")
        };
        let open = match row.provider {
            ProviderKind::Claude => self.may_press(&row.id, now),
            ProviderKind::Codex => {
                self.auto_claim_after(&row.id) <= now
                    && !automatic_claim_blocked(&journal(), &row.id.0, now)
            }
            ProviderKind::Antigravity | ProviderKind::Grok => false,
        };
        open.then_some(FreeReset { ends, claimed_at })
    }
}

/// The sessions in a turn on each login. One that has just come hasn't said what it does yet,
/// and it came to work, also when it still waits at the limit of another login.
fn at_work(leases: &[Lease], resting: &Resting) -> BTreeMap<AccountId, u32> {
    let rests = |lease: &Lease| {
        let on = resting.get(&lease.session_id);
        on.is_some_and(|login| login.as_ref().is_none_or(|id| *id == lease.account_id))
    };
    let mut at_work = BTreeMap::new();
    for lease in leases.iter().filter(|lease| !rests(lease)) {
        *at_work.entry(lease.account_id.clone()).or_insert(0) += 1;
    }
    at_work
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::usage::Banked;
    use crate::missions::bench::task;
    use vapor_proto::{AccountReadiness, LeaseToken, ModelTier};

    fn local_pool(home: &std::path::Path) -> DaemonState {
        DaemonState::new(Default::default(), Some(home.join("pool.json")), None)
            .with_home_dir(home.to_owned())
    }

    fn asks(state: &DaemonState, session: u32) -> AcquireLeaseRequest {
        AcquireLeaseRequest {
            session_id: SessionId(format!("session-{session}")),
            host_id: state.host_id().clone(),
            provider: ProviderKind::Claude,
            tier: ModelTier::Standard,
            exclude_accounts: Vec::new(),
            allow_model_fallback: false,
            allow_cross_provider: true,
            has_queued_images: false,
            ttl_secs: 600,
        }
    }

    async fn put(state: &DaemonState, id: &str, left: u64, hours: u64) {
        let now = DaemonState::now_secs();
        let login = serde_json::json!({
            "id": id, "provider": id.split_once(':').unwrap().0, "label": id,
            "readiness": "ready", "active_sessions": 0, "active_frontier_sessions": 0,
            "supports_images": true,
            "usage": {
                "observed_at_secs": now, "groups": [], "earned_reset_available": false,
                "weekly": {
                    "used": 10_000 - left * 100, "resets_at_secs": now + hours * 3_600,
                    "window_secs": 604_800,
                },
            },
        });
        let login = serde_json::from_value(login).unwrap();
        state.ledger().write().await.upsert_account(login);
    }

    // [limit.switch] [limit.other-client] [usage.order] Many sessions reach a limit at once.
    #[tokio::test]
    async fn a_session_goes_where_it_can_work_for_a_while() {
        let state = DaemonState::new(Default::default(), None, None);
        // What is left of the week, and the hours until it resets.
        let logins = [
            ("claude:full", 0, 116),
            ("claude:first", 14, 60),
            ("claude:next", 40, 70),
            ("antigravity:local", 94, 74),
            ("codex:first", 23, 84),
            ("codex:next", 17, 89),
            ("codex:last", 30, 90),
        ];
        for (id, left, hours) in logins {
            put(&state, id, left, hours).await;
        }
        let mut sessions = 0;
        let mut go = async |many: usize, out: &[&str]| {
            let mut went = Vec::new();
            for _ in 0..many {
                sessions += 1;
                let out = out.iter().chain(&["claude:full"]);
                let mut request = asks(&state, sessions);
                request.exclude_accounts = out.map(|id| AccountId((*id).into())).collect();
                let lease = state.acquire_lease(request).await.unwrap().unwrap();
                went.push(lease.account_id.0);
            }
            went
        };
        // Each needs 2.5 points for an hour, and a tenth stays free.
        assert_eq!(go(2, &[]).await, ["claude:first"; 2]);
        assert_eq!(go(1, &[]).await, ["claude:next"]);
        // The own client goes first, also when little is left there.
        assert_eq!(go(1, &["claude:next"]).await, ["claude:first"]);
        let claude = ["claude:first", "claude:next"];
        assert_eq!(go(6, &claude).await, ["codex:first"; 6]);
        assert_eq!(go(3, &claude).await, ["codex:next"; 3]);
        assert_eq!(go(8, &claude).await, ["codex:last"; 8]);
        // Then little is left everywhere, and the next one goes where its share is largest.
        let shares = ["codex:next", "codex:next", "codex:last", "codex:first"];
        assert_eq!(go(4, &claude).await, shares);
        let others = [&claude[..], &shares[1..]].concat();
        assert_eq!(go(1, &others).await, ["antigravity:local"]);
    }

    // [usage.same-files]
    #[tokio::test]
    async fn a_new_session_stays_off_a_separate_login_that_has_more_room() {
        let state = DaemonState::new(Default::default(), None, None);
        let now = DaemonState::now_secs();
        let login = |id: &str, left: u64| -> AccountRecord {
            let login = serde_json::json!({
                "id": id, "provider": id.split_once(':').unwrap().0, "label": id,
                "readiness": "ready",
                "active_sessions": 0, "active_frontier_sessions": 0, "supports_images": true,
                "usage": {
                    "observed_at_secs": now, "groups": [], "earned_reset_available": false,
                    "weekly": {
                        "used": 10_000 - left * 100, "resets_at_secs": now + 216_000,
                        "window_secs": 604_800,
                    },
                },
            });
            serde_json::from_value(login).unwrap()
        };
        let mut work = login("claude:work", 90);
        work.set_sharing(vapor_proto::Sharing::Separate);
        for login in [work, login("claude:home", 3), login("codex:home", 50)] {
            state.ledger().write().await.upsert_account(login);
        }
        let goes = async |session: &str, out: &[&str]| {
            let request = AcquireLeaseRequest {
                session_id: SessionId(session.into()),
                host_id: state.host_id().clone(),
                provider: ProviderKind::Claude,
                tier: ModelTier::Standard,
                exclude_accounts: out.iter().map(|id| AccountId((*id).into())).collect(),
                allow_model_fallback: false,
                allow_cross_provider: true,
                has_queued_images: false,
                ttl_secs: 600,
            };
            let lease = state.acquire_lease(request).await.unwrap().unwrap();
            lease.account_id.0
        };
        assert_eq!(goes("new", &[]).await, "claude:home");
        // Whoever leaves out all others means this one.
        let others = ["claude:home", "codex:home"];
        assert_eq!(goes("named", &others).await, "claude:work");
        // Without room on the client's other login, the session goes to the next client.
        let full = login("claude:home", 0);
        state.ledger().write().await.upsert_account(full);
        assert_eq!(goes("next", &[]).await, "codex:home");
    }

    // [limit.switch] Several sessions look at once, and each names the same login.
    #[tokio::test]
    async fn a_session_that_saw_fewer_at_work_looks_again() {
        let state = DaemonState::new(Default::default(), None, None);
        put(&state, "claude:a", 90, 60).await;
        // An older version doesn't say what it saw.
        let sessions = [
            (Some(0), true),
            (Some(0), false),
            (Some(1), true),
            (None, true),
        ];
        for (session, (saw, gets)) in (1..).zip(sessions) {
            let mut request = asks(&state, session);
            request.allow_cross_provider = false;
            let lease = state.acquire_next(request, true, false, saw).await;
            assert_eq!(lease.unwrap().is_some(), gets, "{session}");
        }
        // A session that leaves its client still names the full logins there, for one more look.
        // How many work on those says nothing about the login that it goes to.
        put(&state, "claude:a", 0, 60).await;
        put(&state, "codex:a", 90, 60).await;
        let lease = state.acquire_next(asks(&state, 9), true, false, Some(0));
        assert!(lease.await.unwrap().is_some());
    }

    // [limit.claim] A local snapshot needs no claim history for logins without an offer.
    #[tokio::test]
    async fn a_snapshot_skips_the_journal_for_logins_without_resets() {
        let dir = tempfile::tempdir().unwrap();
        let state = local_pool(dir.path());
        let path = dir.path().join("codex-resets.json");
        std::fs::write(&path, r#"{"entries":[]}"#).unwrap();
        for i in 0..12 {
            put(&state, &format!("codex:{i}"), 90, 60).await;
        }
        JOURNAL_READS.set(0);
        let rows = state.local_snapshot().await.accounts;
        assert_eq!(rows.len(), 12);
        assert!(rows.iter().all(|row| Notes::of(row).reset.is_none()));
        assert_eq!(JOURNAL_READS.get(), 0);
    }

    // [limit.claim] Keep a claim in progress visible even after its offer disappears.
    #[tokio::test]
    async fn only_an_available_automatic_reset_needs_the_journal() {
        let dir = tempfile::tempdir().unwrap();
        let state = local_pool(dir.path());
        put(&state, "codex:a", 90, 60).await;
        let id = AccountId("codex:a".into());
        let row = state.account(&id).await.unwrap();
        let bank = |end, by_vapor| {
            state.usage_notes().bank(
                &id,
                Banked {
                    ends: vec![Some(end)],
                    by_vapor,
                },
            );
        };
        JOURNAL_READS.set(0);
        {
            let _claim = state.claiming(&id);
            let reset = state.free_reset(&row, false, 10).unwrap();
            assert!(reset.claimed_at.is_some());
            assert_eq!(reset.ends, None);
        }
        bank(10, true);
        assert_eq!(state.free_reset(&row, true, 10), None);
        bank(30, false);
        assert_eq!(state.free_reset(&row, true, 10), None);
        bank(30, true);
        assert_eq!(state.free_reset(&row, false, 10), None);
        let mut held = row.clone();
        held.readiness = AccountReadiness::Held {
            reason: "test".into(),
        };
        assert_eq!(state.free_reset(&held, true, 10), None);
        state.wait_to_claim(&id, 11).await;
        assert_eq!(state.free_reset(&row, true, 10), None);
        assert_eq!(JOURNAL_READS.get(), 0);

        let path = dir.path().join("codex-resets.json");
        let available = Some(FreeReset {
            ends: Some(30),
            claimed_at: None,
        });
        assert_eq!(state.free_reset(&row, true, 11), available);
        std::fs::create_dir(&path).unwrap();
        assert_eq!(state.free_reset(&row, true, 11), None);
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, "{").unwrap();
        assert_eq!(state.free_reset(&row, true, 11), None);
        std::fs::write(&path, r#"{"entries":[]}"#).unwrap();
        assert_eq!(state.free_reset(&row, true, 11), available);
        assert_eq!(JOURNAL_READS.get(), 4);
    }

    // [limit.switch] An idle session takes nothing from a login that has room for one more.
    #[tokio::test]
    async fn a_login_counts_the_sessions_that_work_there() {
        let dir = tempfile::tempdir().unwrap();
        let state = local_pool(dir.path());
        let now = DaemonState::now_secs();
        let login: AccountRecord = serde_json::from_value(serde_json::json!({
            "id": "codex:a", "provider": "codex", "label": "a", "readiness": "ready",
            "active_sessions": 0, "active_frontier_sessions": 0, "supports_images": true,
        }))
        .unwrap();
        let sessions = [
            ("works", Some((TaskState::Working, "codex:a"))),
            ("starts", Some((TaskState::Launching, "codex:a"))),
            ("rests", Some((TaskState::Idle, "codex:a"))),
            ("asks", Some((TaskState::Waiting, "codex:a"))),
            ("waited-elsewhere", Some((TaskState::Waiting, "codex:b"))),
            ("has-just-come", None),
        ];
        let lease = |(at, (id, _)): (usize, &(&str, _))| Lease {
            token: LeaseToken(at as u64 + 1),
            session_id: SessionId((*id).into()),
            host_id: state.host_id().clone(),
            account_id: login.id.clone(),
            provider: login.provider,
            tier: ModelTier::Standard,
            acquired_at_secs: now,
            expires_at_secs: now + 60,
        };
        let leases = sessions.iter().enumerate().map(lease).collect();
        for (id, session) in sessions {
            let Some((does, on)) = session else { continue };
            let mut task = task(id);
            (task.state, task.session_id) = (does, Some(SessionId(id.into())));
            task.account_id = Some(AccountId(on.into()));
            state.hold_tasks().upsert(task);
        }
        {
            let mut ledger = state.ledger().write().await;
            ledger.upsert_account(login.clone());
            ledger.restore_leases(leases, now);
        }
        let row = state.local_snapshot().await.accounts.remove(0);
        assert_eq!((row.active_sessions, Notes::of(&row).at_work), (6, 4));
        // Another machine doesn't hear of it.
        let row = state.snapshot().await.accounts.remove(0);
        assert_eq!(Notes::of(&row), Notes::default());

        // Whoever has the ledger doesn't wait for a change of the sessions.
        let resting = state.resting();
        let mut ledger = state.ledger().try_write().unwrap();
        let _change = state.hold_tasks();
        let mut request = asks(&state, 7);
        request.provider = login.provider;
        let selection = LeaseSelection::default();
        let lease = state.lease_in_order(&mut ledger, &request, now, selection, &resting, None);
        assert_eq!(lease.unwrap().account_id, login.id);
    }

    // [limit.switch] A login that shows no limits can be billed per token.
    #[tokio::test]
    async fn a_start_costs_nothing_while_the_included_login_has_a_third_of_its_week_left() {
        let state = DaemonState::new(Default::default(), None, None);
        put(&state, "claude:included", 34, 96).await;
        put(&state, "claude:paid", 0, 96).await;
        {
            let mut ledger = state.ledger().write().await;
            let id = AccountId("claude:paid".into());
            let mut paid = ledger.get_account(&id).unwrap().clone();
            paid.usage = None;
            assert!(vapor_core::ranking::per_token(&paid));
            ledger.upsert_account(paid);
        }
        let mut went = Vec::new();
        for session in 0..12 {
            let lease = state.acquire_lease(asks(&state, session)).await.unwrap();
            went.push(lease.unwrap().account_id.0);
        }
        assert_eq!(went, ["claude:included"; 12]);
        // The person named the other one, so the session leaves out all but that.
        let mut named = asks(&state, 12);
        named
            .exclude_accounts
            .push(AccountId("claude:included".into()));
        let lease = state.acquire_lease(named).await.unwrap();
        assert_eq!(lease.unwrap().account_id.0, "claude:paid");
    }
}
