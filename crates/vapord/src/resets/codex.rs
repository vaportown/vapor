// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A free Codex reset on a held login, or when automatic claims are off.

use super::*;
use vapor_providers::codex_rpc::automatic_claim_blocked;

pub(super) const ASK: &str = "codex-reset:";
pub(super) const RESULT: &str = "codex-reset-result:";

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
        let usage = row.usage.as_ref()?;
        let week = usage.weekly.as_ref()?;
        let reset = week.resets_at_secs?;
        // At a full week, Codex gives back the fraction of the week still ahead.
        if !usage.earned_reset_available
            || self.usage_trouble().all().contains_key(&row.id)
            || !vapor_core::ranking::window_limited(week, usage.observed_at_secs, now)
            || reset <= now.saturating_add(DAY)
            || (reset - now).saturating_mul(3) < week.window_secs
        {
            return None;
        }
        // A count alone has no credit ID. Only a native reading banks a credit.
        let (ends, true) = self.usage_notes().offer(&row.id, now)? else {
            return None;
        };
        let why = self.may_claim(row).err()?;
        let journal = self.state_dir().join("codex-resets.json");
        if automatic_claim_blocked(&journal, &row.id.0, now) {
            return None;
        }
        // An undated credit can outlast this limit. Ask once for this week.
        Some((why, ends, ends.unwrap_or(reset).min(reset)))
    }
}

/// An approval is for the offer the person saw. Check it again before starting Codex.
pub(super) fn approve(state: &DaemonState, id: AccountId) {
    let state = state.clone();
    crate::spawn_background(async move {
        let (row, revision) = {
            let ledger = state.ledger().read().await;
            let Some(row) = ledger.get_account(&id) else {
                return;
            };
            let Some(revision) = ledger.account_revision(&id) else {
                return;
            };
            (row.clone(), revision)
        };
        let Some((_, _, until)) = state.codex_question(&row, DaemonState::now_secs()) else {
            return;
        };
        let Ok(db) = state.vapor_store() else { return };
        let Ok(Some(last)) = db.newest_notification(&key(ASK, &id)) else {
            return;
        };
        if last.life.resolution.and_then(|r| r.action).as_deref() != Some(YES)
            || last.content.request.and_then(|r| r.expires) != Some(Timestamp::from_secs(until))
        {
            return;
        }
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
        let title = format!("Vapor couldn't confirm the free reset of {}", name(&row));
        let body = "Check Codex usage before claiming another reset.".into();
        tell(
            &state,
            &key(RESULT, &id),
            item(Some(&id), title, body, None),
        );
    });
}
