// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Resume a synthetic provider reply after each edit. No process, credit, or journal is needed.

use super::*;
use vapor_proto::UsageSnapshot;
use vapor_providers::codex_rpc::{ClaimRequester, CodexClaimOutcome};

async fn fixture(path: Option<PathBuf>) -> (DaemonState, AccountRecord, u64) {
    let state = DaemonState::new(Default::default(), path, None);
    let account: AccountRecord = serde_json::from_value(serde_json::json!({
        "id":"codex:fixture", "provider":"codex", "label":"Fixture", "readiness":"ready",
        "active_sessions":0, "active_frontier_sessions":0, "supports_images":true,
        "usage":{"observed_at_secs":10, "groups":[], "earned_reset_available":true}
    }))
    .unwrap();
    let revision = {
        let mut ledger = state.ledger().write().await;
        ledger.upsert_account(account.clone());
        ledger.account_revision(&account.id).unwrap()
    };
    (state, account, revision)
}

fn confirmed() -> CodexClaimOutcome {
    CodexClaimOutcome {
        status: ClaimResetStatus::Restored,
        reason: None,
        reason_code: None,
        updated_usage: Some(UsageSnapshot {
            observed_at_secs: 30,
            ..Default::default()
        }),
        idempotency_key: Some("fixture".into()),
    }
}

#[tokio::test]
async fn a_late_reset_cannot_restore_a_removed_or_reenrolled_harness() {
    for reenroll in [false, true] {
        let (state, account, revision) = fixture(None).await;
        let mut events = state.subscribe();
        let id = account.id.clone();
        {
            let mut ledger = state.ledger().write().await;
            ledger.remove_account(&id, false).unwrap();
            if reenroll {
                // Even identical bytes describe another enrollment.
                ledger.upsert_account(account.clone());
            }
        }
        let expected = state.ledger().read().await.account_revision(&id);
        let response = state
            .finish_codex_reset(account.clone(), revision, Ok(confirmed()))
            .await
            .unwrap();
        let ledger = state.ledger().read().await;
        assert_eq!(ledger.get_account(&id), reenroll.then_some(&account));
        assert_eq!(ledger.account_revision(&id), expected);
        ledger.verify_invariants().unwrap();
        assert_eq!(response.status, ClaimResetStatus::Unavailable);
        assert!(matches!(
            events.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
    }
}

#[tokio::test]
async fn a_reset_never_uses_the_local_profile_for_a_foreign_enrollment() {
    for pin in [false, true] {
        let (state, mut account, _) = fixture(None).await;
        let other = vapor_proto::HostId(format!("{}-other", state.host_id().0));
        if pin {
            account.pinned_host = Some(other);
        } else {
            account.host_id = Some(other);
        }
        let revision = {
            let mut ledger = state.ledger().write().await;
            ledger.upsert_account(account.clone());
            ledger.account_revision(&account.id).unwrap()
        };
        for requester in [ClaimRequester::Person, ClaimRequester::Unattended] {
            assert!(
                !state
                    .codex_claim_current(&account.id, revision, requester)
                    .await
            );
        }
    }
}

#[tokio::test]
async fn local_enrollment_aliases_accept_a_reset_on_their_own_host() {
    let (state, mut account, _) = fixture(None).await;
    for host in [
        state.host_id().clone(),
        vapor_proto::HostId(local_hostname()),
        vapor_proto::HostId("local".into()),
    ] {
        account.pinned_host = Some(host);
        let revision = {
            let mut ledger = state.ledger().write().await;
            ledger.upsert_account(account.clone());
            ledger.account_revision(&account.id).unwrap()
        };
        assert!(
            state
                .codex_claim_current(&account.id, revision, ClaimRequester::Person)
                .await
        );
    }
}

#[tokio::test]
async fn unattended_claims_require_a_ready_login_under_the_session_limit() {
    let (state, account, _) = fixture(None).await;
    let id = &account.id;
    let mut ledger = state.ledger().write().await;
    ledger.note_account_limit(id, 7_200, 10).unwrap();
    let revision = ledger.account_revision(id).unwrap();
    drop(ledger);
    assert!(
        state
            .codex_claim_current(id, revision, ClaimRequester::Unattended)
            .await
    );

    let mut ledger = state.ledger().write().await;
    ledger
        .observe_account_readiness(
            id,
            AccountReadiness::Limited {
                reason: "Local seat identity unavailable".into(),
                resets_at_secs: None,
            },
        )
        .unwrap();
    let revision = ledger.account_revision(id).unwrap();
    drop(ledger);
    assert!(
        !state
            .codex_claim_current(id, revision, ClaimRequester::Unattended)
            .await
    );
    assert!(
        state
            .codex_claim_current(id, revision, ClaimRequester::Person)
            .await
    );
}

#[tokio::test]
async fn a_stale_probe_cannot_spend_a_credit_or_start_a_cooldown() {
    let (state, mut account, revision) = fixture(None).await;
    account.config_dir = Some("/fixture/other".into());
    state.ledger().write().await.upsert_account(account.clone());
    let id = &account.id;
    let current = state.ledger().read().await.account_revision(id).unwrap();
    for who in [ClaimRequester::Person, ClaimRequester::Unattended] {
        assert!(!state.codex_claim_current(id, revision, who).await);
        assert!(state.codex_claim_current(id, current, who).await);
    }
    assert!(!state.begin_auto_claim(id, revision, 10).await);
    assert!(state.begin_auto_claim(id, current, 10).await);
    assert!(!state.begin_auto_claim(id, current, 10).await);
}

#[tokio::test]
async fn an_edit_during_persistence_cannot_publish_the_previous_reset() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pool.json");
    let (state, mut account, revision) = fixture(Some(path.clone())).await;
    let mut events = state.subscribe();
    let guard = state.inner.persist_lock.lock().await;
    let mut commit =
        std::pin::pin!(state.finish_codex_reset(account.clone(), revision, Ok(confirmed())));
    assert!(futures_util::poll!(&mut commit).is_pending());
    {
        let mut ledger = state.ledger().try_write().unwrap();
        assert_ne!(ledger.account_revision(&account.id), Some(revision));
        account.config_dir = Some("/fixture/other".into());
        ledger.upsert_account(account.clone());
    }
    drop(guard);
    let response = commit.await.unwrap();
    assert_eq!(load_snapshot(&path).unwrap().accounts, [account]);
    assert!(matches!(
        events.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));
    assert_eq!(response.status, ClaimResetStatus::Unavailable);
}

#[tokio::test]
async fn a_repeated_operator_hold_wins_over_a_late_reset() {
    let (state, account, _) = fixture(None).await;
    let hold = AccountReadiness::Held {
        reason: "Maintenance".into(),
    };
    let (held, revision) = {
        let mut ledger = state.ledger().write().await;
        let held = ledger
            .set_account_readiness(&account.id, hold.clone())
            .unwrap();
        let revision = ledger.account_revision(&account.id).unwrap();
        ledger.set_account_readiness(&account.id, hold).unwrap();
        (held, revision)
    };
    state
        .finish_codex_reset(held.clone(), revision, Ok(confirmed()))
        .await
        .unwrap();
    assert_eq!(state.account(&account.id).await, Some(held));
}

#[tokio::test]
async fn a_confirmed_reset_clears_only_the_quota() {
    for limit in [false, true] {
        let (state, account, _) = fixture(None).await;
        let id = &account.id;
        let mut ledger = state.ledger().write().await;
        let expected = if limit {
            ledger.note_account_limit(id, 7_200, 10).unwrap();
            AccountReadiness::Limited {
                reason: "Local seat identity unavailable".into(),
                resets_at_secs: None,
            }
        } else {
            AccountReadiness::Held {
                reason: "Maintenance".into(),
            }
        };
        let row = ledger
            .observe_account_readiness(id, expected.clone())
            .unwrap();
        let revision = ledger.account_revision(id).unwrap();
        drop(ledger);
        let response = state
            .finish_codex_reset(row, revision, Ok(confirmed()))
            .await
            .unwrap();
        assert_eq!(response.status, ClaimResetStatus::Restored);
        let updated = state.account(id).await.unwrap();
        assert_eq!(updated.usage, confirmed().updated_usage);
        assert_eq!(updated.readiness, expected);
    }
}

#[tokio::test]
async fn a_current_reset_survives_a_usage_sample_and_preserves_a_timed_hold() {
    for timed in [false, true] {
        let (state, account, _) = fixture(None).await;
        let id = &account.id;
        let now = DaemonState::now_secs();
        let (captured, revision) = {
            let mut ledger = state.ledger().write().await;
            if timed {
                let hold =
                    vapor_core::ranking::hold_readiness("Maintenance".into(), Some(now + 600));
                ledger.set_account_readiness(id, hold).unwrap();
            }
            let captured = ledger.note_account_limit(id, now + 3600, now).unwrap();
            let revision = ledger.account_revision(id).unwrap();
            let mut sample = captured.usage.clone().unwrap();
            sample.observed_at_secs = 20;
            ledger.update_account_usage(id, sample).unwrap();
            (captured, revision)
        };
        let mut events = state.subscribe();
        let response = state
            .finish_codex_reset(captured, revision, Ok(confirmed()))
            .await
            .unwrap();
        assert_eq!(response.status, ClaimResetStatus::Restored);
        let mut ledger = state.ledger().write().await;
        let current = ledger.get_account(id).unwrap();
        assert_eq!(current.usage, confirmed().updated_usage);
        assert_eq!(vapor_core::ranking::timed_hold(&current.readiness), timed);
        assert_eq!(
            events.try_recv().unwrap(),
            PoolEvent::AccountUpdated(current.clone())
        );
        assert!(
            matches!(events.try_recv(), Ok(PoolEvent::UsageObserved { account_id, usage, .. })
            if account_id == *id && confirmed().updated_usage.as_ref() == Some(&usage))
        );
        assert_ne!(ledger.account_revision(id), Some(revision));
        ledger.expire_limits(now + 601);
        assert_eq!(
            ledger.get_account(id).unwrap().readiness,
            AccountReadiness::Ready
        );
        ledger.verify_invariants().unwrap();
    }
}

/// Replace the enrollment during a synchronous subscriber callback. A held ledger
/// guard would fail try_write immediately.
async fn notices(
    state: &DaemonState,
    row: &AccountRecord,
    revision: u64,
    source: MeterUpdate,
    replace_after: Option<usize>,
) -> Vec<PoolEvent> {
    let mut received = Vec::new();
    state
        .publish_meter(row, revision, source, |event| {
            let mut ledger = state
                .ledger()
                .try_write()
                .expect("subscriber can edit the pool");
            received.push(event);
            if replace_after == Some(received.len()) {
                ledger.upsert_account(row.clone());
            }
        })
        .await;
    received
}

#[tokio::test]
async fn a_stored_probe_cannot_publish_a_withdrawn_offer() {
    let (state, row, revision) = fixture(None).await;
    let id = &row.id;
    let sample = confirmed().updated_usage.unwrap();
    state
        .ledger()
        .write()
        .await
        .update_account_usage(id, sample)
        .unwrap();
    assert!(
        notices(&state, &row, revision, MeterUpdate::Probe, None)
            .await
            .is_empty()
    );
    state
        .ledger()
        .write()
        .await
        .remove_account(id, false)
        .unwrap();
    assert!(
        notices(&state, &row, revision, MeterUpdate::Probe, None)
            .await
            .is_empty()
    );
    state.ledger().write().await.upsert_account(row.clone());
    assert!(
        notices(&state, &row, revision, MeterUpdate::Probe, None)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn a_subscriber_edit_stops_the_rest_of_the_meter_notifications() {
    let (state, row, revision) = fixture(None).await;
    let interrupted = notices(&state, &row, revision, MeterUpdate::Enrollment, Some(1)).await;
    assert!(matches!(
        interrupted.as_slice(),
        [PoolEvent::AccountUpdated(_)]
    ));
    for after in [1, 2] {
        let (state, row, revision) = fixture(None).await;
        let received = notices(&state, &row, revision, MeterUpdate::Probe, Some(after)).await;
        assert_eq!(received.len(), after);
        assert!(matches!(received[0], PoolEvent::AccountUpdated(_)));
        assert!(
            !received
                .iter()
                .any(|event| matches!(event, PoolEvent::ResetEligible { .. }))
        );
    }
}

#[tokio::test]
async fn only_a_fresh_probe_announces_an_offer() {
    let (state, row, revision) = fixture(None).await;
    let probe = notices(&state, &row, revision, MeterUpdate::Probe, None).await;
    assert!(matches!(
        probe.as_slice(),
        [PoolEvent::AccountUpdated(current), PoolEvent::UsageObserved { usage, .. },
         PoolEvent::ResetEligible { account_id, provider: ProviderKind::Codex, .. }]
        if current == &row && Some(usage) == row.usage.as_ref() && account_id == &row.id
    ));
    assert_eq!(
        notices(&state, &row, revision, MeterUpdate::Readiness, None).await,
        probe[..1]
    );
    assert_eq!(
        notices(&state, &row, revision, MeterUpdate::Reset, None).await,
        probe[..2]
    );
}

#[tokio::test]
async fn a_delayed_enrollment_never_announces_a_replaced_or_withdrawn_offer() {
    for replaced in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (state, account, revision) = fixture(Some(dir.path().join("pool.json"))).await;
        let mut events = state.subscribe();
        // Enrollment holds the ledger through the save. Queue it first, then queue
        // the edit before enrollment can read the ledger again to announce the offer.
        let guard = state.ledger().read().await;
        let edit = async {
            drop(guard);
            let mut ledger = state.ledger().write().await;
            assert_ne!(ledger.account_revision(&account.id), Some(revision));
            if replaced {
                // A new enrollment can have the same account id and meter.
                ledger.upsert_account(account.clone());
            } else {
                ledger
                    .update_account_usage(&account.id, confirmed().updated_usage.unwrap())
                    .unwrap();
            }
        };
        let (saved, ()) = tokio::join!(biased; state.upsert_account(account.clone()), edit);
        saved.unwrap();
        assert!(matches!(
            events.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
    }
}

#[tokio::test]
async fn an_enrollment_issues_a_single_offer_without_an_extra_usage_observation() {
    let (state, account, _) = fixture(None).await;
    let mut events = state.subscribe();
    let stored = state.upsert_account(account).await.unwrap();
    assert!(matches!(events.try_recv(), Ok(PoolEvent::AccountUpdated(row)) if row == stored));
    assert!(
        matches!(events.try_recv(), Ok(PoolEvent::ResetEligible { account_id, .. }) if account_id == stored.id)
    );
    assert!(matches!(
        events.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));
}

// A confirmed claim that empties a full week is kept as a claimed reset; a limit a
// session reports names the window that was full.
#[tokio::test]
async fn a_confirmed_claim_and_a_reported_limit_enter_the_quota_history() {
    use vapor_proto::{BasisPoints, QuotaMarkKind, QuotaResetCause, QuotaWindow, QuotaWindowName};
    // Times near the clock: the history drops rows older than 400 days as it writes.
    let now = DaemonState::now_secs();
    let week = |used: u16, observed_at_secs: u64| UsageSnapshot {
        observed_at_secs,
        weekly: Some(QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs: Some(now + 86_400),
            window_secs: 604_800,
        }),
        ..Default::default()
    };
    let (state, account, _) = fixture(None).await;
    let (account, revision) = {
        let mut ledger = state.ledger().write().await;
        let account = ledger
            .update_account_usage(&account.id, week(10_000, now - 60))
            .unwrap();
        (
            account.clone(),
            ledger.account_revision(&account.id).unwrap(),
        )
    };
    state
        .record_limit_reached(&account.id, account.provider)
        .await;
    let mut outcome = confirmed();
    outcome.updated_usage = Some(week(0, now - 30));
    let response = state
        .finish_codex_reset(account.clone(), revision, Ok(outcome))
        .await
        .unwrap();
    assert_eq!(response.status, ClaimResetStatus::Restored);

    let history = state.quota_history(Some(&account.id), 0).unwrap();
    let kinds: Vec<_> = history.marks.iter().map(|m| m.kind).collect();
    // The limit came first; the claim's reset is timed when the claim finished.
    assert_eq!(kinds, [QuotaMarkKind::LimitReached, QuotaMarkKind::Reset]);
    let reset = &history.marks[1];
    assert_eq!(reset.cause, Some(QuotaResetCause::Claimed));
    assert_eq!(reset.window, Some(QuotaWindowName::Weekly));
    assert_eq!(reset.used_before, Some(BasisPoints::FULL));
    assert_eq!(reset.used_after, Some(BasisPoints::ZERO));
    let limit = &history.marks[0];
    assert_eq!(limit.window, Some(QuotaWindowName::Weekly));
    assert_eq!(limit.scheduled_reset_at_secs, Some(now + 86_400));
    assert_eq!(history.summaries.len(), 1);
    assert_eq!(history.summaries[0].claimed_resets, 1);
    assert_eq!(history.summaries[0].limits_reached, 1);
}

// Two sessions stop at one limit, and the second one reports it after the first one's claim
// was confirmed.
#[tokio::test]
async fn a_late_report_of_the_old_limit_doesnt_close_the_new_week() {
    use vapor_proto::{BasisPoints, QuotaWindow};
    let now = DaemonState::now_secs();
    let week = |used: u16, observed_at_secs: u64, resets: u64| UsageSnapshot {
        observed_at_secs,
        weekly: Some(QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs: Some(resets),
            window_secs: 604_800,
        }),
        ..Default::default()
    };
    let (state, account, _) = fixture(None).await;
    let id = &account.id;
    let full = week(10_000, now - 60, now + 86_400);
    state
        .ledger()
        .write()
        .await
        .update_account_usage(id, full)
        .unwrap();
    state.note_login_limit(id).await;
    let (row, revision) = {
        let ledger = state.ledger().read().await;
        let row = ledger.get_account(id).cloned().unwrap();
        (row, ledger.account_revision(id).unwrap())
    };
    let mut outcome = confirmed();
    outcome.updated_usage = Some(week(0, now, now + 604_800));
    let response = state
        .finish_codex_reset(row, revision, Ok(outcome))
        .await
        .unwrap();
    assert_eq!(response.status, ClaimResetStatus::Restored);
    state.note_login_limit(id).await;
    let after = state.account(id).await.unwrap();
    assert_eq!(after.readiness, AccountReadiness::Ready);
}

// Claude's offers become a question for a login that Vapor doesn't use.
#[tokio::test]
async fn a_codex_reset_on_a_login_that_vapor_doesnt_use_is_asked_about() {
    use vapor_proto::{BasisPoints, QuotaWindow};
    let dir = tempfile::tempdir().unwrap();
    let (state, mut account, _) = fixture(Some(dir.path().join("pool.json"))).await;
    let id = account.id.clone();
    let now = DaemonState::now_secs();
    account.usage = Some(UsageSnapshot {
        observed_at_secs: now,
        weekly: Some(QuotaWindow {
            used: BasisPoints::FULL,
            resets_at_secs: Some(now + 3 * 86_400),
            window_secs: 604_800,
        }),
        earned_reset_available: true,
        ..Default::default()
    });
    state.upsert_account(account).await.unwrap();
    let hold = state.hold_account(&id, "travel".into());
    hold.await.unwrap();
    let revision = state.ledger().read().await.account_revision(&id).unwrap();
    let banked = crate::home::usage::Banked {
        ends: vec![None],
        by_vapor: true,
    };
    state.usage_notes().bank(&id, banked);
    state
        .auto_claim_resets(&[(id, revision)], "never-started")
        .await;
    let items = crate::home::needs::read(&state);
    assert_eq!(items.len(), 1, "{items:?}");
}

// A write the history drops as a repeat, such as a reset found again after a restart,
// records no second `harness.limit.reset`.
#[tokio::test]
async fn a_reset_the_history_already_holds_logs_no_event() {
    use vapor_proto::{
        BasisPoints, HarnessQuotaMark, QuotaMarkKind, QuotaResetCause, QuotaWindowName,
    };
    let (state, account, _) = fixture(None).await;
    let now = DaemonState::now_secs();
    let mark = |observed_at_secs| HarnessQuotaMark {
        account_id: account.id.clone(),
        provider: account.provider,
        kind: QuotaMarkKind::Reset,
        window: Some(QuotaWindowName::Weekly),
        group: None,
        observed_at_secs,
        previous_observed_at_secs: Some(now - 120),
        scheduled_reset_at_secs: Some(now + 86_400),
        used_before: Some(BasisPoints::FULL),
        used_after: Some(BasisPoints::ZERO),
        early_by_secs: Some(86_400),
        cause: Some(QuotaResetCause::Observed),
    };
    state.record_quota_marks(&[mark(now - 60)]);
    state.record_quota_marks(&[mark(now - 60)]);
    state.record_quota_marks(&[mark(now)]);
    let db = state.vapor_store().unwrap();
    let logged = db
        .events_after("", 0, 500, &vapor_store::EventFilter::default())
        .unwrap()
        .events
        .iter()
        .filter(|e| e.event_type.as_str() == "harness.limit.reset")
        .count();
    assert_eq!(state.quota_history(None, 0).unwrap().marks.len(), 1);
    assert_eq!(logged, 1);
}
