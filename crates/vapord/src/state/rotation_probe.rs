// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Give a recovered local login a chance before a session changes providers, and read a login
//! that nobody has read yet before a session goes there.

use super::*;
use vapor_core::lease::provider_readiness;
use vapor_core::ranking::{account_limit, lifts_at, operator_hold};
use vapor_providers::onboarding::{is_retired_managed_codex, rechecking_seat};

// Leave two seconds of the wrapper's five-second request for saving the pool,
// even on the longer path.
const ROTATION_WAIT: Duration = Duration::from_secs(2);
const SEAT_CHECK_GRACE: Duration = Duration::from_secs(1);

pub(super) type Candidates = BTreeMap<AccountId, u64>;

/// Whether a first reading would be about this login. One without a folder of its own shares the
/// client's, and that can be anybody's.
fn unread(row: &AccountRecord) -> bool {
    vapor_core::ranking::unread(row) && row.config_dir.is_some()
}

impl DaemonState {
    async fn rotation_candidates(&self, req: &AcquireLeaseRequest) -> Candidates {
        let now = Self::now_secs();
        let (moves, mut preview) = {
            let ledger = self.inner.ledger.read().await;
            let moves = ledger.leases().any(|lease| {
                lease.session_id == req.session_id
                    && lease.host_id == req.host_id
                    && lease.provider == req.provider
                    && lease.expires_at_secs > now
                    && req.exclude_accounts.contains(&lease.account_id)
                    && self.local_leases().includes(lease)
            });
            (moves, ledger.clone())
        };
        // Ask a copy. The live pool must not lease the fallback.
        let slot = vapor_providers::antigravity::slot_admission(&preview, req, true, || {
            Some(self.host_id().clone())
        });
        let reserve = crate::home::usage::reserve(self, preview.accounts(), now);
        let next = preview.acquire_with_selection(
            req,
            now,
            &self.inner.policy,
            vapor_core::lease::LeaseSelection {
                slot: &slot,
                reserve: reserve.as_deref(),
            },
        );
        let Some(next) = next else {
            return Candidates::new();
        };
        // A start asks only about a login that nobody has read yet.
        let leaves = moves && next.provider != req.provider;
        if !leaves && !preview.get_account(&next.account_id).is_some_and(unread) {
            return Candidates::new();
        }
        preview
            .accounts()
            .filter(|row| {
                let asked = if leaves {
                    row.provider == req.provider || unread(row)
                } else {
                    row.provider == next.provider && unread(row)
                };
                if !asked
                    || operator_hold(&row.readiness)
                    || is_retired_managed_codex(row)
                    || !crate::trail::local_enrollment(row, self.host_id())
                {
                    return false;
                }
                let underlying = provider_readiness(row);
                let rechecking =
                    row.provider == ProviderKind::Codex && rechecking_seat(&underlying);
                if !rechecking
                    && (*underlying != AccountReadiness::Ready
                        || (!unread(row)
                            && lifts_at(&row.readiness).is_none()
                            && !account_limit(row, now)))
                {
                    return false;
                }
                // Test only the constraints that a fresh meter cannot lift.
                let mut candidate = (*row).clone();
                candidate.readiness = AccountReadiness::Ready;
                candidate.usage = None;
                slot.eligible(&candidate, req, now)
            })
            .filter_map(|row| Some((row.id.clone(), preview.account_revision(&row.id)?)))
            .collect()
    }

    pub(super) async fn probe_before_lease(&self, req: &AcquireLeaseRequest) {
        let refresh = async {
            let mut ids = self.rotation_candidates(req).await;
            if ids.is_empty() {
                return;
            }
            let lock = Arc::clone(&self.inner.probe_lock);
            let mut guard = match lock.clone().try_lock_owned() {
                Ok(guard) => guard,
                Err(_) => {
                    let guard = lock.lock_owned().await;
                    // Join a full pass, or read only what another rotation missed.
                    let Some(covered) = guard.as_ref() else {
                        return;
                    };
                    if ids.iter().all(|(id, rev)| covered.get(id) == Some(rev)) {
                        return;
                    }
                    // Selection or enrollment may have changed while we waited.
                    ids = self.rotation_candidates(req).await;
                    ids.retain(|id, rev| covered.get(id) != Some(rev));
                    if ids.is_empty() {
                        return;
                    }
                    guard
                }
            };
            // The daemon owns the pass. A timeout or disconnect must not
            // drop a partial update, nor keep the wrapper waiting for it.
            let state = self.clone();
            let _ = spawn_background(async move {
                let selected = guard.insert(ids);
                state
                    .probe_locked(
                        &state.effective_home_dir(),
                        &crate::probe::Programs::installed(),
                        readings::Request::Rotation(selected),
                    )
                    .await
            })
            .await;
        };
        let deadline = tokio::time::Instant::now() + ROTATION_WAIT;
        if tokio::time::timeout_at(deadline, refresh).await.is_err()
            && req.provider == ProviderKind::Codex
        {
            // A fresh meter can restore capacity while the daemon is comparing
            // the login with the limited seat. Join that pass without starting
            // another one. Only the ledger can return the login to routing.
            let _ = tokio::time::timeout_at(
                deadline + SEAT_CHECK_GRACE,
                self.wait_for_seat_comparison(req),
            )
            .await;
        }
    }

    async fn wait_for_seat_comparison(&self, req: &AcquireLeaseRequest) {
        let candidates = self.rotation_candidates(req).await;
        let checking = {
            let ledger = self.inner.ledger.read().await;
            candidates.iter().any(|(id, rev)| {
                ledger.account_revision(id) == Some(*rev)
                    && ledger
                        .get_account(id)
                        .is_some_and(|row| rechecking_seat(&row.readiness))
            })
        };
        if checking {
            drop(self.inner.probe_lock.lock().await);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::{ModelTier, SessionId};

    fn row(id: &str, provider: ProviderKind) -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId(id.into()),
            label: id.into(),
            provider,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    }

    async fn fixture() -> (DaemonState, AcquireLeaseRequest, AccountId) {
        let state = DaemonState::new(Default::default(), None, None);
        let mut req = AcquireLeaseRequest {
            session_id: SessionId("test".into()),
            host_id: state.host_id().clone(),
            provider: ProviderKind::Codex,
            tier: ModelTier::Standard,
            exclude_accounts: vec![],
            allow_model_fallback: true,
            allow_cross_provider: true,
            has_queued_images: false,
            ttl_secs: 300,
        };
        let now = DaemonState::now_secs();
        let mut ledger = state.ledger().write().await;
        ledger.upsert_account(row("codex:source", req.provider));
        let original = ledger.acquire(&req, now, &state.inner.policy).unwrap();
        state.local_leases().acquired(&ledger, &original, true);
        req.exclude_accounts.push(original.account_id);
        let peer = row("codex:peer", req.provider);
        let id = peer.id.clone();
        ledger.upsert_account(peer);
        ledger.note_account_limit(&id, now + 600, now).unwrap();
        ledger.upsert_account(row("claude:other", ProviderKind::Claude));
        drop(ledger);
        (state, req, id)
    }

    #[tokio::test]
    async fn a_legacy_alias_cannot_reopen_an_exclusive_login() {
        use vapor_core::ranking::hold_readiness;
        use vapor_proto::{EXCLUSIVE_SLOT_FACET, ProviderKind::Antigravity};

        let (state, mut fallback, peer) = fixture().await;
        fallback
            .exclude_accounts
            .push(AccountId("claude:other".into()));
        let direct = AcquireLeaseRequest {
            provider: Antigravity,
            session_id: SessionId("direct".into()),
            exclude_accounts: vec![],
            allow_cross_provider: false,
            ..fallback.clone()
        };
        let legacy = row("antigravity:local", Antigravity);
        // A foreign enrollment can have an origin without a pin. It must
        // neither own this slot nor be a way to launch it.
        let mut remote = row("antigravity:remote", Antigravity);
        remote.host_id = Some(vapor_proto::HostId("test-other-host".into()));
        {
            let mut ledger = state.ledger().write().await;
            ledger.upsert_account(remote.clone());
            ledger.upsert_account(legacy.clone());
        }
        // A nonlocal listener can place work on the explicit foreign host.
        let away = AcquireLeaseRequest {
            host_id: remote.host_id.clone().unwrap(),
            ..direct.clone()
        };
        let other = state
            .acquire_from(away.clone(), false, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(other.account_id, remote.id);
        state.release_lease(other.token).await.unwrap();
        let first = state.acquire_lease(direct.clone()).await.unwrap().unwrap();
        assert_eq!(first.account_id, legacy.id);
        state.release_lease(first.token).await.unwrap();

        let mut owner = row("antigravity:work", Antigravity);
        state.ledger().write().await.upsert_account(owner.clone());
        // Two legacy names alone do not establish a unique owner.
        assert!(state.acquire_lease(direct.clone()).await.unwrap().is_none());
        for (slot, readiness) in [
            ("active", hold_readiness("pause".into(), Some(u64::MAX))),
            ("active", hold_readiness("pause".into(), None)),
            ("switching", AccountReadiness::Ready),
            ("parked", AccountReadiness::Ready),
            ("invalid", AccountReadiness::Ready),
        ] {
            owner.facets.insert(
                EXCLUSIVE_SLOT_FACET.into(),
                serde_json::json!({"state": slot}),
            );
            owner.readiness = readiness;
            state.ledger().write().await.upsert_account(owner.clone());
            assert!(state.acquire_lease(direct.clone()).await.unwrap().is_none());
            assert!(state.acquire_lease(away.clone()).await.unwrap().is_none());
            assert!(state.rotation_candidates(&fallback).await.is_empty());
            assert!(
                state
                    .acquire_from(fallback.clone(), false, false)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        owner.readiness = AccountReadiness::Ready;
        owner.facets.insert(
            EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({"state": "active"}),
        );
        state.ledger().write().await.upsert_account(owner.clone());
        assert!(
            state
                .rotation_candidates(&fallback)
                .await
                .contains_key(&peer)
        );
        fallback.exclude_accounts.push(owner.id.clone());
        assert!(
            state
                .acquire_from(fallback, false, false)
                .await
                .unwrap()
                .is_none()
        );
        let lease = state.acquire_lease(direct).await.unwrap().unwrap();
        assert_eq!(lease.account_id, owner.id);
        state.ledger().read().await.verify_invariants().unwrap();
    }

    #[tokio::test]
    async fn slot_placement_keeps_the_wrappers_host_and_other_providers_pins() {
        use vapor_proto::{EXCLUSIVE_SLOT_FACET, HostId, ProviderKind::Antigravity};

        let (state, mut req, _) = fixture().await;
        let state = state.with_host_id(HostId("test-installation".into()));
        req.provider = Antigravity;
        req.host_id = HostId("local".into());
        req.allow_cross_provider = false;
        let mut owner = row("antigravity:work", Antigravity);
        owner.pinned_host = Some(state.host_id().clone());
        owner.facets.insert(
            EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({"state":"active"}),
        );
        let mut other = row("claude:other", ProviderKind::Claude);
        other.pinned_host = owner.pinned_host.clone();
        {
            let mut ledger = state.ledger().write().await;
            ledger.upsert_account(owner.clone());
            ledger.upsert_account(row("antigravity:legacy", Antigravity));
            ledger.upsert_account(other);
        }
        // A remote request cannot turn the literal "local" into an alias
        // for this installation's pin.
        assert!(
            state
                .acquire_from(req.clone(), false, false)
                .await
                .unwrap()
                .is_none()
        );
        let lease = state.acquire_lease(req.clone()).await.unwrap().unwrap();
        assert_eq!(lease.account_id, owner.id);
        assert_eq!(lease.host_id, req.host_id);
        state.release_lease(lease.token).await.unwrap();
        req.provider = ProviderKind::Claude;
        assert!(state.acquire_lease(req.clone()).await.unwrap().is_none());
        req.allow_cross_provider = true;
        let lease = state.acquire_lease(req.clone()).await.unwrap().unwrap();
        assert_eq!(lease.account_id, owner.id);
        assert_eq!(lease.host_id, req.host_id);
        assert_eq!(
            state
                .ledger()
                .read()
                .await
                .get_account(&owner.id)
                .unwrap()
                .pinned_host,
            owner.pinned_host
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_replacement_joins_the_running_probe_without_reserving_a_fallback() {
        for scoped in [false, true] {
            let (state, request, peer) = fixture().await;
            let mut probe = state.inner.probe_lock.lock().await;
            if scoped {
                *probe = Some(state.rotation_candidates(&request).await);
            }
            let mut acquire = std::pin::pin!(state.acquire_lease(request));
            assert!(futures_util::poll!(&mut acquire).is_pending());
            {
                let mut ledger = state.ledger().try_write().expect("probe left ledger free");
                assert_eq!(ledger.leases().count(), 1);
                ledger.confirm_account_quota_reset(&peer).unwrap();
            }
            drop(probe);
            let next = acquire.await.unwrap().unwrap();
            assert_eq!(next.account_id, peer);
            assert_eq!(next.token, LeaseToken(2));
            state.ledger().read().await.verify_invariants().unwrap();
        }
    }

    async fn restored_meter(state: &DaemonState, req: &AcquireLeaseRequest, id: &AccountId) {
        let now = DaemonState::now_secs();
        let mut ledger = state.ledger().write().await;
        ledger
            .note_account_limit(&req.exclude_accounts[0], now + 600, now)
            .unwrap();
        ledger.confirm_account_quota_reset(id).unwrap();
        assert!(vapor_providers::onboarding::defer_early_recovery(
            &mut ledger,
            id,
            Some(now + 600),
            now
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn a_recovered_login_can_finish_its_seat_check_before_the_switch() {
        let (state, req, id) = fixture().await;
        let probe = state.inner.probe_lock.lock().await;
        let mut wait = std::pin::pin!(state.probe_before_lease(&req));
        assert!(futures_util::poll!(&mut wait).is_pending());
        tokio::time::advance(Duration::from_millis(300)).await;
        restored_meter(&state, &req, &id).await;
        tokio::time::advance(Duration::from_millis(1800)).await;
        assert!(
            futures_util::poll!(&mut wait).is_pending(),
            "the lease decision raced ahead of the seat comparison"
        );
        {
            let mut ledger = state.ledger().try_write().unwrap();
            assert_eq!(ledger.leases().count(), 1);
            ledger
                .observe_account_readiness(&id, AccountReadiness::Ready)
                .unwrap();
        }
        drop(probe);
        wait.await;
        let next = state.acquire_lease(req.clone()).await.unwrap().unwrap();
        assert_eq!(next.account_id, id);
        assert_eq!(next.token, LeaseToken(2));
        state.ledger().read().await.verify_invariants().unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn only_an_eligible_seat_check_gets_extra_time_and_timeout_cannot_approve_it() {
        for held in [false, true] {
            let (state, req, id) = fixture().await;
            let _busy = state.inner.probe_lock.lock().await;
            let mut wait = std::pin::pin!(state.probe_before_lease(&req));
            assert!(futures_util::poll!(&mut wait).is_pending());
            restored_meter(&state, &req, &id).await;
            if held {
                state
                    .ledger()
                    .write()
                    .await
                    .set_account_readiness(
                        &id,
                        vapor_core::ranking::hold_readiness(
                            "manual".into(),
                            Some(DaemonState::now_secs() + 600),
                        ),
                    )
                    .unwrap();
            }
            tokio::time::advance(Duration::from_millis(2100)).await;
            if !held {
                assert!(futures_util::poll!(&mut wait).is_pending());
                tokio::time::advance(Duration::from_millis(910)).await;
            }
            assert!(futures_util::poll!(&mut wait).is_ready());
            let mut ledger = state.ledger().write().await;
            let next = ledger
                .acquire(&req, DaemonState::now_secs(), &state.inner.policy)
                .unwrap();
            assert_eq!(next.provider, ProviderKind::Claude);
            assert_eq!(next.token, LeaseToken(2));
            ledger.verify_invariants().unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_busy_probe_cannot_block_fallback_or_delay_a_remote_caller() {
        for local in [false, true] {
            let (state, req, _) = fixture().await;
            let _busy = state.inner.probe_lock.lock().await;
            let start = tokio::time::Instant::now();
            let next = state
                .acquire_from(req, local, false)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(next.provider, ProviderKind::Claude);
            assert_eq!(start.elapsed() >= ROTATION_WAIT, local);
            assert!(start.elapsed() < ROTATION_WAIT + SEAT_CHECK_GRACE);
            state.ledger().read().await.verify_invariants().unwrap();
        }
    }

    #[tokio::test]
    async fn only_a_routable_local_alternative_can_delay_a_switch() {
        let (state, req, id) = fixture().await;
        assert_eq!(
            state
                .rotation_candidates(&req)
                .await
                .into_keys()
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([id.clone()])
        );
        let mut other_session = req.clone();
        other_session.session_id.0.push('2');
        let mut other_host = req.clone();
        other_host.host_id.0.push('2');
        let mut excluded = req.clone();
        excluded.exclude_accounts.push(id.clone());
        let mut no_fallback = req.clone();
        no_fallback
            .exclude_accounts
            .push(AccountId("claude:other".into()));
        for other in [other_session, other_host, excluded, no_fallback] {
            assert!(state.rotation_candidates(&other).await.is_empty());
        }
        let row = state
            .ledger()
            .read()
            .await
            .get_account(&id)
            .unwrap()
            .clone();
        let mut images = req.clone();
        images.has_queued_images = true;
        let mut peer = row.clone();
        peer.supports_images = false;
        state.ledger().write().await.upsert_account(peer);
        assert!(state.rotation_candidates(&images).await.is_empty());
        let mut remote = row.clone();
        remote.host_id = Some(HostId("other".into()));
        state.ledger().write().await.upsert_account(remote);
        assert!(state.rotation_candidates(&req).await.is_empty());
        let mut pinned = row.clone();
        pinned.pinned_host = Some(HostId("other".into()));
        state.ledger().write().await.upsert_account(pinned);
        assert!(state.rotation_candidates(&req).await.is_empty());
        state.ledger().write().await.upsert_account(row);
        for readiness in [
            AccountReadiness::SignedOut,
            vapor_core::ranking::hold_readiness("manual".into(), None),
            vapor_core::ranking::hold_readiness(
                "manual".into(),
                Some(DaemonState::now_secs() + 60),
            ),
            AccountReadiness::Ready,
        ] {
            state
                .ledger()
                .write()
                .await
                .set_account_readiness(&id, readiness)
                .unwrap();
            assert!(state.rotation_candidates(&req).await.is_empty());
        }
    }

    // [limit.switch] Nobody knows yet what a login has left that has just been added.
    #[tokio::test]
    async fn a_login_that_nobody_has_read_is_read_before_a_session_goes_there() {
        let (state, req, peer) = fixture().await;
        let mut new = state.account(&peer).await.unwrap();
        new.readiness = AccountReadiness::Ready;
        new.config_dir = Some("/fixture/new".into());
        let mut from_claude = req.clone();
        from_claude.provider = ProviderKind::Claude;
        from_claude.exclude_accounts = vec![AccountId("claude:other".into())];
        from_claude.session_id = SessionId("other".into());
        let now = DaemonState::now_secs();
        {
            let mut ledger = state.ledger().write().await;
            ledger.upsert_account(new.clone());
            ledger.confirm_account_quota_reset(&peer);
            let mut first = from_claude.clone();
            first.exclude_accounts.clear();
            first.allow_cross_provider = false;
            let lease = ledger.acquire(&first, now, &state.inner.policy).unwrap();
            state.local_leases().acquired(&ledger, &lease, true);
        }
        let own = AccountId("codex:source".into());
        let mut stays = req.clone();
        stays.allow_cross_provider = false;
        from_claude.exclude_accounts.push(own);
        let mut starts = stays.clone();
        starts.session_id = SessionId("new".into());
        for request in [&stays, &from_claude, &starts] {
            let asked = state.rotation_candidates(request).await;
            assert!(asked.into_keys().eq([peer.clone()]));
        }
        new.usage = Some(vapor_proto::UsageSnapshot {
            observed_at_secs: now,
            ..Default::default()
        });
        state.ledger().write().await.upsert_account(new);
        for request in [&stays, &from_claude, &starts] {
            assert!(state.rotation_candidates(request).await.is_empty());
        }
    }

    #[tokio::test]
    async fn a_remote_original_cannot_request_a_local_probe_by_reusing_its_host_name() {
        let (state, req, _) = fixture().await;
        state.local_leases().forget(LeaseToken(1));
        assert!(state.rotation_candidates(&req).await.is_empty());
    }

    #[tokio::test]
    async fn a_replacement_profile_does_not_inherit_a_pending_probe() {
        let (state, req, id) = fixture().await;
        let home = tempfile::tempdir().unwrap();
        let mock = home.path().join("mock-codex");
        vapor_test_support::write_executable(
            &mock,
            "#!/bin/sh\n: > \"$CODEX_HOME/probed\"\nexit 1\n",
            0o700,
        );
        let bin = mock.to_str().unwrap();
        let _guard = state.inner.probe_lock.lock().await;
        let selected = state.rotation_candidates(&req).await;
        assert!(!selected.is_empty());
        let mut replacement = state.account(&id).await.unwrap();
        replacement.config_dir = Some(home.path().to_str().unwrap().to_owned());
        state.ledger().write().await.upsert_account(replacement);
        state
            .probe_locked(
                home.path(),
                &crate::probe::programs(bin, bin, bin),
                readings::Request::Rotation(&selected),
            )
            .await
            .unwrap();
        assert!(!home.path().join("probed").exists());

        let current = state.rotation_candidates(&req).await;
        state
            .probe_locked(
                home.path(),
                &crate::probe::programs(bin, bin, bin),
                readings::Request::Rotation(&current),
            )
            .await
            .unwrap();
        assert!(home.path().join("probed").exists());
    }

    #[tokio::test]
    async fn failed_native_probe_cannot_route_using_a_cached_refill() {
        let (state, req, id) = fixture().await;
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join(".config/vapor");
        std::fs::create_dir_all(&config).unwrap();
        let now = DaemonState::now_secs();
        let cache = serde_json::json!({
            "checkedAt": now * 1000,
            "providers": { "codex": { "accounts": [{
                "id": id.0, "label": id.0, "usedPercent": 1.0,
                "resetAt": now + 3600, "windowSeconds": 18000
            }]}}
        });
        std::fs::write(config.join("usage.json"), cache.to_string()).unwrap();
        let missing = home.path().join("missing");
        let bin = missing.to_str().unwrap();
        let accounts = state.snapshot().await.accounts;
        let cached =
            crate::probe::probe_local_usage_with_bins(&accounts, home.path(), now, bin, bin, bin)
                .await;
        assert!(cached.iter().any(|a| a.id == id && a.usage.is_some()));
        let _guard = state.inner.probe_lock.lock().await;
        state
            .probe_locked(
                home.path(),
                &crate::probe::programs(bin, bin, bin),
                readings::Request::Rotation(&state.rotation_candidates(&req).await),
            )
            .await
            .unwrap();
        let peer = state.account(&id).await.unwrap();
        assert!(peer.usage.is_none());
        assert!(matches!(peer.readiness, AccountReadiness::Limited { .. }));
    }
}
