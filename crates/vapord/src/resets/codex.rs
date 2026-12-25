// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Questions about Codex credits and late limit reports after a confirmed reset.

use super::*;
use vapor_providers::at_limit;
use vapor_providers::codex_rpc::automatic_claim_blocked;

pub(super) const ASK: &str = "codex-reset:";
pub(super) const RESULT: &str = "codex-reset-result:";

/// Whether to use a reset of this login now although no session asks. Codex gives it back within
/// a second, so Vapor waits until a limit is full, unless the offer ends before that.
pub(crate) fn codex_due(row: &AccountRecord, ends: Option<u64>, now: u64) -> bool {
    row.usage.as_ref().is_some_and(|usage| {
        let in_time = usage.earned_reset_available || ends.is_some_and(|at| at <= now + DAY);
        let week = at_limit::week(usage).filter(|_| in_time);
        week.is_some_and(|week| {
            let sessions = row.active_sessions;
            due(row.provider, week, sessions, ends, now, utc_offset)
        })
    })
}

impl DaemonState {
    /// Only the logins that Codex itself just reported can open a question.
    pub(crate) async fn ask_about_codex_resets(&self, observed: &[(AccountId, u64)]) {
        for (id, revision) in observed {
            let row = {
                let ledger = self.ledger().read().await;
                if ledger.account_revision(id) != Some(*revision) {
                    continue;
                }
                ledger.get_account(id).cloned()
            };
            let question = key(ASK, id);
            let now = Self::now_secs();
            if let Some(row) = row
                && let Some((why, ends, until)) = self.codex_question(&row, now)
            {
                self.ask_once(&question, Some(until), ask(&row, ends, why, now));
            } else {
                settle(self, &question);
            }
        }
    }

    fn codex_question(&self, row: &AccountRecord, now: u64) -> Option<(Stop, Option<u64>, u64)> {
        if row.provider != ProviderKind::Codex
            || !crate::trail::local_enrollment(row, self.host_id())
            || vapor_providers::onboarding::is_retired_managed_codex(row)
            || !matches!(
                vapor_core::lease::provider_readiness(row).as_ref(),
                AccountReadiness::Ready | AccountReadiness::Held { .. }
            )
        {
            return None;
        }
        let reset = at_limit::week(row.usage.as_ref()?)?.resets_at_secs?;
        // A count alone has no credit ID. Only a native reading banks a credit.
        let (ends, true) = self.usage_notes().offer(&row.id, now)? else {
            return None;
        };
        if self.usage_trouble().all().contains_key(&row.id) || !codex_due(row, ends, now) {
            return None;
        }
        let why = self.may_claim(row).err()?;
        let journal = self.state_dir().join("codex-resets.json");
        if automatic_claim_blocked(&journal, &row.id.0, now) {
            return None;
        }
        // An undated credit can outlast this limit. Ask once for this week.
        Some((why, ends, ends.unwrap_or(reset).min(reset)))
    }

    /// Whether the person said yes to the offer that stands now.
    fn approved(&self, row: &AccountRecord) -> bool {
        let last = self.vapor_store().ok();
        let last = last.and_then(|db| db.newest_notification(&key(ASK, &row.id)).ok()?);
        last.is_some_and(|last| {
            let yes = last.life.resolution.and_then(|r| r.action).as_deref() == Some(YES);
            let end = last.content.request.and_then(|r| r.expires);
            let now = self.codex_question(row, Self::now_secs());
            yes && now
                .zip(end)
                .is_some_and(|((_, _, until), end)| same_end(end, Timestamp::from_secs(until)))
        })
    }
}

/// An approval is for the offer the person saw. Check it again before starting Codex, and say
/// when nothing came of it, because the question doesn't come back.
pub(super) fn approve(state: &DaemonState, id: AccountId) {
    let state = state.clone();
    crate::spawn_background(async move {
        let found = {
            let ledger = state.ledger().read().await;
            let row = ledger.get_account(&id).cloned();
            row.zip(ledger.account_revision(&id))
        };
        let Some((row, revision)) = found else { return };
        if state.approved(&row) {
            let bin = crate::probe::resolve_codex_bin();
            let answer = state
                .claim_codex_reset(row.clone(), revision, &bin, ClaimRequester::Person)
                .await;
            if let Ok(answer) = answer {
                crate::events_v2::record_reset_claimed_by_person(&state, &answer);
                if answer.status == ClaimResetStatus::Restored {
                    return;
                }
            }
        }
        let title = format!("Vapor couldn't confirm the free reset of {}", name(&row));
        let body = "Check Codex usage before claiming another reset.".into();
        tell(
            &state,
            &key(RESULT, &id),
            item(Some(&id), title, body, None),
        );
    });
}

/// A second session can still be sending its refusal when Codex confirms a reset.
/// Lease tokens increase even when two sessions start in the same second.
#[derive(Debug, Clone, Copy)]
pub(super) struct CodexReset {
    revision: u64,
    observed: u64,
    at: u64,
    last_lease: Option<vapor_proto::LeaseToken>,
}

impl Notes {
    pub(crate) fn codex_restored(
        &self,
        ledger: &vapor_core::PoolLedger,
        id: &AccountId,
        revision: u64,
        now: u64,
    ) {
        let Some(usage) = ledger.get_account(id).and_then(|row| row.usage.as_ref()) else {
            return;
        };
        let last_lease = ledger
            .leases()
            .filter(|lease| &lease.account_id == id)
            .map(|lease| lease.token)
            .max();
        self.note(id, |seen| {
            seen.codex = Some(CodexReset {
                revision,
                observed: usage.observed_at_secs,
                at: now,
                last_lease,
            })
        });
    }

    pub(crate) fn covers_codex_report(
        &self,
        ledger: &vapor_core::PoolLedger,
        row: &AccountRecord,
        session: Option<&vapor_proto::SessionId>,
        now: u64,
    ) -> bool {
        let Some(reset) = self.seen(&row.id).codex else {
            return false;
        };
        // LimitHit has no observation time. Allow only the brief overlap of
        // the claim and reports already in flight on this same reading.
        now.checked_sub(reset.at).is_some_and(|age| age < 15)
            && ledger.account_revision(&row.id) == Some(reset.revision)
            && row
                .usage
                .as_ref()
                .is_some_and(|u| u.observed_at_secs == reset.observed)
            && !vapor_core::ranking::account_limit(row, now)
            && session.is_none_or(|session| {
                // A replacement lease can start before the old one is released.
                ledger
                    .leases()
                    .filter(|lease| {
                        &lease.session_id == session
                            && lease.account_id == row.id
                            && lease.expires_at_secs > now
                    })
                    .map(|lease| lease.token)
                    .max()
                    .is_some_and(|token| Some(token) <= reset.last_lease)
            })
    }
}
