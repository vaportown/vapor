// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A login that shows no limits can be billed per token, so no session goes there by itself.

use super::*;
use vapor_proto::dispatch::Started;
use vapor_proto::home::{Effort, Family};

/// A login that has used this share of its week, which ends in four days.
fn login(id: &str, percent: u16) -> AccountRecord {
    let now = now_secs();
    let usage = UsageSnapshot {
        observed_at_secs: now,
        weekly: Some(window(percent * 100, Some(now + 4 * 86_400))),
        ..Default::default()
    };
    let mut login = metered(id, Path::new("/logins"), usage);
    if id.starts_with("codex") {
        login.provider = ProviderKind::Codex;
    }
    login
}

fn paid() -> AccountRecord {
    let mut paid = login("claude:paid", 0);
    paid.usage = None;
    assert!(vapor_core::ranking::per_token(&paid));
    paid
}

/// A session of Claude Code with Opus at `max`, which leaves the first login or opens again.
fn goes(logins: &[AccountRecord], opens: bool) -> String {
    let dir = tempfile::tempdir().unwrap();
    offers(dir.path(), &[]);
    let own = logins[0].id.clone();
    let mut config = RunnerConfig::new(ProviderKind::Claude, "/work");
    let opus = Started::new(Family::Opus, Some(Effort::Max));
    config.started = Some((dir.path().to_owned(), opus));
    if opens {
        config.resume = Some(ResumeConversation {
            id: "01a29d9f-6a00-7222-8333-444455556666".into(),
            account: own.clone(),
        });
    }
    let store = LocalPoolStore::in_memory();
    for login in logins {
        store.upsert_account(login.clone()).unwrap();
    }
    let runner = PtySessionRunner::new(config, store).with_claude_auth_check(|_| Some(true));
    let mut request = asks(&runner.config);
    let mut before = availability::Snapshot::default();
    let lease = if opens {
        runner.acquire(request, None)
    } else {
        request.exclude_accounts.push(own);
        runner.acquire(request, Some((&mut before, false)))
    };
    let lease = lease.unwrap();
    lease.map_or("waits".into(), |lease| lease.account_id.0)
}

// [limit.switch]
#[test]
fn a_session_that_vapor_opens_again_costs_nothing() {
    let logins = [login("claude:own", 100), paid()];
    assert_eq!(goes(&logins, true), "claude:own");
}

// [limit.switch]
#[test]
fn a_session_at_its_limit_costs_nothing() {
    let logins = [login("claude:own", 100), paid()];
    assert_eq!(goes(&logins, false), "waits");
}

// [limit.switch]
#[test]
fn a_start_without_a_named_login_costs_nothing_while_an_included_one_has_room() {
    let mut included = login("claude:included", 20);
    included.usage.as_mut().unwrap().five_hour = Some(vapor_proto::QuotaWindow {
        window_secs: 18_000,
        ..window(9_200, Some(now_secs() + 14_400))
    });
    let store = LocalPoolStore::in_memory();
    for login in [paid(), included] {
        store.upsert_account(login).unwrap();
    }
    let config = RunnerConfig::new(ProviderKind::Claude, "/work");
    let runner = PtySessionRunner::new(config, store).with_claude_auth_check(|_| Some(true));
    let lease = runner.acquire(asks(&runner.config), None).unwrap();
    assert_eq!(lease.unwrap().account_id.0, "claude:included");
}
