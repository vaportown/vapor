// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use serde_json::json;
use vapor_core::PoolLedger;
use vapor_core::ranking::{
    METER_LIMIT, account_limit_until, hold_readiness, is_account_eligible, timed_hold,
};
use vapor_proto::{BasisPoints, HostId, PoolSnapshot, QuotaGroup, QuotaWindow, UsageSnapshot};

fn reading(at: u64, gemini: Option<u64>) -> UsageSnapshot {
    let group = |name: &str, resets_at_secs| QuotaGroup {
        name: name.into(),
        models: Vec::new(),
        five_hour: None,
        weekly: Some(QuotaWindow {
            used: BasisPoints::FULL,
            resets_at_secs,
            window_secs: 604_800,
        }),
    };
    UsageSnapshot {
        observed_at_secs: at,
        groups: vec![group("Gemini Models", gemini), group("3p", Some(at + 60))],
        ..Default::default()
    }
}

// spec[verify routing.explain.output]
#[test]
fn preview_and_admission_follow_the_model_across_resets_and_sign_out() {
    let env = Installation::new();
    env.script("agy", OLD_NEON);
    let mut account = env.account(ProviderKind::Antigravity);
    let id = account.id.clone();
    account.usage = Some(reading(1000, Some(4600)));
    let mut pool = PoolLedger::new();
    pool.upsert_account(account);
    pool.sync_meter_readiness(&id, 1000);

    let case: Value = serde_json::from_str(include_str!(
        "../../../../../specs/observations/routing.explain.output.json"
    ))
    .unwrap();
    let mut observed = json!({});
    let mut sample = |label: &str, pool: &PoolLedger, now: u64| {
        let accounts = pool.snapshot(now).accounts;
        let a = &accounts[0];
        let query = |mode| {
            routes_at(
                &env.0,
                &env.0,
                &[ModelFamily::Neon],
                &accounts,
                mode,
                now,
                |name| Some(env.0.join(name)),
            )
            .unwrap()
        };
        // Admission must see the changed state before another preview can refresh the catalog.
        let admitted = query(Query::Routes(Discovery::Admission));
        let mut waiting = Vec::new();
        let preview = query(Query::Explain(&mut waiting));
        assert_eq!(preview, admitted, "{label} at {now}");
        for row in &waiting {
            assert_eq!((&row.account_id, row.family), (&id, ModelFamily::Neon));
            assert_eq!(row.provider, ProviderKind::Antigravity);
            assert_eq!(row.model, "gemini-9-neon-high");
            assert_eq!(row.effort, "high");
        }
        for route in &admitted {
            assert_eq!((&route.account_id, route.family), (&id, ModelFamily::Neon));
            assert_eq!(route.provider, ProviderKind::Antigravity);
            assert_eq!(route.effort, "high");
        }
        let readiness = match &a.readiness {
            AccountReadiness::Ready => "ready",
            AccountReadiness::SignedOut => "signed_out",
            state if timed_hold(state) => "held",
            AccountReadiness::Limited { reason, .. } if reason == METER_LIMIT => "meter",
            other => panic!("{label} at {now}: unexpected readiness {other:?}"),
        };
        observed[label] = json!({
            "at": now,
            "readiness": readiness,
            "meter_until": account_limit_until(a, now),
            "eligible": is_account_eligible(a, &HostId("fixture".into()), &[], false, now),
            "waiting": waiting.iter().map(|r| r.retry_at_secs).collect::<Vec<_>>(),
            "admitted": admitted.iter().map(|r| &r.model).collect::<Vec<_>>(),
        });
        assert_eq!(observed[label], case["expect"][label], "{label} at {now}");
    };
    sample("full", &pool, 1000);
    sample("before_other", &pool, 1059);
    sample("other_reset", &pool, 1060);

    // Freshness bounds the local decision. It supplies no provider retry time.
    let mut undated = pool.clone();
    undated
        .update_account_usage(&id, reading(1000, None))
        .unwrap();
    sample("undated_full", &undated, 1000);
    sample("undated", &undated, 1900);
    sample("aged_out", &undated, 1901);

    sample("before_gemini", &pool, 4599);
    sample("gemini_reset", &pool, 4600);
    pool.update_account_usage(&id, reading(4601, Some(8201)))
        .unwrap();
    pool.sync_meter_readiness(&id, 4601);
    sample("new_reading", &pool, 4601);
    pool.set_account_readiness(&id, hold_readiness("maintenance".into(), Some(8300)))
        .unwrap();
    let saved = serde_json::to_vec(&pool.snapshot(4602)).unwrap();
    let mut restarted = PoolLedger::new();
    for row in serde_json::from_slice::<PoolSnapshot>(&saved)
        .unwrap()
        .accounts
    {
        restarted.upsert_account(row);
    }
    sample("held", &restarted, 8201);
    restarted
        .observe_account_readiness(&id, AccountReadiness::SignedOut)
        .unwrap();
    sample("signed_out", &restarted, 8300);
    assert_eq!(observed, case["expect"]);
    println!("observation {observed}");
}
