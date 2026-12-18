// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Give a recovered local login a chance before a session changes providers.

use super::*;
use vapor_core::lease::provider_readiness;
use vapor_core::ranking::{
    account_limit, can_use_frontier, is_account_eligible, lifts_at, operator_hold,
};
use vapor_providers::onboarding::{is_retired_managed_codex, rechecking_seat};

// Leave time in the wrapper's five-second request for selection and persistence.
const ROTATION_WAIT: Duration = Duration::from_secs(2);

pub(super) type Candidates = BTreeMap<AccountId, u64>;

impl DaemonState {
    // spec[impl session.rotation.at-limit]
    async fn rotation_candidates(&self, req: &AcquireLeaseRequest) -> Candidates {
        let now = Self::now_secs();
        let mut preview = {
            let ledger = self.inner.ledger.read().await;
            if !ledger.leases().any(|lease| {
                lease.session_id == req.session_id
                    && lease.host_id == req.host_id
                    && lease.provider == req.provider
                    && lease.expires_at_secs > now
                    && req.exclude_accounts.contains(&lease.account_id)
                    && self.local_leases().includes(lease)
            }) {
                return Candidates::new();
            }
            ledger.clone()
        };
        // The same provider and tier passes apply regardless of health or
        // plugin preference. Never reserve a fallback in the live pool.
        let policy = &self.inner.policy;
        if preview
            .acquire(req, now, policy)
            .is_none_or(|next| next.provider == req.provider)
        {
            return Candidates::new();
        }
        preview
            .accounts()
            .filter(|row| {
                if row.provider != req.provider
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
                        || (lifts_at(&row.readiness).is_none() && !account_limit(row, now)))
                {
                    return false;
                }
                // Test only the constraints that a fresh meter cannot lift.
                let mut candidate = (*row).clone();
                candidate.readiness = AccountReadiness::Ready;
                candidate.usage = None;
                is_account_eligible(
                    &candidate,
                    &req.host_id,
                    &req.exclude_accounts,
                    req.has_queued_images,
                    now,
                ) && (req.tier != vapor_proto::ModelTier::Frontier
                    || (req.allow_model_fallback && policy.allow_model_fallback)
                    || can_use_frontier(&candidate, policy))
            })
            .filter_map(|row| Some((row.id.clone(), preview.account_revision(&row.id)?)))
            .collect()
    }

    // spec[impl session.rotation.at-limit]
    pub(super) async fn probe_before_cross_provider(&self, req: &AcquireLeaseRequest) {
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
            *guard = Some(ids);
            // The daemon owns the pass. A timeout or disconnect must not
            // drop a partial update, nor keep the wrapper waiting for it.
            let state = self.clone();
            let _ = spawn_background(async move {
                state
                    .probe_locked(
                        &state.effective_home_dir(),
                        &crate::probe::resolve_agy_bin(),
                        &crate::probe::resolve_claude_bin(),
                        &crate::probe::resolve_codex_bin(),
                        guard.as_ref(),
                    )
                    .await
            })
            .await;
        };
        // Failure to refresh leaves the normal lease decision in charge.
        let _ = tokio::time::timeout(ROTATION_WAIT, refresh).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::{ModelTier, SessionId};

    async fn fixture() -> (DaemonState, AcquireLeaseRequest, AccountId) {
        let state = DaemonState::new(Default::default(), None, None)
            .with_plugins(PluginRegistry::from_manifests(Vec::new()));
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
        let row = |id: &str, provider| AccountRecord {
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

    // spec[verify session.rotation.at-limit]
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

    // spec[verify session.rotation.at-limit]
    #[tokio::test(start_paused = true)]
    async fn a_busy_probe_cannot_block_fallback_or_delay_a_remote_caller() {
        for local in [false, true] {
            let (state, req, _) = fixture().await;
            let _busy = state.inner.probe_lock.lock().await;
            let start = tokio::time::Instant::now();
            let next = state.acquire_from(req, local).await.unwrap().unwrap();
            assert_eq!(next.provider, ProviderKind::Claude);
            assert_eq!(start.elapsed() >= ROTATION_WAIT, local);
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
            .probe_locked(home.path(), bin, bin, bin, Some(&selected))
            .await
            .unwrap();
        assert!(!home.path().join("probed").exists());

        let current = state.rotation_candidates(&req).await;
        state
            .probe_locked(home.path(), bin, bin, bin, Some(&current))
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
                bin,
                bin,
                bin,
                Some(&state.rotation_candidates(&req).await),
            )
            .await
            .unwrap();
        let peer = state.account(&id).await.unwrap();
        assert!(peer.usage.is_none());
        assert!(matches!(peer.readiness, AccountReadiness::Limited { .. }));
    }
}
