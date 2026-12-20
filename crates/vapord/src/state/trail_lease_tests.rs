// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A lease's Trail binding names the payer of a wrapped session's calls. Trail
//! records a session's billing windows only while the daemon answers for its lease.

use super::*;
use vapor_proto::SessionId;

async fn meter(state: &DaemonState, account: &AccountRecord, payer: &str) {
    let revision = state
        .ledger()
        .read()
        .await
        .account_revision(&account.id)
        .unwrap();
    let binding = crate::trail::Binding::from_meter(account, payer.into(), revision).unwrap();
    state
        .inner
        .runtime
        .trail_bindings
        .write()
        .await
        .insert(account.id.clone(), binding);
}

async fn acquire(state: &DaemonState) -> Lease {
    state
        .acquire_lease(AcquireLeaseRequest {
            session_id: SessionId("trail-wrapper".into()),
            host_id: state.host_id().clone(),
            provider: ProviderKind::Claude,
            tier: vapor_proto::ModelTier::Standard,
            exclude_accounts: vec![],
            allow_model_fallback: false,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 600,
        })
        .await
        .unwrap()
        .unwrap()
}

async fn account(state: &DaemonState, dir: &Path) -> AccountRecord {
    let account: AccountRecord = serde_json::from_value(serde_json::json!({
        "id":"claude:trail","provider":"claude","label":"Trail","readiness":"ready",
        "config_dir":dir,"active_sessions":0,"active_frontier_sessions":0,
        "supports_images":true,
        "usage":{"observed_at_secs":DaemonState::now_secs(),"groups":[],"earned_reset_available":false}
    }))
    .unwrap();
    state.ledger().write().await.upsert_account(account.clone());
    account
}

/// A lease acquired while its account's meter is between refreshes has no verified
/// payer yet. Once a fresh reading names one, the session's calls are attributable.
#[tokio::test]
async fn a_lease_acquired_between_meter_refreshes_binds_once_the_payer_is_verified() {
    let dir = tempfile::tempdir().unwrap();
    let state = DaemonState::new(Default::default(), None, None);
    let account = account(&state, dir.path()).await;
    let lease = acquire(&state).await;
    assert!(
        state.trail_lease_binding(lease.token).await.is_none(),
        "no reading yet"
    );
    meter(&state, &account, "initial-payer").await;
    let bound = state
        .trail_lease_binding(lease.token)
        .await
        .expect("the first verified payer anchors the lease");
    assert_eq!(bound.account, "initial-payer");
    meter(&state, &account, "another-payer").await;
    assert!(
        state.trail_lease_binding(lease.token).await.is_none(),
        "a different sign-in under the same lease is never attributed"
    );
    meter(&state, &account, "initial-payer").await;
    assert!(state.trail_lease_binding(lease.token).await.is_some());
}

/// Every Vapor update restarts the daemon while wrapped sessions keep their leases.
/// The restored daemon verifies the payer again rather than dropping attribution for
/// the rest of each session.
#[tokio::test]
async fn a_lease_kept_across_a_daemon_restart_binds_again_after_a_fresh_reading() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pool.json");
    let state = DaemonState::new(Default::default(), Some(path.clone()), None);
    let host = state.host_id().clone();
    let account = account(&state, dir.path()).await;
    meter(&state, &account, "initial-payer").await;
    let lease = acquire(&state).await;
    assert!(state.trail_lease_binding(lease.token).await.is_some());
    state.persist().await.unwrap();
    drop(state);
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains("initial-payer"),
        "the payer never reaches the pool file"
    );

    let restored = DaemonState::load_for_host(Default::default(), Some(path), None, host).unwrap();
    assert!(
        restored.trail_lease_binding(lease.token).await.is_none(),
        "no fresh reading"
    );
    meter(&restored, &account, "initial-payer").await;
    let bound = restored
        .trail_lease_binding(lease.token)
        .await
        .expect("a fresh reading verifies the payer again");
    assert_eq!(bound.account, "initial-payer");
    assert_eq!(bound.session_id, lease.session_id);
    meter(&restored, &account, "another-payer").await;
    assert!(restored.trail_lease_binding(lease.token).await.is_none());
}

/// The pool file keeps a hash of each Claude lease's original profile and payer. A
/// restored daemon whose first reading names another sign-in anchors nothing, so the
/// lease binds again once the original payer returns.
#[tokio::test]
async fn a_restored_lease_waits_for_its_original_payer_rather_than_anchoring_another() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pool.json");
    let state = DaemonState::new(Default::default(), Some(path.clone()), None);
    let host = state.host_id().clone();
    let account = account(&state, dir.path()).await;
    meter(&state, &account, "initial-payer").await;
    let lease = acquire(&state).await;
    assert!(state.trail_lease_binding(lease.token).await.is_some());
    state.persist().await.unwrap();
    drop(state);

    let restored = DaemonState::load_for_host(Default::default(), Some(path), None, host).unwrap();
    meter(&restored, &account, "another-payer").await;
    assert!(
        restored.trail_lease_binding(lease.token).await.is_none(),
        "a sign-in that changed while the daemon was down"
    );
    meter(&restored, &account, "initial-payer").await;
    assert!(
        restored.trail_lease_binding(lease.token).await.is_some(),
        "the original payer binds again"
    );
}

/// Released and expired leases never gain an anchor, whatever the meter says later.
#[tokio::test]
async fn a_released_lease_is_never_anchored() {
    let dir = tempfile::tempdir().unwrap();
    let state = DaemonState::new(Default::default(), None, None);
    let account = account(&state, dir.path()).await;
    let lease = acquire(&state).await;
    assert!(state.release_lease(lease.token).await.unwrap());
    meter(&state, &account, "initial-payer").await;
    assert!(state.trail_lease_binding(lease.token).await.is_none());
    assert!(
        !state
            .inner
            .runtime
            .trail_leases
            .read()
            .await
            .contains_key(&lease.token)
    );
}
