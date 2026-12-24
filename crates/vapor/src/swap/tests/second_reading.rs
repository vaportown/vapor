// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Found by a second reading of the order at a limit: where a session got less than another
//! login had for it, or cost money that nobody had agreed to.

use super::free_resets::login;
use super::*;
use vapor_proto::dispatch::Started;
use vapor_proto::home::{Effort, Family};

const ALL: &[&str] = &["low", "high", "max"];

/// The login that a session of Claude Code with Opus at `max` goes to from `own`, the first one.
fn goes(
    lists: &[(&str, &str, &str, &[&str])],
    logins: &[AccountRecord],
    signed_in: bool,
) -> Option<String> {
    let dir = tempfile::tempdir().unwrap();
    offers(dir.path(), lists);
    let own = &logins[0];
    let mut config = RunnerConfig::new(ProviderKind::Claude, "/work");
    let opus = Started::new(Family::Opus, Some(Effort::Max));
    config.started = Some((dir.path().to_owned(), opus));
    let store = LocalPoolStore::in_memory();
    for login in logins {
        store.upsert_account(login.clone()).unwrap();
    }
    let runner = PtySessionRunner::new(config, store);
    let mut wait = own_login::OwnWait::new(own, now_secs() - 60, None, 0);
    if !signed_in {
        wait.require_recovery();
    }
    runner.own_wait.replace(Some(wait));
    let mut request = asks(&runner.config);
    request.provider = own.provider;
    request.exclude_accounts.push(own.id.clone());
    let before = &mut Default::default();
    let lease = runner.acquire(request, Some((&own.id, before, false)));
    lease.unwrap().map(|lease| lease.account_id.0)
}

// [limit.switch] [limit.other-client]
/// The other login of the client offers less. An equal model in Codex goes before that, whatever
/// keeps the session's own login out.
#[test]
fn a_session_whose_login_is_signed_out_takes_nothing_less_than_another_client_has() {
    let lists: &[(&str, &str, &str, &[&str])] = &[
        ("claude:own", "opus", "claude-opus-5-6", ALL),
        ("claude:less", "opus", "claude-opus-5-6", &ALL[..2]),
        ("codex:equal", "astra", "gpt-6.3-astra", ALL),
    ];
    for signed_in in [true, false] {
        let logins = [
            login("claude:own", 100, None),
            login("claude:less", 20, None),
            login("codex:equal", 20, None),
        ];
        let to = goes(lists, &logins, signed_in);
        assert_eq!(to.as_deref(), Some("codex:equal"), "signed in: {signed_in}");
    }
}

// [limit.switch]
/// The person names no login. One that is billed per token doesn't take the session while one
/// that is included, or that of another client, has room.
#[test]
fn a_start_without_a_named_login_costs_nothing_while_an_included_one_has_room() {
    let mut paid = login("claude:paid", 0, None);
    paid.usage = None;
    assert!(vapor_core::ranking::per_token(&paid));
    let mut included = login("claude:included", 20, None);
    let usage = included.usage.as_mut().unwrap();
    usage.five_hour = Some(vapor_proto::QuotaWindow {
        window_secs: 18_000,
        ..window(9_200, Some(now_secs() + 14_400))
    });
    let config = RunnerConfig::new(ProviderKind::Claude, "/work");
    let store = LocalPoolStore::in_memory();
    for login in [paid, included] {
        store.upsert_account(login).unwrap();
    }
    let runner = PtySessionRunner::new(config, store).with_claude_auth_check(|_| Some(true));
    let lease = runner.acquire(asks(&runner.config), None).unwrap();
    assert_eq!(lease.unwrap().account_id.0, "claude:included");
}

// [limit.switch]
/// The person started it on the login that costs money. At a limit it goes on like any other.
#[test]
fn a_session_leaves_a_login_billed_per_token_for_an_included_one() {
    let mut paid = login("claude:paid", 0, None);
    paid.usage = None;
    let to = |used| goes(&[], &[paid.clone(), login("claude:plan", used, None)], true);
    assert_eq!(to(20).as_deref(), Some("claude:plan"));
    assert_eq!(to(100), None);
}

/// The login that a session opens again on, after its own one, the first, ran out.
fn opens_again_on<const N: usize>(
    lists: &[(&str, &str, &str, &[&str])],
    logins: [AccountRecord; N],
) -> String {
    let dir = tempfile::tempdir().unwrap();
    offers(dir.path(), lists);
    let mut config = RunnerConfig::new(ProviderKind::Claude, "/work");
    let opus = Started::new(Family::Opus, Some(Effort::Max));
    config.started = Some((dir.path().to_owned(), opus));
    config.resume = Some(ResumeConversation {
        id: "01a29d9f-6a00-7222-8333-444455556666".into(),
        account: logins[0].id.clone(),
    });
    let store = LocalPoolStore::in_memory();
    for login in logins {
        store.upsert_account(login).unwrap();
    }
    let runner = PtySessionRunner::new(config, store).with_claude_auth_check(|_| Some(true));
    let lease = runner.acquire(asks(&runner.config), None).unwrap();
    lease.expect("it always opens").account_id.0
}

// [limit.switch]
/// The Mac restarted while the session waited at its limit. Vapor opens it again, and nobody
/// agreed to a price.
#[test]
fn a_session_that_vapor_opens_again_costs_nothing() {
    let mut paid = login("claude:paid", 0, None);
    paid.usage = None;
    let on = opens_again_on(&[], [login("claude:own", 100, None), paid]);
    assert_eq!(on, "claude:own");
}

// [limit.switch]
#[test]
fn a_session_that_vapor_opens_again_runs_nothing_less_than_before() {
    let lists: &[(&str, &str, &str, &[&str])] = &[
        ("claude:own", "opus", "claude-opus-5-6", ALL),
        ("claude:less", "opus", "claude-opus-5-6", &ALL[..2]),
    ];
    let logins = [
        login("claude:own", 100, None),
        login("claude:less", 20, None),
    ];
    assert_eq!(opens_again_on(lists, logins), "claude:own");
}

// [limit.switch]
/// The session can't wait on its own login, because nobody is signed in there. It goes on with
/// less, as it does while it runs, or it wouldn't open at all.
#[test]
fn a_session_whose_login_is_signed_out_still_opens_where_there_is_less() {
    let lists: &[(&str, &str, &str, &[&str])] = &[
        ("claude:own", "opus", "claude-opus-5-6", ALL),
        ("claude:less", "opus", "claude-opus-5-6", &ALL[..2]),
    ];
    let mut own = login("claude:own", 20, None);
    own.readiness = AccountReadiness::SignedOut;
    own.usage = None;
    let logins = [own, login("claude:less", 20, None)];
    let while_it_runs = goes(lists, &logins, false);
    assert_eq!(while_it_runs.as_deref(), Some("claude:less"));
    assert_eq!(opens_again_on(lists, logins), "claude:less");
}

// [limit.switch] [usage.same-files]
/// No session goes to a separate login by itself, so it doesn't wait for the model of that one.
#[test]
fn a_session_opens_with_less_where_only_a_separate_login_has_its_model() {
    let lists: &[(&str, &str, &str, &[&str])] = &[
        ("claude:own", "opus", "claude-opus-5-6", ALL),
        ("claude:less", "opus", "claude-opus-5-6", &ALL[..2]),
        ("claude:work", "opus", "claude-opus-5-6", ALL),
    ];
    let mut own = login("claude:own", 20, None);
    own.readiness = AccountReadiness::SignedOut;
    own.usage = None;
    let mut work = login("claude:work", 20, None);
    let less = login("claude:less", 20, None);
    let on =
        |work: &AccountRecord| opens_again_on(lists, [own.clone(), less.clone(), work.clone()]);
    assert_eq!(on(&work), "claude:work");
    work.set_sharing(vapor_proto::Sharing::Separate);
    assert_eq!(on(&work), "claude:less");
}

// [limit.switch]
/// The same when the provider has blocked the session's own login, or another machine has it.
#[test]
fn a_session_whose_login_is_blocked_still_opens_where_there_is_less() {
    let lists: &[(&str, &str, &str, &[&str])] = &[
        ("claude:own", "opus", "claude-opus-5-6", ALL),
        ("claude:less", "opus", "claude-opus-5-6", &ALL[..2]),
    ];
    let (mut blocked, mut away) = (login("claude:own", 20, None), login("claude:own", 20, None));
    blocked.readiness = AccountReadiness::Limited {
        resets_at_secs: None,
        reason: vapor_providers::interrupted::CLAUDE_ACCOUNT_HELD.into(),
    };
    away.pinned_host = Some(vapor_proto::HostId("another".into()));
    for own in [blocked, away] {
        let on = opens_again_on(lists, [own, login("claude:less", 20, None)]);
        assert_eq!(on, "claude:less");
    }
}
