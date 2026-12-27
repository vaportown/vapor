// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Synthetic Codex replies and a full pass with a disposable app server.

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
async fn a_late_reset_cannot_restore_a_removed_harness_or_reach_the_next_one() {
    let (_, account, _) = fixture(None).await;
    let signed_in = |email: &str| {
        let mut row = account.clone();
        let login = serde_json::json!({ "email": email });
        row.facets.insert(vapor_proto::NATIVE_LOGIN.into(), login);
        row
    };
    let account = signed_in("ana@example.com");
    let folder = AccountRecord {
        config_dir: Some("/fixture/other".into()),
        ..account.clone()
    };
    for next in [None, Some(folder), Some(signed_in("ben@example.com"))] {
        let (state, _, _) = fixture(None).await;
        let mut events = state.subscribe();
        let id = account.id.clone();
        {
            let mut ledger = state.ledger().write().await;
            ledger.remove_account(&id, false).unwrap();
            if let Some(next) = &next {
                ledger.upsert_account(next.clone());
            }
        }
        let expected = state.ledger().read().await.account_revision(&id);
        let response = state
            .finish_codex_reset(account.clone(), Ok(confirmed()))
            .await
            .unwrap();
        let ledger = state.ledger().read().await;
        assert_eq!(ledger.get_account(&id), next.as_ref());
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
    let mut commit = std::pin::pin!(state.finish_codex_reset(account.clone(), Ok(confirmed())));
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

/// What can happen to a login while Codex answers a claim for it.
type Meanwhile = fn(&mut PoolLedger, &AccountId, u64);

const MEANWHILE: [(&str, Meanwhile); 7] = [
    ("nothing", |_, _, _| {}),
    ("a session notes its limit", |pool, id, now| {
        pool.note_account_limit(id, now + 3_600, now).unwrap();
    }),
    ("the old week is read again", |pool, id, now| {
        let full = week(10_000, now, now + 86_400);
        pool.update_account_usage(id, full).unwrap();
        assert!(pool.sync_meter_readiness(id, now));
    }),
    ("a session starts on it", |pool, _, now| {
        pool.acquire(&codex_lease(), now, &Default::default())
            .unwrap();
    }),
    ("an older limit runs out", |pool, id, now| {
        pool.note_account_limit(id, now - 1, now - 60).unwrap();
        assert_eq!(pool.expire_limits(now).len(), 1);
    }),
    ("it gets another name", |pool, id, _| {
        let mut row = pool.get_account(id).unwrap().clone();
        row.label = "Work".into();
        pool.upsert_account(row);
    }),
    ("its sign-in is checked", |pool, id, _| {
        pool.observe_account_readiness(id, AccountReadiness::Ready)
            .unwrap();
    }),
];

fn week(used: u16, observed_at_secs: u64, resets: u64) -> UsageSnapshot {
    UsageSnapshot {
        observed_at_secs,
        weekly: Some(vapor_proto::QuotaWindow {
            used: vapor_proto::BasisPoints(used),
            resets_at_secs: Some(resets),
            window_secs: 604_800,
        }),
        ..Default::default()
    }
}

// [limit.wait] Codex confirmed the reset, so it is spent. Whatever changed on the login since the
// claim began, it has its new week, the offer is gone, and the session can stay.
#[tokio::test]
async fn a_confirmed_reset_counts_whatever_happened_to_the_login_meanwhile() {
    use vapor_proto::{QuotaMarkKind, QuotaResetCause};
    let now = DaemonState::now_secs();
    let mut old = week(8_000, now - 60, now + 86_400);
    old.earned_reset_available = true;
    let new = week(0, now, now + 604_800);
    for (what, happens) in MEANWHILE {
        let (state, account, _) = fixture(None).await;
        let id = &account.id;
        let (ends, by_vapor) = (vec![None], true);
        let offer = crate::home::usage::Banked { ends, by_vapor };
        state.usage_notes().bank(id, offer);
        let row = {
            let mut pool = state.ledger().write().await;
            let row = pool.update_account_usage(id, old.clone()).unwrap();
            happens(&mut pool, id, now);
            row
        };
        let mut outcome = confirmed();
        outcome.updated_usage = Some(new.clone());
        let answer = state.finish_codex_reset(row, Ok(outcome)).await.unwrap();
        assert_eq!(answer.status, ClaimResetStatus::Restored, "{what}");
        let after = state.account(id).await.unwrap();
        assert_eq!(after.readiness, AccountReadiness::Ready, "{what}");
        assert_eq!(after.usage.as_ref(), Some(&new), "{what}");
        assert!(state.usage_notes().offer(id, now).is_none(), "{what}");
        let marks = state.quota_history(Some(id), 0).unwrap().marks;
        let resets = marks.iter().filter(|m| m.kind == QuotaMarkKind::Reset);
        let causes: Vec<_> = resets.map(|m| m.cause).collect();
        assert_eq!(causes, [Some(QuotaResetCause::Claimed)], "{what}");
    }
}

// The reset is in the pool already when somebody gives the login another name.
#[tokio::test]
async fn a_new_name_while_the_pool_is_saved_takes_no_reset_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pool.json");
    let (state, mut account, _) = fixture(Some(path)).await;
    let guard = state.inner.persist_lock.lock().await;
    let mut commit = std::pin::pin!(state.finish_codex_reset(account.clone(), Ok(confirmed())));
    assert!(futures_util::poll!(&mut commit).is_pending());
    account.label = "Work".into();
    account.usage = confirmed().updated_usage;
    state
        .ledger()
        .try_write()
        .unwrap()
        .upsert_account(account.clone());
    drop(guard);
    let answer = commit.await.unwrap();
    assert_eq!(answer.status, ClaimResetStatus::Restored);
    assert_eq!(state.account(&account.id).await, Some(account));
}

#[tokio::test]
async fn a_late_reset_leaves_a_repeated_hold_in_effect() {
    let (state, account, _) = fixture(None).await;
    let hold = AccountReadiness::Held {
        reason: "Maintenance".into(),
    };
    let mut held = {
        let mut ledger = state.ledger().write().await;
        let held = ledger
            .set_account_readiness(&account.id, hold.clone())
            .unwrap();
        ledger.set_account_readiness(&account.id, hold).unwrap();
        held
    };
    state
        .finish_codex_reset(held.clone(), Ok(confirmed()))
        .await
        .unwrap();
    held.usage = confirmed().updated_usage;
    assert_eq!(state.account(&account.id).await, Some(held));
}

// The person puts the login on hold while Codex answers. The reset counts, the hold stays, and
// nothing is left of the old limit when it ends.
#[tokio::test]
async fn a_hold_that_begins_during_a_claim_stays() {
    let now = DaemonState::now_secs();
    let new = week(0, now, now + 604_800);
    for until in [None, Some(now + 600)] {
        let (state, account, _) = fixture(None).await;
        let id = &account.id;
        let claimed = {
            let mut pool = state.ledger().write().await;
            let full = week(10_000, now - 60, now + 86_400);
            pool.update_account_usage(id, full).unwrap();
            pool.note_account_limit(id, now + 86_400, now).unwrap()
        };
        let hold = state.hold_account_until(id, "travel".into(), until);
        let held = hold.await.unwrap().unwrap().readiness;
        assert!(vapor_core::ranking::operator_hold(&held));
        let mut outcome = confirmed();
        outcome.updated_usage = Some(new.clone());
        let answer = state.finish_codex_reset(claimed, Ok(outcome));
        assert_eq!(answer.await.unwrap().status, ClaimResetStatus::Restored);
        let after = state.account(id).await.unwrap();
        assert_eq!((after.readiness, after.usage.as_ref()), (held, Some(&new)));

        let mut pool = state.ledger().write().await;
        if until.is_some() {
            pool.expire_limits(now + 601);
        } else {
            pool.release_account_hold(id, AccountReadiness::Ready, now);
        }
        let row = pool.get_account(id).unwrap();
        assert_eq!(row.readiness, AccountReadiness::Ready);
    }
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
        drop(ledger);
        let response = state
            .finish_codex_reset(row, Ok(confirmed()))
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
            .finish_codex_reset(captured, Ok(confirmed()))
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

// Two sessions stop at one limit, and the second one reports it after the first one's claim
// was confirmed.
#[tokio::test]
async fn a_late_report_of_the_old_limit_doesnt_close_the_new_week() {
    let now = DaemonState::now_secs();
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
    let row = state.account(id).await.unwrap();
    let mut outcome = confirmed();
    outcome.updated_usage = Some(week(0, now, now + 604_800));
    let response = state.finish_codex_reset(row, Ok(outcome)).await.unwrap();
    assert_eq!(response.status, ClaimResetStatus::Restored);
    state.note_login_limit(id).await;
    let after = state.account(id).await.unwrap();
    assert_eq!(after.readiness, AccountReadiness::Ready);
}

fn codex_lease() -> AcquireLeaseRequest {
    AcquireLeaseRequest {
        session_id: vapor_proto::SessionId("one".into()),
        host_id: HostId("local".into()),
        provider: ProviderKind::Codex,
        tier: vapor_proto::ModelTier::Standard,
        exclude_accounts: vec![],
        allow_model_fallback: false,
        allow_cross_provider: false,
        has_queued_images: false,
        ttl_secs: 60,
    }
}

#[tokio::test]
async fn a_session_can_report_a_new_limit_immediately_after_a_codex_reset() {
    use vapor_proto::{BasisPoints, QuotaMarkKind, QuotaWindow, QuotaWindowName};
    let (state, account, _) = fixture(None).await;
    let id = &account.id;
    let now = DaemonState::now_secs();
    let request = codex_lease();
    let report = || state.note_limit_seen(&request.session_id, id, ProviderKind::Codex, "limit");
    let week = |used| UsageSnapshot {
        observed_at_secs: now,
        weekly: Some(QuotaWindow {
            used,
            resets_at_secs: Some(now + 604_800),
            window_secs: 604_800,
        }),
        ..Default::default()
    };
    {
        let mut ledger = state.ledger().write().await;
        ledger.acquire(&request, now, &Default::default()).unwrap();
        ledger
            .update_account_usage(id, week(BasisPoints::FULL))
            .unwrap();
    }
    report().await.unwrap();
    let limited = state.account(id).await.unwrap();
    let mut outcome = confirmed();
    outcome.updated_usage = Some(week(BasisPoints::ZERO));
    let result = state
        .finish_codex_reset(limited, Ok(outcome))
        .await
        .unwrap();
    assert_eq!(result.status, ClaimResetStatus::Restored);

    let restored = state.account(id).await.unwrap();
    assert_eq!(restored.readiness, AccountReadiness::Ready);
    let history = state.quota_history(Some(id), 0).unwrap();
    report().await.unwrap();
    assert_eq!(state.account(id).await.unwrap(), restored);
    assert_eq!(
        state.quota_history(Some(id), 0).unwrap().marks,
        history.marks
    );

    // A fresh meter can fill in the very same second, on the same lease.
    let mut new = week(BasisPoints::ZERO);
    let end = now + 1_800;
    new.five_hour = Some(QuotaWindow {
        used: BasisPoints::FULL,
        resets_at_secs: Some(end),
        window_secs: 18_000,
    });
    state
        .ledger()
        .write()
        .await
        .update_account_usage(id, new)
        .unwrap();
    report().await.unwrap();
    assert!(matches!(
        state.account(id).await.unwrap().readiness,
        AccountReadiness::Limited { resets_at_secs: Some(at), .. } if at == end
    ));
    let after = state.quota_history(Some(id), 0).unwrap();
    assert_eq!(after.marks.len(), history.marks.len() + 1);
    assert!(
        after
            .marks
            .iter()
            .any(|m| m.kind == QuotaMarkKind::LimitReached
                && m.window == Some(QuotaWindowName::FiveHour))
    );
}

#[tokio::test]
async fn a_codex_reset_only_covers_reports_from_the_old_leases_and_reading() {
    let (state, account, revision) = fixture(None).await;
    let id = &account.id;
    let now = DaemonState::now_secs();
    let request = codex_lease();
    let mut ledger = state.ledger().write().await;
    let reading = |observed_at_secs| UsageSnapshot {
        observed_at_secs,
        weekly: Some(vapor_proto::QuotaWindow {
            used: vapor_proto::BasisPoints::ZERO,
            resets_at_secs: Some(now + 604_800),
            window_secs: 604_800,
        }),
        ..Default::default()
    };
    ledger.update_account_usage(id, reading(now)).unwrap();
    let lease = ledger.acquire(&request, now, &Default::default()).unwrap();
    let notes = state.resets();
    notes.codex_restored(&ledger, id, revision, now);
    let covered = |ledger: &PoolLedger, at| {
        notes.covers_codex_report(
            ledger,
            ledger.get_account(id).unwrap(),
            Some(&request.session_id),
            at,
        )
    };
    assert!(covered(&ledger, now));
    assert!(!covered(&ledger, now + 15));
    let ledger_token = ledger
        .acquire(&request, now, &Default::default())
        .unwrap()
        .token;
    assert!(!covered(&ledger, now));
    ledger.release(lease.token).unwrap();
    assert!(!covered(&ledger, now));
    notes.codex_restored(&ledger, id, revision, now);
    assert!(covered(&ledger, now));
    ledger.update_account_usage(id, reading(now + 1)).unwrap();
    assert!(!covered(&ledger, now + 1));
    notes.codex_restored(&ledger, id, revision, now + 1);
    assert!(covered(&ledger, now + 1));
    let reenrolled = ledger.get_account(id).unwrap().clone();
    ledger.release(ledger_token).unwrap();
    ledger.remove_account(id, false).unwrap();
    ledger.upsert_account(reenrolled);
    let row = ledger.get_account(id).unwrap();
    assert!(!notes.covers_codex_report(&ledger, row, None, now + 1));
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
    let account = state
        .ledger()
        .write()
        .await
        .update_account_usage(&account.id, week(10_000, now - 60))
        .unwrap();
    state
        .record_limit_reached(&account.id, account.provider)
        .await;
    let mut outcome = confirmed();
    outcome.updated_usage = Some(week(0, now - 30));
    let response = state
        .finish_codex_reset(account.clone(), Ok(outcome))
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

// The full probe must offer a banked Codex credit even without Vapor Browser.
#[cfg(unix)]
#[tokio::test]
async fn a_full_probe_asks_about_a_held_codex_login_without_spending_its_credit() {
    use vapor_proto::home::{Given, Reply};
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let (state, mut row, _) = fixture(Some(home.join("pool.json"))).await;
    let state = state.with_home_dir(home.to_owned());
    let profile = home.join(".codex");
    std::fs::create_dir(&profile).unwrap();
    std::fs::write(profile.join("auth.json"), "{}\n").unwrap();
    row.config_dir = Some(profile.to_string_lossy().into_owned());
    let id = row.id.clone();
    state.upsert_account(row).await.unwrap();
    state.hold_account(&id, "travel".into()).await.unwrap();

    let bin = home.join("codex");
    let script = r#"#!/bin/sh
while IFS= read -r line; do
    case "$line" in '{"id":'[0-9]*) ;; *) continue ;; esac
    id=${line#'{"id":'}
    id=${id%%,*}
    case "$line" in
    *'"method":"initialize"'*) result='{}' ;;
    *'"method":"account/read"'*) result='{"account":{"type":"chatgpt","email":"seat@example.test"}}' ;;
    *'"method":"account/rateLimits/read"'*)
        result='{"ordinaryUsageAllowed":false,"rateLimits":{"secondary":{"usedPercent":100,"windowDurationMins":10080,"resetsAt":END}},"rateLimitResetCredits":{"credits":[{"creditId":"free","status":"available","resetType":"codexRateLimits"}]}}' ;;
    *'"method":"account/rateLimitResetCredit/consume"'*) touch "${0%/*}/consumed"; exit 1 ;;
    *) exit 1 ;;
    esac
    printf '{"id":%s,"result":%s}\n' "$id" "$result"
done
"#;
    let end = DaemonState::now_secs() + 3 * 86_400;
    vapor_test_support::write_ready_script(&bin, &script.replace("END", &end.to_string()), 0o755);
    state
        .probe_local_usage_with_home_and_bins(home, "missing", "missing", bin.to_str().unwrap())
        .await
        .unwrap();
    let mut items = crate::home::needs::read(&state);
    assert_eq!(items.len(), 1, "{items:?}");
    let item = items.remove(0);
    assert!(item.text.contains("Codex") && item.text.contains("free reset"));
    let Reply::One { answers } = item.reply else {
        panic!("missing choice")
    };
    assert_eq!(
        answers.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
        ["approve", "dismiss"]
    );
    let revision = state.ledger().read().await.account_revision(&id).unwrap();
    let observed = [(id.clone(), revision)];
    state.auto_claim_resets(&observed, "never-started").await;
    let repeated = crate::home::needs::read(&state);
    assert_eq!(repeated.len(), 1);
    assert_eq!(repeated[0].id, item.id);
    assert_eq!(repeated[0].seen, item.seen);
    crate::home::needs::answer(&state, item.id, item.seen, Given::One("dismiss".into()))
        .await
        .ok()
        .unwrap();
    state.auto_claim_resets(&observed, "never-started").await;
    assert!(crate::home::needs::read(&state).is_empty());
    assert!(matches!(
        state.account(&id).await.unwrap().readiness,
        AccountReadiness::Held { .. }
    ));
    assert!(!home.join("consumed").exists());
    assert!(!home.join("codex-resets.json").exists());
}

#[tokio::test]
async fn with_claims_off_codex_asks_once_and_only_for_a_full_week() {
    use vapor_proto::home::Given;
    use vapor_proto::{BasisPoints, QuotaWindow, settings::Setting};
    let dir = tempfile::tempdir().unwrap();
    let (state, mut row, _) = fixture(Some(dir.path().join("pool.json"))).await;
    let state = state.with_home_dir(dir.path().to_owned());
    crate::settings::set(&state, [(Setting::ClaimResets, false)].into(), false)
        .await
        .unwrap();
    assert!(!state.claims_resets());
    let id = row.id.clone();
    let now = DaemonState::now_secs();
    let full = |secs| QuotaWindow {
        used: BasisPoints::FULL,
        resets_at_secs: Some(now + secs),
        window_secs: secs,
    };
    let banked = crate::home::usage::Banked {
        ends: vec![None],
        by_vapor: true,
    };
    state.usage_notes().bank(&id, banked);
    for (days, failed, count) in [(0, false, 0), (7, true, 0), (7, false, 1), (7, false, 0)] {
        let trouble = if failed {
            [(id.clone(), "Codex did not reply".into())].into()
        } else {
            Default::default()
        };
        state.usage_trouble().note(trouble, None);
        row.usage = Some(UsageSnapshot {
            observed_at_secs: now,
            weekly: (days > 0).then(|| full(days * 86_400)),
            five_hour: Some(full(18_000)),
            earned_reset_available: true,
            ..Default::default()
        });
        state.upsert_account(row.clone()).await.unwrap();
        let revision = state.ledger().read().await.account_revision(&id).unwrap();
        state
            .auto_claim_resets(&[(id.clone(), revision)], "never-started")
            .await;
        let mut items = crate::home::needs::read(&state);
        assert_eq!(items.len(), count);
        if count == 1 {
            let item = items.remove(0);
            assert!(item.text.contains("Codex") && item.text.contains("Automatic claims are off"));
            let dismiss = Given::One("dismiss".into());
            crate::home::needs::answer(&state, item.id, item.seen, dismiss)
                .await
                .ok()
                .unwrap();
        }
    }
    assert!(!dir.path().join("codex-resets.json").exists());
}

/// A week that is full until then, on a login with a free reset.
fn full_week(end: u64) -> UsageSnapshot {
    UsageSnapshot {
        observed_at_secs: DaemonState::now_secs(),
        weekly: Some(vapor_proto::QuotaWindow {
            used: vapor_proto::BasisPoints::FULL,
            resets_at_secs: Some(end),
            window_secs: 604_800,
        }),
        earned_reset_available: true,
        ..Default::default()
    }
}

/// What follows a pass in which Codex names a free reset of this login.
async fn pass(state: &DaemonState, id: &AccountId) -> Vec<vapor_proto::home::Need> {
    let banked = crate::home::usage::Banked {
        ends: vec![None],
        by_vapor: true,
    };
    state.usage_notes().bank(id, banked);
    let revision = state.ledger().read().await.account_revision(id).unwrap();
    state
        .auto_claim_resets(&[(id.clone(), revision)], "never-started")
        .await;
    crate::home::needs::read(state)
}

// Claude's offers become a question for a login that Vapor doesn't use.
#[tokio::test]
async fn a_codex_reset_on_a_login_that_vapor_doesnt_use_is_asked_about() {
    let dir = tempfile::tempdir().unwrap();
    let (state, mut account, _) = fixture(Some(dir.path().join("pool.json"))).await;
    let id = account.id.clone();
    account.usage = Some(full_week(DaemonState::now_secs() + 3 * 86_400));
    state.upsert_account(account).await.unwrap();
    let hold = state.hold_account(&id, "travel".into());
    hold.await.unwrap();
    let items = pass(&state, &id).await;
    assert_eq!(items.len(), 1, "{items:?}");
}

// Some readings of Codex end the same week a second later than others.
#[tokio::test]
async fn an_answer_about_a_codex_reset_holds_for_the_whole_week() {
    let dir = tempfile::tempdir().unwrap();
    let (state, mut row, _) = fixture(Some(dir.path().join("pool.json"))).await;
    let state = state.with_home_dir(dir.path().to_owned());
    let claims_off = [(vapor_proto::settings::Setting::ClaimResets, false)].into();
    crate::settings::set(&state, claims_off, false)
        .await
        .unwrap();
    let (id, end) = (row.id.clone(), DaemonState::now_secs() + 3 * 86_400);
    for (late, asked) in [(0, 1), (1, 0), (0, 0), (86_400, 1)] {
        row.usage = Some(full_week(end + late));
        state.upsert_account(row.clone()).await.unwrap();
        let mut items = pass(&state, &id).await;
        assert_eq!(items.len(), asked, "{late} seconds later");
        if let Some(item) = items.pop() {
            let dismiss = vapor_proto::home::Given::One("dismiss".into());
            let done = crate::home::needs::answer(&state, item.id, item.seen, dismiss).await;
            done.ok().unwrap();
        }
    }
}

// The question stays open while Codex doesn't answer. The claim can't start then.
#[tokio::test(start_paused = true)]
async fn an_approval_that_claims_nothing_is_said() {
    let dir = tempfile::tempdir().unwrap();
    let (state, mut row, _) = fixture(Some(dir.path().join("pool.json"))).await;
    let id = row.id.clone();
    row.usage = Some(full_week(DaemonState::now_secs() + 3 * 86_400));
    state.upsert_account(row).await.unwrap();
    state.hold_account(&id, "travel".into()).await.unwrap();
    let item = pass(&state, &id).await.remove(0);
    let trouble = [(id, "Codex did not reply".into())].into();
    state.usage_trouble().note(trouble, None);
    let claim = vapor_proto::home::Given::One("approve".into());
    let done = crate::home::needs::answer(&state, item.id, item.seen, claim).await;
    done.ok().unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    let items = crate::home::needs::read(&state);
    assert_eq!(items.len(), 1, "{items:?}");
    assert!(items[0].text.contains("couldn't confirm"), "{items:?}");
}

// Codex can fail to start, for example while it updates itself. Nothing was sent then.
#[tokio::test]
async fn an_attempt_that_sent_nothing_doesnt_cost_six_hours() {
    let dir = tempfile::tempdir().unwrap();
    let (state, mut row, _) = fixture(Some(dir.path().join("pool.json"))).await;
    let (id, now) = (row.id.clone(), DaemonState::now_secs());
    row.usage = Some(full_week(now + 3 * 86_400));
    state.upsert_account(row).await.unwrap();
    // A count alone names no reset that Vapor could claim.
    let revision = state.ledger().read().await.account_revision(&id).unwrap();
    state
        .auto_claim_resets(&[(id.clone(), revision)], "never-started")
        .await;
    assert_eq!(state.auto_claim_after(&id), 0);
    pass(&state, &id).await;
    let after = state.auto_claim_after(&id);
    assert!(after > now, "every pass starts Codex again");
    assert!(after <= DaemonState::now_secs() + 900);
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
