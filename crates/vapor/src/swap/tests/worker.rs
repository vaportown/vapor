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
}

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
        let lease = runner.acquire(request, Some((&full.id, before, false)));
        lease.unwrap().map(|lease| lease.account_id.0)
    };
    for worker in [false, true] {
        let equal = Some("codex:3-equal".to_owned());
        assert_eq!(goes(&logins, worker, Effort::Max), equal);
        assert_eq!(goes(&logins[..2], worker, Effort::Max), None);
        // There the lower level is all that the session needs.
        let low = Some("codex:2-low".to_owned());
        assert_eq!(goes(&logins, worker, Effort::High), low);
    }
}

// [limit.switch]
/// The service can refuse a conversation on a login that has room. The switch then leaves the
/// session's own login in.
#[test]
fn a_new_conversation_begins_on_the_same_login_while_that_has_room() {
    let goes = |used: u16, anew: bool| {
        let own = login("codex:own", Some(used));
        let store = LocalPoolStore::in_memory();
        for login in [own.clone(), login("codex:other", Some(0))] {
            store.upsert_account(login).unwrap();
        }
        let runner = PtySessionRunner::new(RunnerConfig::new(ProviderKind::Codex, "/work"), store);
        let mut request = asks(&runner.config);
        if !anew {
            request.exclude_accounts.push(own.id.clone());
        }
        let before = &mut Default::default();
        let lease = runner.acquire(request, Some((&own.id, before, false)));
        lease.unwrap().unwrap().account_id.0
    };
    assert_eq!(goes(5_000, true), "codex:own");
    assert_eq!(goes(10_000, true), "codex:other");
    assert_eq!(goes(5_000, false), "codex:other");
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
    // The mission named it.
    let named = |config: &mut RunnerConfig| config.first_login = Some(paid.id.clone());
    assert_eq!(starts(&[&paid, &full], &named), paid_id);
    // The person names it, or has no other login that is signed in, or none of the client.
    let person = |config: &mut RunnerConfig| config.worker = false;
    let stands_in = |config: &mut RunnerConfig| {
        person(config);
        named(config);
    };
    let chosen = |config: &mut RunnerConfig| {
        stands_in(config);
        config.pin_initial_provider = true;
    };
    let typed = |config: &mut RunnerConfig| {
        person(config);
        config.pin_initial_provider = true;
        config.allow_cross_provider = false;
    };
    let mut out = full.clone();
    out.readiness = AccountReadiness::SignedOut;
    assert_eq!(starts(&[&paid, &full], &person), None);
    assert_eq!(starts(&[&paid, &full], &typed), None);
    assert_eq!(starts(&[&paid, &full], &stands_in), None, "Vapor chose it");
    assert_eq!(starts(&[&paid, &full], &chosen), paid_id);
    assert_eq!(starts(&[&paid, &free], &chosen), paid_id);
    assert_eq!(starts(&[&paid, &elsewhere], &typed), paid_id);
    assert_eq!(starts(&[&paid, &out], &typed), paid_id);
    let session = runner(&[&paid, &full], &person);
    let says = session.lease_and_spawn().err().unwrap();
    let paid_too = "so Vapor leaves it to you. To use it, choose this login for a new session";
    assert!(
        says.contains("codex:paid shows") && says.contains(paid_too),
        "{says}"
    );

    // At a limit, every session waits. The person can still switch it by hand.
    let moves = |change: &dyn Fn(&mut RunnerConfig)| {
        let runner = runner(&[&paid, &full], change);
        let request = asks(&runner.config);
        let before = &mut Default::default();
        let lease = runner.acquire(request, Some((&full.id, before, false)));
        let lease = lease.unwrap();
        lease.map(|lease| lease.account_id.0)
    };
    assert_eq!(moves(&as_is), None);
    assert_eq!(moves(&person), None);
    // It says why, and names the other one, too.
    let says = |other: &AccountRecord| {
        let session = runner(&[other, &full], &person);
        let mut request = asks(&session.config);
        request.exclude_accounts.push(full.id.clone());
        let mut before = availability::Snapshot::default();
        let lease = session.acquire(request, Some((&full.id, &mut before, false)));
        assert!(lease.unwrap().is_none());
        let parked = session.park_at_limit(&full, false, 0, &before);
        parked.waits.says.unwrap()
    };
    let back = "codex:full is back";
    let leaves =
        "codex:paid shows no limits and can be billed per token, so Vapor leaves it to you.";
    let said = says(&paid);
    assert!(said.starts_with(back) && said.ends_with(leaves), "{said}");
    // No session comes to a separate one, so it isn't a choice here.
    let mut separate = paid.clone();
    separate.set_sharing(vapor_proto::Sharing::Separate);
    let said = says(&separate);
    assert!(
        said.starts_with(back) && !said.contains("codex:paid"),
        "{said}"
    );
}

// [missions.wait]
/// The worker began while its client had no other login.
#[test]
fn a_worker_opens_again_on_a_subscription_that_came_later() {
    use vapor_proto::home::{Effort, Family};
    let dir = tempfile::tempdir().unwrap();
    let all = &["low", "high", "max"][..];
    offers(
        dir.path(),
        &[
            ("codex:paid", "astra", "gpt-6.3-astra", all),
            ("codex:plan", "astra", "gpt-6.3-astra", all),
            ("codex:small", "sol", "gpt-6.2-sol", all),
            ("claude:plan", "opus", "claude-opus-5-6", all),
        ],
    );
    let saved = dir.path().join(vapor_proto::settings::Saved::FILE);
    fs::create_dir_all(saved.parent().unwrap()).unwrap();
    fs::write(saved, r#"{"switch-logins":false}"#).unwrap();
    let paid = login("codex:paid", None);
    let opens = |other: &AccountRecord, tried: &[&str], switches: bool| {
        let mut config = RunnerConfig::new(ProviderKind::Codex, "/work");
        config.worker = true;
        let astra = vapor_proto::dispatch::Started::new(Family::Astra, Some(Effort::Max));
        config.started = Some((dir.path().to_owned(), astra));
        config.resume = Some(ResumeConversation {
            id: "01a29d9f-6a00-7222-8333-444455556666".into(),
            account: paid.id.clone(),
        });
        if !switches {
            let home = Some(dir.path().to_owned());
            let choices = Permissions::default();
            let reader = settings::Reader::start(&config, choices, false, home, |_| None).unwrap();
            let initial = reader.request().blocking_recv().unwrap().0;
            config.use_settings(reader, initial);
        }
        let store = LocalPoolStore::in_memory();
        for login in [&paid, other] {
            store.upsert_account(login.clone()).unwrap();
        }
        let runner = PtySessionRunner::new(config, store);
        let mut request = asks(&runner.config);
        let tried = tried.iter().map(|id| AccountId((*id).into()));
        request.exclude_accounts = tried.collect();
        let lease = runner.acquire(request, None).unwrap();
        lease.expect("it always opens").account_id.0
    };
    let plan = login("codex:plan", Some(0));
    assert_eq!(opens(&plan, &[], true), "codex:plan");
    let full = login("codex:plan", Some(10_000));
    assert_eq!(opens(&full, &[], true), "codex:plan");

    // The person switched moves off, or the conversation couldn't go there.
    assert_eq!(opens(&plan, &[], false), "codex:paid");
    assert_eq!(opens(&plan, &["codex:plan"], true), "codex:paid");
    let mut out = plan.clone();
    out.readiness = AccountReadiness::SignedOut;
    let mut separate = plan.clone();
    separate.set_sharing(vapor_proto::Sharing::Separate);
    let mut elsewhere = login("claude:plan", Some(0));
    elsewhere.provider = ProviderKind::Claude;
    for other in [out, separate, elsewhere, login("codex:small", Some(0))] {
        assert_eq!(opens(&other, &[], true), "codex:paid");
    }
}

/// A pool in which a login joins between the list and the lease.
struct Joins(LocalPoolStore, Mutex<Option<AccountRecord>>);

impl PoolTransport for Joins {
    fn acquire_lease(
        &self,
        req: AcquireLeaseRequest,
    ) -> Result<Option<vapor_proto::Lease>, String> {
        if let Some(login) = self.1.lock().unwrap().take() {
            self.0.upsert_account(login)?;
        }
        self.0.acquire_lease(req)
    }
    fn renew_lease(&self, token: LeaseToken, ttl_secs: u64) -> Result<bool, String> {
        self.0.renew_lease(token, ttl_secs)
    }
    fn release_lease(&self, token: LeaseToken) -> Result<(), String> {
        self.0.release_lease(token)
    }
    fn list_accounts(&self) -> Result<Vec<AccountRecord>, String> {
        self.0.list_accounts()
    }
}

// [missions.wait] [limit.other-client]
#[test]
fn a_login_that_joins_before_the_lease_is_looked_at_too() {
    use vapor_proto::home::{Effort, Family};
    let dir = tempfile::tempdir().unwrap();
    let all = &["low", "high", "max"][..];
    offers(
        dir.path(),
        &[
            ("codex:small", "sol", "gpt-6.2-sol", all),
            ("codex:free", "astra", "gpt-6.3-astra", all),
            ("codex:paid", "astra", "gpt-6.3-astra", all),
            ("claude:full", "opus", "claude-opus-5-6", all),
        ],
    );
    let mut full = login("claude:full", Some(10_000));
    full.provider = ProviderKind::Claude;
    let gets = |joins: AccountRecord, worker: bool, starts: bool| {
        let mut config = RunnerConfig::new(ProviderKind::Claude, "/work");
        config.worker = worker;
        let opus = vapor_proto::dispatch::Started::new(Family::Opus, Some(Effort::Max));
        config.started = Some((dir.path().to_owned(), opus));
        let pool = Joins(LocalPoolStore::in_memory(), Mutex::new(Some(joins)));
        pool.0.upsert_account(full.clone()).unwrap();
        let runner = PtySessionRunner::new(config, pool);
        let mut request = asks(&runner.config);
        let before = &mut Default::default();
        let lease = if starts {
            runner.acquire(request, None).unwrap()
        } else {
            request.exclude_accounts.push(full.id.clone());
            let replacement = Some((&full.id, before, false));
            runner.acquire(request, replacement).unwrap()
        };
        let held = runner.transport.0.snapshot().unwrap().leases.len();
        assert_eq!(held, usize::from(lease.is_some()));
        lease.map(|lease| lease.account_id.0)
    };
    let (paid, free) = (login("codex:paid", None), login("codex:free", Some(0)));
    let small = login("codex:small", Some(0));
    assert_eq!(gets(paid.clone(), true, true), None);
    let found = Some("codex:free".to_owned());
    assert_eq!(gets(free.clone(), true, true), found);
    assert_eq!(gets(small.clone(), false, true), None);
    // The person can name it.
    assert_eq!(gets(paid.clone(), false, true), None);
    // A move only goes where the list shows room, so it finds the new login when it looks again.
    for joins in [paid, free, small] {
        assert_eq!(gets(joins, true, false), None);
    }
}

// [limit.switch] The daemon reads a login that nobody has read yet when a session goes there.
#[test]
fn a_login_that_nobody_has_read_counts_as_a_subscription() {
    let goes = |shows: Option<u16>, worker: bool| {
        let read = Mutex::new(Some(login("codex:new", shows)));
        let pool = Joins(LocalPoolStore::in_memory(), read);
        let own = login("codex:own", Some(10_000));
        let mut new = login("codex:new", None);
        new.usage = None;
        for login in [own.clone(), new] {
            pool.0.upsert_account(login).unwrap();
        }
        let mut config = RunnerConfig::new(ProviderKind::Codex, "/work");
        config.worker = worker;
        let runner = PtySessionRunner::new(config, pool);
        let mut request = asks(&runner.config);
        request.exclude_accounts.push(own.id.clone());
        let before = &mut Default::default();
        let lease = runner.acquire(request, Some((&own.id, before, false)));
        let lease = lease.unwrap().map(|lease| lease.account_id.0);
        let held = runner.transport.0.snapshot().unwrap().leases.len();
        assert_eq!(held, usize::from(lease.is_some()));
        lease
    };
    assert_eq!(goes(Some(0), false).as_deref(), Some("codex:new"));
    assert_eq!(goes(Some(10_000), false), None, "it is full");
    assert_eq!(goes(None, false), None, "it is billed per token");
    assert_eq!(goes(Some(0), true), None, "a worker waits for the reading");
}

// [limit.other-client] The daemon reads the full logins of a client once more before a session
// leaves it.
#[test]
fn a_login_that_got_room_again_comes_before_another_client() {
    let back = Mutex::new(Some(login("codex:b", Some(0))));
    let pool = Joins(LocalPoolStore::in_memory(), back);
    let mut other = login("claude:c", Some(0));
    other.provider = ProviderKind::Claude;
    let full = ["codex:a", "codex:b"].map(|id| login(id, Some(10_000)));
    for login in full.into_iter().chain([other]) {
        pool.0.upsert_account(login).unwrap();
    }
    let config = RunnerConfig::new(ProviderKind::Codex, "/work");
    let runner = PtySessionRunner::new(config, pool);
    let mut request = asks(&runner.config);
    let own = AccountId("codex:a".into());
    request.exclude_accounts.push(own.clone());
    let before = &mut Default::default();
    let lease = runner.acquire(request, Some((&own, before, false)));
    assert_eq!(lease.unwrap().unwrap().account_id.0, "codex:b");
}

/// A pool in which another session comes to the second login between the list and the first
/// lease. It can also refuse that login whatever the session saw.
struct Crowd(LocalPoolStore, Mutex<u32>, bool);

impl PoolTransport for Crowd {
    fn acquire_lease(&self, _: AcquireLeaseRequest) -> Result<Option<vapor_proto::Lease>, String> {
        unreachable!()
    }
    fn acquire_next(
        &self,
        req: AcquireLeaseRequest,
        _: bool,
        saw: u32,
    ) -> Result<Option<vapor_proto::Lease>, String> {
        if !req.exclude_accounts.contains(&AccountId("codex:b".into())) {
            *self.1.lock().unwrap() = 1;
            if saw < 1 || self.2 {
                return Ok(None);
            }
        }
        self.0.acquire_lease(req)
    }
    fn renew_lease(&self, _: LeaseToken, _: u64) -> Result<bool, String> {
        unreachable!()
    }
    fn release_lease(&self, _: LeaseToken) -> Result<(), String> {
        unreachable!()
    }
    fn list_accounts(&self) -> Result<Vec<AccountRecord>, String> {
        let mut logins = self.0.list_accounts()?;
        let at_work = *self.1.lock().unwrap();
        let crowded = logins.iter_mut().find(|login| login.id.0 == "codex:b");
        vapor_providers::at_limit::Notes {
            at_work,
            reset: None,
        }
        .put_on(crowded.unwrap());
        Ok(logins)
    }
}

// [limit.switch] Several sessions reach their limit at once, and see the same logins.
#[test]
fn a_session_looks_again_when_another_one_was_faster() {
    let goes = |used: [u16; 2], refuses: bool| {
        let pool = Crowd(LocalPoolStore::in_memory(), Default::default(), refuses);
        let own = login("codex:a", Some(10_000));
        let others = [("codex:b", used[0]), ("codex:c", used[1])];
        let others = others.map(|(id, used)| login(id, Some(used)));
        for login in others.into_iter().chain([own.clone()]) {
            pool.0.upsert_account(login).unwrap();
        }
        let config = RunnerConfig::new(ProviderKind::Codex, "/work");
        let runner = PtySessionRunner::new(config, pool);
        let mut request = asks(&runner.config);
        request.exclude_accounts.push(own.id.clone());
        let before = &mut Default::default();
        let lease = runner.acquire(request, Some((&own.id, before, false)));
        lease.unwrap().unwrap().account_id.0
    };
    // There is room for both.
    assert_eq!(goes([6_000, 5_000], false), "codex:b");
    // The other session took what one can use there.
    assert_eq!(goes([8_800, 9_000], false), "codex:c");
    // The pool knows more about that login.
    assert_eq!(goes([6_000, 5_000], true), "codex:c");
}
