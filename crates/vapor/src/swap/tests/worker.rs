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

<<<<<<< HEAD
// [prompt.default]
/// The default has no room, and the person saw that Astra stands in. The login behind it was
/// Vapor's choice, so another one can take its place.
#[test]
fn a_session_begins_on_the_client_that_stands_in_and_stays_what_it_is() {
    use vapor_proto::dispatch::Started;
    use vapor_proto::home::{Effort, Family};
    let dir = tempfile::tempdir().unwrap();
    let opus = |used| {
        let mut login = login("claude:a", Some(used));
        login.provider = ProviderKind::Claude;
        login
    };
    let begins = |logins: &[AccountRecord]| {
        let mut config = RunnerConfig::new(ProviderKind::Claude, dir.path().to_string_lossy());
        config.primer = false;
        config.initial_prompt = Some("Fix the build".into());
        config.first_login = Some(AccountId("codex:b".into()));
        let wish = Started::new(Family::Opus, Some(Effort::Max));
        config.started = Some((dir.path().to_owned(), wish));
        let store = LocalPoolStore::in_memory();
        for login in logins {
            store.upsert_account(login.clone()).unwrap();
        }
        let runner = PtySessionRunner::new(config, store);
        let lease = runner.acquire(asks(&runner.config), None).unwrap()?;
        let login = runner.find_account(&lease.account_id).unwrap();
        let argv = runner.build_spawn_spec(&login, true).unwrap().argv;
        Some((login.id.0, argv.join(" ")))
    };
    let [first, chosen] = ["codex:a", "codex:b"].map(|id| login(id, Some(0)));
    let (id, line) = begins(&[opus(10_000), first.clone(), chosen]).unwrap();
    assert_eq!(id, "codex:b");
    for part in ["--model gpt-6.3-astra", "\"max\"", "Fix the build"] {
        assert!(line.contains(part), "{part}: {line}");
    }
    let (id, _) = begins(&[opus(10_000), first]).unwrap();
    assert_eq!(id, "codex:a");
    let (id, line) = begins(&[opus(0)]).unwrap();
    assert!(id == "claude:a" && line.contains("opus"), "{id}: {line}");
=======
// [limit.other-client]
/// One login of the next client lacks its first model, and one has it at a lower level. Both
/// would come before the one that has what the session needs.
#[test]
fn a_session_goes_on_in_another_client_with_an_equal_model_or_waits() {
    use vapor_proto::dispatch::Started;
    use vapor_proto::home::{Effort, Family};
    let dir = tempfile::tempdir().unwrap();
    let all = &["low", "high", "max"][..];
    offers(
        dir.path(),
        &[
            ("codex:1-small", "sol", "gpt-6.2-sol", all),
            ("codex:2-low", "astra", "gpt-6.3-astra", &all[..2]),
            ("codex:3-equal", "astra", "gpt-6.3-astra", all),
            ("claude:full", "opus", "claude-opus-5-6", all),
        ],
    );
    let mut full = login("claude:full", Some(10_000));
    full.provider = ProviderKind::Claude;
    let logins = ["codex:1-small", "codex:2-low", "codex:3-equal"].map(|id| login(id, Some(0)));
    let goes = |logins: &[AccountRecord], worker: bool, effort: Effort| {
        let mut config = RunnerConfig::new(ProviderKind::Claude, "/work");
        config.worker = worker;
        let opus = Started::new(Family::Opus, Some(effort));
        config.started = Some((dir.path().to_owned(), opus));
        let store = LocalPoolStore::in_memory();
        for login in logins.iter().chain([&full]) {
            store.upsert_account(login.clone()).unwrap();
        }
        let runner = PtySessionRunner::new(config, store);
        let mut request = asks(&runner.config);
        request.exclude_accounts.push(full.id.clone());
        let before = &mut Default::default();
        let lease = runner.acquire(request, Some((before, false))).unwrap();
        lease.map(|lease| lease.account_id.0)
    };
    for worker in [false, true] {
        let equal = Some("codex:3-equal".to_owned());
        assert_eq!(goes(&logins, worker, Effort::Max), equal);
        assert_eq!(goes(&logins[..2], worker, Effort::Max), None);
        // There the lower level is all that the session needs.
        let low = Some("codex:2-low".to_owned());
        assert_eq!(goes(&logins, worker, Effort::High), low);
    }
>>>>>>> rex/order-paid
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
