// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

#[path = "../../vapor-test-support/allocations.rs"]
mod allocations;

use allocations::allocations;
use vapor_core::{PoolLedger, RoutingPolicy, lease::LeaseSelection};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, AcquireLeaseRequest, DrainStrategy, HostId,
    ModelTier, ProviderKind, SessionId,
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

fn measure(mut pool: PoolLedger, strategy: DrainStrategy, expected: Option<&str>) -> usize {
    let request = request();
    let policy = RoutingPolicy::default();
    let selection = LeaseSelection {
        strategy,
        ..Default::default()
    };
    let mut lease = None;
    let calls = allocations(|| {
        lease = pool.acquire_with_selection(&request, 100, &policy, selection);
    });
    assert_eq!(lease.as_ref().map(|l| l.account_id.0.as_str()), expected);
    pool.verify_invariants().unwrap();
    calls
}

// spec[verify routing.router.single]
#[test]
fn ready_harnesses_without_an_allowed_tier_need_no_ranking_allocations() {
    let mut pool = PoolLedger::new();
    pool.upsert_account(harness("capped", AccountReadiness::Ready));
    let mut other = harness("other", AccountReadiness::Ready);
    other.provider = ProviderKind::Codex;
    let preferred = other.id.clone();
    pool.upsert_account(other);
    let request = AcquireLeaseRequest {
        tier: ModelTier::Frontier,
        allow_model_fallback: false,
        ..request()
    };
    let policy = RoutingPolicy {
        allow_cross_provider: false,
        frontier_sessions_per_account: 0,
        preferred_host: Some(HostId("local".into())),
        ..Default::default()
    };
    for strategy in [DrainStrategy::Spread, DrainStrategy::SequentialDrain] {
        let selection = LeaseSelection {
            preferred_account: Some(&preferred),
            strategy,
            ..Default::default()
        };
        let calls = allocations(|| {
            assert!(
                pool.acquire_with_selection(&request, 100, &policy, selection)
                    .is_none()
            );
        });
        assert_eq!(calls, 0);
        pool.verify_invariants().unwrap();
    }
}

// spec[verify routing.router.single]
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
    for strategy in [DrainStrategy::Spread, DrainStrategy::SequentialDrain] {
        assert_eq!(measure(held.clone(), strategy, None), 0);
        assert_eq!(
            measure(mixed.clone(), strategy, Some("ready")),
            measure(alone.clone(), strategy, Some("ready"))
        );
    }
}

// spec[verify routing.router.single]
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
    for strategy in [DrainStrategy::Spread, DrainStrategy::SequentialDrain] {
        assert_eq!(
            measure(detailed.clone(), strategy, Some("ready-0")),
            measure(bare.clone(), strategy, Some("ready-0"))
        );
    }
}
