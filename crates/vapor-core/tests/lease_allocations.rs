// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

#[path = "../../vapor-test-support/allocations.rs"]
mod allocations;

use allocations::allocations;
use vapor_core::{PoolLedger, RoutingPolicy};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, AcquireLeaseRequest, HostId, ModelTier,
    ProviderKind, SessionId,
};

fn harness(name: &str, readiness: AccountReadiness) -> AccountRecord {
    AccountRecord {
        id: AccountId(name.into()),
        label: name.into(),
        provider: ProviderKind::Claude,
        host_id: None,
        pinned_host: None,
        config_dir: None,
        facets: Default::default(),
        readiness,
        usage: None,
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: true,
    }
}

fn request() -> AcquireLeaseRequest {
    AcquireLeaseRequest {
        session_id: SessionId("request".into()),
        host_id: HostId("local".into()),
        provider: ProviderKind::Claude,
        tier: ModelTier::Standard,
        exclude_accounts: vec![],
        allow_model_fallback: true,
        allow_cross_provider: true,
        has_queued_images: false,
        ttl_secs: 60,
    }
}

fn measure(mut pool: PoolLedger, expected: Option<&str>) -> usize {
    let request = request();
    let policy = RoutingPolicy::default();
    let mut lease = None;
    let calls = allocations(|| {
        lease = pool.acquire(&request, 100, &policy);
    });
    assert_eq!(lease.as_ref().map(|l| l.account_id.0.as_str()), expected);
    pool.verify_invariants().unwrap();
    calls
}

#[test]
fn a_request_that_no_harness_can_serve_allocates_nothing() {
    let mut pool = PoolLedger::new();
    let mut other = harness("other", AccountReadiness::Ready);
    other.provider = ProviderKind::Codex;
    pool.upsert_account(other);
    let request = AcquireLeaseRequest {
        allow_cross_provider: false,
        ..request()
    };
    let policy = RoutingPolicy::default();
    let calls = allocations(|| {
        assert!(pool.acquire(&request, 100, &policy).is_none());
    });
    assert_eq!(calls, 0);
    pool.verify_invariants().unwrap();
}

#[test]
fn held_harnesses_add_no_allocations_to_lease_selection() {
    let mut held = PoolLedger::new();
    for i in 0..16 {
        held.upsert_account(harness(
            &format!("held-{i}"),
            AccountReadiness::Held {
                reason: "pause".into(),
            },
        ));
    }
    let ready = harness("ready", AccountReadiness::Ready);
    let mut alone = PoolLedger::new();
    alone.upsert_account(ready.clone());
    let mut mixed = held.clone();
    mixed.upsert_account(ready);
    assert_eq!(measure(held, None), 0);
    assert_eq!(measure(mixed, Some("ready")), measure(alone, Some("ready")));
}

#[test]
fn lease_selection_does_not_copy_ready_harness_metadata() {
    let mut bare = PoolLedger::new();
    let mut detailed = PoolLedger::new();
    for i in 0..16 {
        let mut row = harness(&format!("ready-{i}"), AccountReadiness::Ready);
        bare.upsert_account(row.clone());
        row.config_dir = Some(format!("profile-{i}"));
        row.facets.insert("example".into(), "details".into());
        detailed.upsert_account(row);
    }
    assert_eq!(
        measure(detailed, Some("ready-0")),
        measure(bare, Some("ready-0"))
    );
}
