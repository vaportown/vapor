// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What only the daemon knows about each login when a session is at its limit: how many sessions
//! work there, and the free reset that Vapor may claim or is claiming.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use vapor_core::lease::{LeaseSelection, PoolLedger};
use vapor_core::order::{FreeReset, has_room};
use vapor_core::ranking;
use vapor_proto::{
    AccountId, AccountRecord, AcquireLeaseRequest, Lease, PoolSnapshot, ProviderKind, TaskState,
};
use vapor_providers::at_limit::{Notes, describe};
use vapor_providers::codex_rpc::automatic_claim_blocked;

use crate::auto_claim::unattended_allowed;
use crate::state::DaemonState;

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
        let at_work = self.at_work(&snapshot.leases);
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
    /// token comes after all of these.
    pub(crate) fn lease_in_order(
        &self,
        ledger: &mut PoolLedger,
        req: &AcquireLeaseRequest,
        now: u64,
        selection: LeaseSelection<'_>,
    ) -> Option<Lease> {
        let leases = ledger.leases().filter(|lease| lease.expires_at_secs > now);
        let at_work = self.at_work(&leases.cloned().collect::<Vec<_>>());
        let mut places = BTreeMap::<_, Vec<AccountId>>::new();
        let some_included = ledger.accounts().any(|row| !ranking::per_token(row));
        for row in ledger.accounts() {
            let mut login = describe(row, None, now);
            login.at_work = at_work.get(&row.id).copied().unwrap_or(0);
            let limits = login.five_hour.iter().chain(&login.week);
            let left = limits.map(|limit| u32::from(limit.used.remaining())).min();
            let share = left.unwrap_or(0) / (login.at_work + 1);
            let little = (!has_room(&login, now)).then_some(Reverse(share));
            let last = row.provider == ProviderKind::Antigravity;
            let costs = some_included && ranking::per_token(row) && !ranking::unread(row);
            let place = (costs, row.provider != req.provider, last, little);
            places.entry(place).or_default().push(row.id.clone());
        }
        places.values().find_map(|place| {
            let mut only = req.clone();
            let others = places.values().flatten().filter(|id| !place.contains(id));
            only.exclude_accounts.extend(others.cloned());
            ledger.acquire_with_selection(&only, now, self.policy(), selection)
        })
    }

    /// The sessions in a turn on each login. One that has just come hasn't said what it does
    /// yet, and it came to work, also when it still waits at the limit of another login.
    fn at_work(&self, leases: &[Lease]) -> BTreeMap<AccountId, u32> {
        let resting = self.with_tasks(|tasks| {
            let rests = |state| matches!(state, TaskState::Waiting | TaskState::Idle);
            let tasks = tasks.records().filter(|task| rests(task.state));
            let on = tasks.filter_map(|t| Some((t.session_id.clone()?, t.account_id.clone())));
            on.collect::<BTreeMap<_, _>>()
        });
        let resting = resting.unwrap_or_default();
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

    fn free_reset(&self, row: &AccountRecord, may_claim: bool, now: u64) -> Option<FreeReset> {
        let offer = self.usage_notes().offer(&row.id, now);
        let ends = offer.and_then(|(ends, _)| ends);
        let claimed_at = self.usage_notes().claims().get(&row.id).copied();
        if claimed_at.is_some() {
            return Some(FreeReset { ends, claimed_at });
        }
        let journal = || self.state_dir().join("codex-resets.json");
        let open = match row.provider {
            ProviderKind::Claude => self.may_press(&row.id, now),
            ProviderKind::Codex => {
                self.auto_claim_after(&row.id) <= now
                    && !automatic_claim_blocked(&journal(), &row.id.0, now)
            }
            ProviderKind::Antigravity => false,
        };
        let by_vapor = offer.is_some_and(|(_, by_vapor)| by_vapor);
        let free = by_vapor && may_claim && unattended_allowed(row) && open;
        free.then_some(FreeReset { ends, claimed_at })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::missions::bench::task;
    use vapor_proto::{LeaseToken, ModelTier, SessionId};

    // [limit.switch] [limit.other-client] [usage.order] Many sessions reach a limit at once.
    #[tokio::test]
    async fn a_session_goes_where_it_can_work_for_a_while() {
        let state = DaemonState::new(Default::default(), None, None);
        let now = DaemonState::now_secs();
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
            let week = serde_json::json!({
                "used": 10_000 - left * 100, "resets_at_secs": now + hours * 3_600,
                "window_secs": 604_800,
            });
            let login = serde_json::json!({
                "id": id, "provider": id.split_once(':').unwrap().0, "label": id,
                "readiness": "ready", "active_sessions": 0, "active_frontier_sessions": 0,
                "supports_images": true,
                "usage": {
                    "observed_at_secs": now, "weekly": week, "groups": [],
                    "earned_reset_available": false,
                },
            });
            let login = serde_json::from_value(login).unwrap();
            state.ledger().write().await.upsert_account(login);
        }
        let mut sessions = 0;
        let mut go = async |many: usize, out: &[&str]| {
            let mut went = Vec::new();
            for _ in 0..many {
                sessions += 1;
                let out = out.iter().chain(&["claude:full"]);
                let request = AcquireLeaseRequest {
                    session_id: SessionId(format!("session-{sessions}")),
                    host_id: state.host_id().clone(),
                    provider: ProviderKind::Claude,
                    tier: ModelTier::Standard,
                    exclude_accounts: out.map(|id| AccountId((*id).into())).collect(),
                    allow_model_fallback: false,
                    allow_cross_provider: true,
                    has_queued_images: false,
                    ttl_secs: 600,
                };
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

    // [limit.switch] An idle session takes nothing from a login that has room for one more.
    #[tokio::test]
    async fn a_login_counts_the_sessions_that_work_there() {
        let state = DaemonState::new(Default::default(), None, None);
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
    }

    // [limit.switch] A login that shows no limits can be billed per token.
    #[tokio::test]
    async fn a_start_costs_nothing_while_the_included_login_has_a_third_of_its_week_left() {
        let state = DaemonState::new(Default::default(), None, None);
        let now = DaemonState::now_secs();
        let usage = serde_json::json!({
            "observed_at_secs": now, "groups": [], "earned_reset_available": false,
            "weekly": {
                "used": 6_600, "resets_at_secs": now + 96 * 3_600, "window_secs": 604_800,
            },
        });
        for (id, usage) in [
            ("claude:included", usage),
            ("claude:paid", serde_json::Value::Null),
        ] {
            let login = serde_json::from_value(serde_json::json!({
                "id": id, "provider": "claude", "label": id, "readiness": "ready",
                "active_sessions": 0, "active_frontier_sessions": 0, "supports_images": true,
                "usage": usage,
            }));
            let login: AccountRecord = login.unwrap();
            assert_eq!(vapor_core::ranking::per_token(&login), id == "claude:paid");
            state.ledger().write().await.upsert_account(login);
        }
        let mut went = Vec::new();
        for session in 0..12 {
            let request = AcquireLeaseRequest {
                session_id: SessionId(format!("session-{session}")),
                host_id: state.host_id().clone(),
                provider: ProviderKind::Claude,
                tier: ModelTier::Standard,
                exclude_accounts: Vec::new(),
                allow_model_fallback: false,
                allow_cross_provider: true,
                has_queued_images: false,
                ttl_secs: 600,
            };
            let lease = state.acquire_lease(request).await.unwrap();
            went.push(lease.unwrap().account_id.0);
        }
        assert_eq!(went, ["claude:included"; 12]);
    }
}
