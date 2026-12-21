// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::prompt_history::chapter_reads::Reservation;
use crate::session_approval::input::test_prompt;
use vapor_proto::{SessionActivity, SessionId};

async fn complete_reservation<T: Send + 'static>(
    prepare: impl std::future::Future<Output = Result<Reservation<T>, &'static str>>,
) -> Result<T, &'static str> {
    crate::blocking::run(prepare.await?).await.unwrap()
}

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

// spec[verify summary.turn.automatic] spec[verify helper.headroom] spec[verify helper.leased+2]
#[tokio::test]
async fn automatic_summary_can_share_only_a_verified_idle_login() {
    let dir = tempfile::tempdir().unwrap();
    let (state, account, lease) = fixture(dir.path(), false).await;
    let id = &account.id;
    let automatic = |own| state.helper_capacity_binding(id, own, true);
    assert!(automatic(None).await.is_none(), "no live wrapper");
    crate::session_approval::register_test_wrapper(&state, &lease.session_id);
    test_prompt(&state, &lease, 1, true).await;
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
    assert!(
        automatic(Some(helper.token)).await.is_none(),
        "missing prompt"
    );
    test_prompt(&state, &lease, 2, true).await;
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
#[tokio::test(start_paused = true)]
async fn restart_requires_the_same_login_a_fresh_meter_and_a_live_wrapper() {
    let dir = tempfile::tempdir().unwrap();
    let (state, account, lease) = fixture(dir.path(), true).await;
    let path = dir.path().join("pool.json");
    let host = state.host_id().clone();
    crate::session_approval::register_test_wrapper(&state, &lease.session_id);
    test_prompt(&state, &lease, 1, true).await;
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
    // The wrapper began a turn while the host was down. Its Working
    // report was lost. A new approval sync says nothing about the PTY.
    assert!(
        available().await.is_none(),
        "a heartbeat revived stale idle"
    );
    test_prompt(&restored, &lease, 1, false).await;
    assert!(
        available().await.is_none(),
        "the reconnected wrapper is working"
    );
    test_prompt(&restored, &lease, 2, true).await;
    assert!(
        available().await.is_some(),
        "the same wrapper confirms its empty prompt"
    );
    // A fresh reading verifies the lease's payer again, so Trail keeps attributing
    // the wrapped session's calls after the restart.
    assert!(restored.trail_lease_binding(lease.token).await.is_some());
    meter(&restored, &account, "different").await;
    assert!(available().await.is_none());
    assert!(restored.trail_lease_binding(lease.token).await.is_none());
    restored.persist().await.unwrap();
    drop(restored);
    let again = reload();
    crate::session_approval::register_test_wrapper(&again, &lease.session_id);
    test_prompt(&again, &lease, 1, true).await;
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
    test_prompt(&state, &first, 1, true).await;
    let one = capacity().await.unwrap();
    let other = acquire(&state, "second-wrapper").await;
    assert!(capacity().await.is_none());
    adopt(&state, &other).await;
    crate::session_approval::register_test_wrapper(&state, &other.session_id);
    test_prompt(&state, &other, 1, true).await;
    let both = capacity().await.unwrap();
    assert!(both != one);
    report(&state, &first, SessionActivity::Working);
    assert!(capacity().await.is_none());
    report(&state, &first, SessionActivity::Idle);
    test_prompt(&state, &first, 2, true).await;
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
    test_prompt(&state, &other, 2, true).await;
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
    let key = lease_origins::summary_key(lease.token);
    assert!(!state.snapshot().await.metadata.contains_key(&key));
    for replacement in [None, Some("invalid"), Some(&"0".repeat(64))] {
        let mut old = snapshot.clone();
        assert!(old.metadata.remove(&key).is_some());
        if let Some(value) = replacement {
            old.metadata.insert(key.clone(), value.into());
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

// spec[verify summary.turn.automatic] spec[verify helper.headroom]
#[tokio::test(start_paused = true)]
async fn missing_attention_is_not_an_explicit_idle_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let (state, account, lease) = fixture(dir.path(), false).await;
    crate::session_approval::register_test_wrapper(&state, &lease.session_id);
    test_prompt(&state, &lease, 1, true).await;
    assert!(
        state
            .helper_capacity_binding(&account.id, None, true)
            .await
            .is_some()
    );
    report(&state, &lease, SessionActivity::NeedsYou);
    assert!(
        state
            .helper_capacity_binding(&account.id, None, true)
            .await
            .is_none(),
        "the task list hides a missing reason, but the summary cannot assume idle"
    );
}

// spec[verify summary.turn.automatic] spec[verify helper.headroom]
#[tokio::test]
async fn a_turn_starting_during_consent_cannot_reserve_fuel() {
    let dir = tempfile::tempdir().unwrap();
    let (state, account, lease) = fixture(dir.path(), false).await;
    crate::session_approval::register_test_wrapper(&state, &lease.session_id);
    test_prompt(&state, &lease, 1, true).await;
    let helper = acquire(&state, "summary").await;
    let expected = state
        .helper_capacity_binding(&account.id, Some(helper.token), true)
        .await
        .unwrap();
    let mut request = crate::session_approval::test_prompt_request(&state, &lease.session_id);
    let (checking, started) = tokio::sync::oneshot::channel();
    let (complete, done) = tokio::sync::oneshot::channel();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reserve = {
        let calls = calls.clone();
        move |(), _| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    };
    let reservation = complete_reservation(state.prepare_automatic_summary(
        &account.id,
        helper.token,
        expected,
        async {
            checking.send(()).unwrap();
            done.await.unwrap();
            Ok(())
        },
        reserve,
    ));
    let transition = async {
        request.changed().await.unwrap();
        test_prompt(&state, &lease, 2, true).await;
        started.await.unwrap();
        report(&state, &lease, SessionActivity::Working);
        complete.send(()).unwrap();
    };
    let (result, ()) = tokio::join!(reservation, transition);
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "reserved for a busy wrapper"
    );
    assert_eq!(result, Err("capacity"));
}

// spec[verify summary.turn.automatic] spec[verify helper.headroom]
#[tokio::test(start_paused = true)]
async fn a_new_lease_during_the_final_prompt_check_defers_the_reservation() {
    let dir = tempfile::tempdir().unwrap();
    let (state, account, lease) = fixture(dir.path(), false).await;
    crate::session_approval::register_test_wrapper(&state, &lease.session_id);
    test_prompt(&state, &lease, 1, true).await;
    let helper = acquire(&state, "summary").await;
    let expected = state
        .helper_capacity_binding(&account.id, Some(helper.token), true)
        .await
        .unwrap();
    let mut request = crate::session_approval::test_prompt_request(&state, &lease.session_id);
    let reservation = || {
        complete_reservation(state.prepare_automatic_summary(
            &account.id,
            helper.token,
            expected.clone(),
            std::future::ready(Ok(())),
            |(), _| Ok("reserved"),
        ))
    };
    // No poll arrives. Virtual time advances to the confirmation deadline.
    assert_eq!(reservation().await, Err("capacity"));
    request.mark_unchanged();
    let respond = async {
        request.changed().await.unwrap();
        let late = acquire(&state, "late").await;
        test_prompt(&state, &lease, 2, true).await;
        late
    };
    let (rejected, late) = tokio::join!(reservation(), respond);
    assert_eq!(rejected, Err("capacity"));
    state.release_lease(late.token).await.unwrap();
    let respond = async {
        request.changed().await.unwrap();
        test_prompt(&state, &lease, 3, true).await;
    };
    let (admitted, ()) = tokio::join!(reservation(), respond);
    assert_eq!(admitted, Ok("reserved"));
}

// spec[verify summary.turn.automatic] spec[verify helper.headroom]
#[tokio::test(start_paused = true)]
async fn idle_status_can_arrive_before_the_empty_prompt_report() {
    let dir = tempfile::tempdir().unwrap();
    let (state, account, lease) = fixture(dir.path(), false).await;
    crate::session_approval::register_test_wrapper(&state, &lease.session_id);
    test_prompt(&state, &lease, 1, false).await;
    let mut request = crate::session_approval::test_prompt_request(&state, &lease.session_id);
    let capacity = state.helper_capacity_binding(&account.id, None, true);
    tokio::pin!(capacity);
    tokio::select! {
        biased;
        _ = &mut capacity => panic!("reported capacity failure before the prompt arrived"),
        result = request.changed() => result.unwrap(),
    }
    test_prompt(&state, &lease, 2, false).await;
    test_prompt(&state, &lease, 3, true).await;
    assert!(
        capacity.await.is_some(),
        "the same attempt can forecast headroom"
    );
}

// spec[verify summary.turn.automatic] spec[verify helper.headroom]
#[tokio::test(start_paused = true)]
async fn a_prompt_in_flight_between_approval_polls_can_complete_the_forecast() {
    let dir = tempfile::tempdir().unwrap();
    let (state, account, lease) = fixture(dir.path(), false).await;
    crate::session_approval::register_test_wrapper(&state, &lease.session_id);
    test_prompt(&state, &lease, 1, false).await;
    // The wrapper has left the approval wait to submit its input report.
    // Start the forecast before that report reaches the host.
    let (capacity, ()) = tokio::join!(
        biased;
        state.helper_capacity_binding(&account.id, None, true),
        test_prompt(&state, &lease, 2, true),
    );
    assert!(capacity.is_some(), "missed the in-flight empty prompt");
}

// spec[verify summary.turn.automatic] spec[verify helper.headroom]
#[tokio::test(start_paused = true)]
async fn a_withdrawal_during_prompt_confirmation_prevents_the_call() {
    check_prompt_change(true).await;
}

#[tokio::test(start_paused = true)]
async fn a_login_change_during_prompt_confirmation_prevents_the_call() {
    check_prompt_change(false).await;
}

async fn check_prompt_change(forget: bool) {
    use vapor_search::{SearchIndex, history::DigestSource};
    use vapor_store::mission_effects::digest::Reserved;

    let dir = tempfile::tempdir().unwrap();
    let (state, account, lease) = fixture(dir.path(), false).await;
    crate::session_approval::register_test_wrapper(&state, &lease.session_id);
    test_prompt(&state, &lease, 1, true).await;
    let helper = acquire(&state, "summary").await;
    let meter = state
        .helper_capacity_binding(&account.id, Some(helper.token), true)
        .await
        .unwrap();
    let identity = meter.identity.clone();
    let signed_in = std::cell::RefCell::new(identity.clone());
    let history = SearchIndex::open_in_memory().unwrap();
    let source = DigestSource {
        session_id: "claude:0123456789abcdef01234567".into(),
        exchange_id: "e_0123456789abcdef01234567".into(),
        source_revision: "a".repeat(64),
        turn: 1,
        previous_exchange_id: None,
        member_exchange_ids: vec![],
        local_status: None,
        started_at_secs: 1,
        project: None,
    };
    let host = &state.host_id().0;
    let session = &source.session_id;
    let permitted = || {
        *signed_in.borrow() == identity
            && !history
                .history_session_has_exclusions(host, session)
                .unwrap()
    };
    assert!(permitted());
    let mut request = crate::session_approval::test_prompt_request(&state, &lease.session_id);
    let reservations = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = reservations.clone();
    let reservation = complete_reservation(state.prepare_automatic_summary(
        &account.id,
        helper.token,
        meter,
        async { permitted().then_some(()).ok_or("withdrawn") },
        move |(), _| {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Reserved::Granted)
        },
    ));
    let called = std::cell::Cell::new(false);
    let call = state.chapter_reads().call_digest(
        &source,
        0,
        ("request", "reply"),
        reservation,
        || async {
            called.set(true);
            Ok(())
        },
    );
    let change = async {
        request.changed().await.unwrap();
        if forget {
            history.history_forget(host, session).unwrap();
        } else {
            // The native sign-in changes while the profile and the cached meter stay put.
            signed_in.borrow_mut().key = "other-payer".into();
        }
        test_prompt(&state, &lease, 2, true).await;
    };
    let (outcome, ()) = tokio::join!(call, change);
    assert_eq!(reservations.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(!called.get());
    assert_eq!(outcome, Err("withdrawn"));
}

// spec[verify summary.turn.automatic] spec[verify helper.headroom]
#[tokio::test(start_paused = true)]
async fn a_stale_idle_prompt_needs_a_new_authenticated_poll_before_the_forecast() {
    use crate::session_approval::input::expire_test_prompt;
    let dir = tempfile::tempdir().unwrap();
    let (state, account, lease) = fixture(dir.path(), false).await;
    crate::session_approval::register_test_wrapper(&state, &lease.session_id);
    test_prompt(&state, &lease, 1, true).await;
    expire_test_prompt(&state, &lease);
    let mut request = crate::session_approval::test_prompt_request(&state, &lease.session_id);
    let capacity = state.helper_capacity_binding(&account.id, None, true);
    tokio::pin!(capacity);
    tokio::select! {
        biased;
        _ = &mut capacity => panic!("a stale idle flag must request a new poll"),
        result = request.changed() => result.unwrap(),
    }
    test_prompt(&state, &lease, 2, true).await;
    assert!(
        capacity.await.is_some(),
        "a fresh confirmation should recover"
    );

    expire_test_prompt(&state, &lease);
    assert!(
        state
            .helper_capacity_binding(&account.id, None, true)
            .await
            .is_none(),
        "a silent wrapper must not make an old idle flag valid"
    );
    test_prompt(&state, &lease, 3, true).await;
    let helper = acquire(&state, "summary").await;
    expire_test_prompt(&state, &lease);
    let request = crate::session_approval::test_prompt_request(&state, &lease.session_id);
    assert!(
        state
            .helper_capacity_binding(&account.id, Some(helper.token), true)
            .await
            .is_none()
    );
    assert!(
        !request.has_changed().unwrap(),
        "only initial discovery can wait"
    );
}
