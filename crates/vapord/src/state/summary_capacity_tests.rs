// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use vapor_proto::{SessionActivity, SessionId};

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

async fn acquire(state: &DaemonState, session: &str) -> Lease {
    state
        .acquire_lease(AcquireLeaseRequest {
            session_id: SessionId(session.into()),
            host_id: state.host_id().clone(),
            provider: ProviderKind::Claude,
            tier: vapor_proto::ModelTier::Standard,
            exclude_accounts: vec![],
            allow_model_fallback: false,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 60,
        })
        .await
        .unwrap()
        .unwrap()
}

fn report(state: &DaemonState, lease: &Lease, activity: SessionActivity) {
    state.emit_event(PoolEvent::SessionStatus {
        session_id: lease.session_id.clone(),
        activity,
        attention: None,
        detail: None,
    });
}

async fn adopt(state: &DaemonState, lease: &Lease) {
    state
        .adopt_session(AdoptSessionRequest {
            pid: std::process::id(),
            host_id: Some(state.host_id().clone()),
            session_id: lease.session_id.clone(),
            account_id: lease.account_id.clone(),
            provider: ProviderKind::Claude,
            cwd: "/fixture".into(),
            rex_session: None,
            rex_block: None,
            native_session_id: None,
        })
        .await
        .unwrap();
    report(state, lease, SessionActivity::Idle);
}

async fn fixture(dir: &Path, persist: bool) -> (DaemonState, AccountRecord, Lease) {
    let path = persist.then(|| dir.join("pool.json"));
    let state = DaemonState::new(Default::default(), path, None);
    state.skip_auto_name_for_test();
    let account: AccountRecord = serde_json::from_value(serde_json::json!({
        "id":"claude:fixture","provider":"claude","label":"Fixture","readiness":"ready",
        "config_dir":dir,"active_sessions":0,"active_frontier_sessions":0,
        "supports_images":true,
        "usage":{"observed_at_secs":DaemonState::now_secs(),"groups":[],"earned_reset_available":false}
    })).unwrap();
    state.ledger().write().await.upsert_account(account.clone());
    meter(&state, &account, "initial-payer").await;
    let lease = acquire(&state, "fixture-wrapper").await;
    adopt(&state, &lease).await;
    (state, account, lease)
}

// spec[verify summary.turn.automatic] spec[verify helper.headroom] spec[verify helper.leased]
#[tokio::test]
async fn automatic_summary_can_share_only_a_verified_idle_login() {
    let dir = tempfile::tempdir().unwrap();
    let (state, account, lease) = fixture(dir.path(), false).await;
    let id = &account.id;
    let automatic = |own| state.helper_capacity_binding(id, own, true);
    assert!(automatic(None).await.is_none(), "no live wrapper");
    crate::session_approval::register_test_wrapper(&state, &lease.session_id);
    let idle = automatic(None)
        .await
        .expect("a finished turn can use its idle login");
    assert!(state.mission_capacity_binding(id, None).await.is_none());
    let helper = acquire(&state, "summary").await;
    assert!(automatic(None).await.is_none(), "a second helper must wait");
    assert!(automatic(Some(helper.token)).await.as_ref() == Some(&idle));
    report(&state, &lease, SessionActivity::Working);
    assert!(
        automatic(Some(helper.token)).await.is_none(),
        "another turn began"
    );
    report(&state, &lease, SessionActivity::Idle);
    assert!(automatic(Some(helper.token)).await.is_some());
    state.release_lease(helper.token).await.unwrap();
    meter(&state, &account, "another-payer").await;
    assert!(automatic(None).await.is_none(), "sign-in changed");
    meter(&state, &account, "initial-payer").await;
    assert!(automatic(None).await.is_some());
    state.local_leases().forget(lease.token);
    assert!(automatic(None).await.is_none(), "unverified listener");
}

// spec[verify summary.turn.automatic] spec[verify helper.headroom]
#[tokio::test]
async fn restart_requires_the_same_login_a_fresh_meter_and_a_live_wrapper() {
    let dir = tempfile::tempdir().unwrap();
    let (state, account, lease) = fixture(dir.path(), true).await;
    let path = dir.path().join("pool.json");
    let host = state.host_id().clone();
    crate::session_approval::register_test_wrapper(&state, &lease.session_id);
    assert!(
        state
            .helper_capacity_binding(&account.id, None, true)
            .await
            .is_some()
    );
    state.persist_tasks().await.unwrap();
    assert!(state.renew_lease(lease.token, 120).await.unwrap());
    state.persist().await.unwrap();
    drop(state);
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains("initial-payer")
    );
    let reload = || {
        DaemonState::load_for_host(Default::default(), Some(path.clone()), None, host.clone())
            .unwrap()
    };
    let restored = reload();
    let available = || restored.helper_capacity_binding(&account.id, None, true);
    assert!(available().await.is_none(), "no fresh reading");
    meter(&restored, &account, "initial-payer").await;
    assert!(available().await.is_none(), "no local wrapper heartbeat");
    crate::session_approval::register_test_wrapper(&restored, &lease.session_id);
    assert!(available().await.is_some(), "same login after a restart");
    assert!(restored.trail_lease_binding(lease.token).await.is_none());
    meter(&restored, &account, "different").await;
    assert!(available().await.is_none());
    restored.persist().await.unwrap();
    drop(restored);
    let again = reload();
    crate::session_approval::register_test_wrapper(&again, &lease.session_id);
    meter(&again, &account, "different").await;
    assert!(
        again
            .helper_capacity_binding(&account.id, None, true)
            .await
            .is_none()
    );
    meter(&again, &account, "initial-payer").await;
    assert!(
        again
            .helper_capacity_binding(&account.id, None, true)
            .await
            .is_some()
    );
}

// spec[verify helper.headroom] spec[verify summary.turn.automatic]
#[tokio::test]
async fn the_last_holder_to_go_idle_allows_the_summary_and_changes_the_forecast_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let (state, account, first) = fixture(dir.path(), false).await;
    let capacity = || state.helper_capacity_binding(&account.id, None, true);
    crate::session_approval::register_test_wrapper(&state, &first.session_id);
    let one = capacity().await.unwrap();
    let other = acquire(&state, "second-wrapper").await;
    assert!(capacity().await.is_none());
    adopt(&state, &other).await;
    crate::session_approval::register_test_wrapper(&state, &other.session_id);
    let both = capacity().await.unwrap();
    assert!(both != one);
    report(&state, &first, SessionActivity::Working);
    assert!(capacity().await.is_none());
    report(&state, &first, SessionActivity::Idle);
    state.emit_event(PoolEvent::SessionStatus {
        session_id: other.session_id.clone(),
        activity: SessionActivity::NeedsYou,
        attention: Some(vapor_proto::TaskAttention {
            kind: vapor_proto::AttentionKind::Permission,
            message: "Permission requested".into(),
            since_secs: DaemonState::now_secs(),
        }),
        detail: None,
    });
    assert!(capacity().await.is_none());
    report(&state, &other, SessionActivity::Idle);
    assert!(capacity().await.as_ref() == Some(&both));
    assert!(state.release_lease(other.token).await.unwrap());
    assert!(capacity().await.as_ref() == Some(&one));
    let duplicate = acquire(&state, &first.session_id.0).await;
    assert!(capacity().await.is_none(), "two leases claim one wrapper");
    assert!(state.release_lease(duplicate.token).await.unwrap());
    let mut alias = account.clone();
    alias.id = AccountId("claude:alias".into());
    state.ledger().write().await.upsert_account(alias.clone());
    meter(&state, &alias, "initial-payer").await;
    assert!(
        state
            .helper_capacity_binding(&alias.id, None, true)
            .await
            .is_none(),
        "an idle subscription cannot be shared through another name"
    );
}

// spec[verify helper.headroom]
#[tokio::test]
async fn missing_or_invalid_login_evidence_does_not_make_an_open_lease_available() {
    let dir = tempfile::tempdir().unwrap();
    let (state, account, lease) = fixture(dir.path(), true).await;
    let path = dir.path().join("pool.json");
    state.persist().await.unwrap();
    let snapshot = load_snapshot(&path).unwrap();
    let binding = state.inner.runtime.trail_bindings.read().await[&account.id].clone();
    for replacement in [None, Some("invalid"), Some("{}")] {
        let mut old = snapshot.clone();
        assert!(old.metadata.remove("local_summary_owners").is_some());
        if let Some(value) = replacement {
            old.metadata
                .insert("local_summary_owners".into(), value.into());
        }
        let local = LocalLeases::default();
        local.restore(&old, state.host_id());
        assert!(local.includes(&lease));
        assert!(!local.same_summary_owner(&lease, &binding));
    }
    let foreign = LocalLeases::default();
    foreign.restore(&snapshot, &HostId("other-host".into()));
    assert!(!foreign.same_summary_owner(&lease, &binding));
    let mut moved = snapshot;
    let mut changed = lease;
    changed.session_id = SessionId("replacement".into());
    moved.leases = vec![changed.clone()];
    let local = LocalLeases::default();
    local.restore(&moved, state.host_id());
    assert!(!local.same_summary_owner(&changed, &binding));
}
