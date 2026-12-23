// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What only the daemon knows about each login when a session is at its limit: how many sessions
//! work there, and the free reset that Vapor may claim or is claiming.

use std::collections::{BTreeMap, BTreeSet};

use vapor_core::order::FreeReset;
use vapor_proto::{AccountId, AccountRecord, Lease, PoolSnapshot, ProviderKind, TaskState};
use vapor_providers::at_limit::Notes;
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

    /// The sessions in a turn on each login. One that has just come hasn't said what it does
    /// yet, and it came to work.
    fn at_work(&self, leases: &[Lease]) -> BTreeMap<AccountId, u32> {
        let resting = self.with_tasks(|tasks| {
            let rests = |state| matches!(state, TaskState::Waiting | TaskState::Idle);
            let tasks = tasks.records().filter(|task| rests(task.state));
            let sessions = tasks.filter_map(|task| task.session_id.clone());
            sessions.collect::<BTreeSet<_>>()
        });
        let resting = resting.unwrap_or_default();
        let mut at_work = BTreeMap::new();
        for lease in leases.iter().filter(|l| !resting.contains(&l.session_id)) {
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
            ("works", Some(TaskState::Working)),
            ("starts", Some(TaskState::Launching)),
            ("rests", Some(TaskState::Idle)),
            ("asks", Some(TaskState::Waiting)),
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
            let Some(session) = session else { continue };
            let mut task = task(id);
            (task.state, task.session_id) = (session, Some(SessionId(id.into())));
            state.hold_tasks().upsert(task);
        }
        {
            let mut ledger = state.ledger().write().await;
            ledger.upsert_account(login.clone());
            ledger.restore_leases(leases, now);
        }
        let row = state.local_snapshot().await.accounts.remove(0);
        assert_eq!((row.active_sessions, Notes::of(&row).at_work), (5, 3));
        // Another machine doesn't hear of it.
        let row = state.snapshot().await.accounts.remove(0);
        assert_eq!(Notes::of(&row), Notes::default());
    }
}
