// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Lean returns one exclusive end per reading. Probe both Rust answers around
//! every input boundary, including ones the reference says have no effect.

use super::*;
use vapor_core::ranking::{account_limit, account_limit_until};
use vapor_proto::QuotaGroup;

pub(super) fn group(five_hour: Option<QuotaWindow>, weekly: Option<QuotaWindow>) -> QuotaGroup {
    QuotaGroup {
        name: "group".into(),
        models: Vec::new(),
        five_hour,
        weekly,
    }
}

pub(super) fn compare(
    oracle: &mut OracleClient,
    account: &AccountRecord,
    completed: &mut usize,
) -> Result<(), TestCaseError> {
    let reply = oracle.request(&format!("METER\t{}", account.id.0));
    let (header, end) = reply
        .rsplit_once('\t')
        .ok_or_else(|| TestCaseError::fail(reply.clone()))?;
    let usage = account.usage.as_ref();
    let observed = usage.map_or(0, |u| u.observed_at_secs);
    let groups = usage.map_or(0, |u| u.groups.len());
    prop_assert_eq!(header, format!("OK\tMETER\t{groups}\t{observed}"));
    let end: u128 = end.parse().map_err(|_| TestCaseError::fail(reply))?;
    // Only a missing reset can carry the mathematical end past the clock.
    prop_assert!(end <= u128::from(u64::MAX) || end == u128::from(observed) + 901);
    probe(account, end, [])?;
    *completed += 1;
    Ok(())
}

fn probe(
    account: &AccountRecord,
    end: u128,
    extra: impl IntoIterator<Item = u64>,
) -> Result<(), TestCaseError> {
    let observed = account.usage.as_ref().map_or(0, |u| u.observed_at_secs);
    let deadline = u64::try_from(end).unwrap_or(u64::MAX);
    let mut times = vec![0, u64::MAX];
    times.extend(extra);
    let mut boundary = |t: u64| times.extend([t.saturating_sub(1), t, t.saturating_add(1)]);
    boundary(observed);
    boundary(observed.saturating_add(901));
    boundary(deadline);
    if let Some(u) = &account.usage {
        for w in u.five_hour.iter().chain(&u.weekly).chain(
            u.groups
                .iter()
                .flat_map(|g| g.five_hour.iter().chain(&g.weekly)),
        ) {
            if let Some(reset) = w.resets_at_secs {
                boundary(reset);
            }
        }
    }
    times.sort_unstable();
    times.dedup();
    // The deadline can be wrong long before admission changes.
    let mut first_block = None;
    let mut first_deadline = None;
    for now in times {
        let blocked = observed <= now && u128::from(now) < end;
        let actual = account_limit(account, now);
        if actual != blocked {
            first_block.get_or_insert((now, actual, blocked));
        }
        let expected = blocked.then_some(deadline);
        let until = account_limit_until(account, now);
        if until != expected {
            first_deadline.get_or_insert((now, until, expected));
        }
    }
    prop_assert!(
        first_block.is_none() && first_deadline.is_none(),
        "first differing probes (time, Rust, expected)\nblocked {:?}\ndeadline {:?}\n{}",
        first_block,
        first_deadline,
        format_upsert_cmd(account)
    );
    Ok(())
}

fn window(used: u16, reset: Option<u64>) -> Option<QuotaWindow> {
    Some(QuotaWindow {
        used: BasisPoints(used),
        resets_at_secs: reset,
        window_secs: 18_000,
    })
}

// spec[ref routing.explain.output] Keep the first changed deadline separate
// from the first changed decision. The provider also checks model availability.
#[test]
fn first_changed_meter_answers() {
    let mut client = shared_oracle().map(|mutex| mutex.lock().unwrap());
    let mut pair = client
        .as_deref_mut()
        .map(|c| LedgerComparison::new(c).unwrap());
    let reading = |id: &str, at, resets: &[Option<u64>]| {
        let mut account = ready_account(id, ProviderKind::Antigravity);
        account.usage = Some(UsageSnapshot {
            observed_at_secs: at,
            groups: resets
                .iter()
                .map(|&r| group(None, window(10_000, r)))
                .collect(),
            ..Default::default()
        });
        account
    };
    let whole = [Some(4_600), Some(1_060)];
    let last = u64::MAX;
    for (a, b, expected) in [
        (
            reading("a", 1000, &whole),
            reading("b", 1000, &whole[..1]),
            (Some(1060), Some(1000)),
        ),
        (
            reading("a", 1000, &whole),
            reading("b", 1000, &[Some(1060), Some(4600)]),
            (None, None),
        ),
        (
            reading("a", 1000, &[None]),
            reading("b", 1000, &[Some(1900)]),
            (Some(1900), Some(1000)),
        ),
        (
            reading("a", last - 900, &[Some(last)]),
            reading("b", last - 900, &[None]),
            (Some(last), Some(last)),
        ),
    ] {
        // Scan each fixture's active seconds, including the last clock tick.
        let mut seconds = (0..=4_601).chain(last - 901..=last);
        let blocked = seconds
            .clone()
            .find(|&t| account_limit(&a, t) != account_limit(&b, t));
        let deadline = seconds.find(|&t| account_limit_until(&a, t) != account_limit_until(&b, t));
        assert_eq!((blocked, deadline), expected);
        if let Some(pair) = &mut pair {
            pair.upsert(a).unwrap();
            pair.upsert(b).unwrap();
            let show = |t: Option<u64>| t.map_or_else(|| "-".into(), |n| n.to_string());
            assert_eq!(
                pair.oracle.request("METER_DIFF\ta\tb"),
                format!("OK\tMETER_DIFF\t{}\t{}", show(blocked), show(deadline))
            );
        }
    }
    if let Some(pair) = pair {
        assert_eq!(
            pair.oracle.request("METER_DIFF\ta\tmissing"),
            "ERR\tMISSING_ACCOUNT"
        );
        assert_eq!(pair.meter_checks, 8);
        println!("4 meter pairs compared against Lean");
    }
}

#[test]
fn every_two_group_pattern_and_summary() {
    let mut client = shared_oracle().map(|mutex| mutex.lock().unwrap());
    let mut pair = client
        .as_deref_mut()
        .map(|c| LedgerComparison::new(c).unwrap());
    for provider in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ] {
        let mut account = ready_account("meter", provider);
        for mask in 0u8..16 {
            let w = |i: u8| {
                window(
                    if mask & (1 << i) != 0 { 10_000 } else { 9_999 },
                    Some(2_000),
                )
            };
            for full in [false, true] {
                account.usage = Some(UsageSnapshot {
                    observed_at_secs: 1_000,
                    five_hour: window(if full { 10_000 } else { 9_999 }, Some(2_000)),
                    groups: vec![group(w(0), w(1)), group(w(2), w(3))],
                    ..Default::default()
                });
                let blocked = match provider {
                    ProviderKind::Antigravity => mask & 3 != 0 && mask & 12 != 0,
                    _ => full,
                };
                probe(&account, if blocked { 2_000 } else { 0 }, [])
                    .unwrap_or_else(|e| panic!("{e}"));
                if let Some(pair) = &mut pair {
                    pair.upsert(account.clone()).unwrap();
                }
            }
        }
    }
    if let Some(pair) = pair {
        let comparisons = pair.meter_checks;
        assert_eq!(comparisons, 3 * 16 * 2);
        println!("{comparisons} grouped readings compared against Lean");
    }
}

#[test]
fn grouped_meter_and_lease_boundaries() {
    let mut account = ready_account("meter", ProviderKind::Antigravity);
    let full = |reset| window(10_000, reset);
    account.usage = Some(UsageSnapshot {
        observed_at_secs: 1_000,
        groups: vec![
            group(full(Some(1_700)), full(Some(4_200))),
            group(full(None), full(Some(1_800))),
            group(None, full(Some(3_000))),
        ],
        ..Default::default()
    });
    // Exercise every second of the fifteen-minute fallback, including both edges.
    probe(&account, 1_901, 999..=1_902).unwrap_or_else(|e| panic!("{e}"));
    let at_limit = |reset| {
        let mut reading = account.clone();
        reading.usage = Some(UsageSnapshot {
            observed_at_secs: u64::MAX - 900,
            groups: vec![group(None, full(reset))],
            ..Default::default()
        });
        reading
    };
    let clear = at_limit(Some(u64::MAX));
    let mut blocked = at_limit(None);
    probe(&clear, u128::from(u64::MAX), []).unwrap_or_else(|e| panic!("{e}"));
    probe(&blocked, u128::from(u64::MAX) + 1, []).unwrap_or_else(|e| panic!("{e}"));

    let Some(mutex) = shared_oracle() else { return };
    let mut oracle = mutex.lock().unwrap();
    let mut pair = LedgerComparison::new(&mut oracle).unwrap();
    let req = request_for(account.provider, ModelTier::Standard, 60);
    let policy = RoutingPolicy::default();
    pair.upsert(account).unwrap();
    assert!(pair.acquire(&req, 1_900, &policy).unwrap().is_none());
    assert!(pair.acquire(&req, 1_901, &policy).unwrap().is_some());
    pair.upsert(clear).unwrap();
    pair.upsert(blocked.clone()).unwrap();
    blocked
        .usage
        .as_mut()
        .unwrap()
        .groups
        .push(group(None, None));
    pair.upsert(blocked.clone()).unwrap();
    let valid = format_upsert_cmd(&blocked);
    let missing = valid.rsplit_once('\t').unwrap().0;
    assert_eq!(pair.oracle.request(missing), "ERR\tBAD_GROUP_COUNT");
    assert_eq!(
        pair.oracle.request(&format!("{valid}\t-\t-")),
        "ERR\tBAD_GROUP_COUNT"
    );
    assert_eq!(
        pair.oracle
            .request(&format!("{missing}\t10000,1,18446744073709551616")),
        "ERR\tBAD_WINDOW_RESET"
    );
    compare(pair.oracle, &blocked, &mut pair.meter_checks).unwrap();
}
