// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Nobody presses Enter for what a mission's worker costs.

use super::*;
use vapor_proto::{BasisPoints, QuotaWindow};

/// A login of Codex that used this much of its week, or that is billed per token.
fn login(id: &str, week: Option<u16>) -> AccountRecord {
    let mut login = codex_account(id, id, Path::new("/fixture"), false);
    let usage = login.usage.as_mut().unwrap();
    usage.observed_at_secs = now_secs();
    usage.weekly = week.map(|used| QuotaWindow {
        used: BasisPoints(used),
        resets_at_secs: Some(now_secs() + 90_000),
        window_secs: 604_800,
    });
    login
}

// [missions.wait]
#[test]
fn a_worker_costs_money_only_where_no_other_login_could_take_it() {
    let paid = login("codex:paid", None);
    let (full, free) = (
        login("codex:full", Some(10_000)),
        login("codex:free", Some(0)),
    );
    let mut elsewhere = login("claude:full", Some(10_000));
    elsewhere.provider = ProviderKind::Claude;
    let runner = |logins: &[&AccountRecord], change: &dyn Fn(&mut RunnerConfig)| {
        let mut config = RunnerConfig::new(ProviderKind::Codex, "/work");
        config.worker = true;
        change(&mut config);
        let store = LocalPoolStore::in_memory();
        for login in logins {
            store.upsert_account((*login).clone()).unwrap();
        }
        PtySessionRunner::new(config, store)
    };
    let starts = |logins: &[&AccountRecord], change: &dyn Fn(&mut RunnerConfig)| {
        let runner = runner(logins, change);
        let lease = runner.acquire(asks(&runner.config), None).unwrap();
        lease.map(|lease| lease.account_id.0)
    };
    let as_is = |_: &mut RunnerConfig| {};
    let paid_id = Some("codex:paid".to_owned());
    assert_eq!(starts(&[&paid, &full], &as_is), None);
    assert_eq!(starts(&[&paid, &elsewhere], &as_is), None);
    assert_eq!(starts(&[&paid, &free], &as_is), Some("codex:free".into()));
    // It is the only one, or the other one belongs to a client that this session can't use.
    assert_eq!(starts(&[&paid], &as_is), paid_id);
    let one_client = |config: &mut RunnerConfig| config.allow_cross_provider = false;
    assert_eq!(starts(&[&paid, &elsewhere], &one_client), paid_id);
    // No worker runs on a separate login.
    let mut separate = free.clone();
    separate.set_sharing(vapor_proto::Sharing::Separate);
    assert_eq!(starts(&[&paid, &separate], &as_is), paid_id);
    // The mission named it, and the worker opens again where it was.
    let named = |config: &mut RunnerConfig| config.first_login = Some(paid.id.clone());
    assert_eq!(starts(&[&paid, &full], &named), paid_id);
    let again = |config: &mut RunnerConfig| {
        let id = "01a29d9f-6a00-7222-8333-444455556666".into();
        let account = paid.id.clone();
        config.resume = Some(ResumeConversation { id, account });
    };
    assert_eq!(starts(&[&paid, &full], &again), paid_id);
    // What the person starts goes there as before.
    let person = |config: &mut RunnerConfig| config.worker = false;
    assert_eq!(starts(&[&paid, &full], &person), paid_id);

    // At a limit, it waits.
    let moves = |change: &dyn Fn(&mut RunnerConfig)| {
        let runner = runner(&[&paid, &full], change);
        let mut request = asks(&runner.config);
        request.exclude_accounts.push(full.id.clone());
        let before = &mut Default::default();
        let lease = runner.acquire(request, Some((before, false))).unwrap();
        lease.map(|lease| lease.account_id.0)
    };
    assert_eq!(moves(&as_is), None);
    assert_eq!(moves(&person), paid_id);
}
