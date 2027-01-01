// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Claude is a stand-in here. The tests of `claude_reset.rs` read recorded pages.

use super::*;
use crate::home::needs;
use serde_json::Value;
use std::time::Instant;
use vapor_core::RoutingPolicy;
use vapor_proto::QuotaWindow;
use vapor_proto::home::{Given, Reply};
use vapor_providers::browser::BrowserTransport;

const ORG: &str = "11111111-2222-4333-8444-555555555555";

pub(super) fn login(org: String) -> Login {
    Login {
        org,
        payer: "work".into(),
    }
}

/// Takes the place of Vapor Browser and of Claude Code.
pub(super) struct StandIn {
    pub browser: BrowserFactory,
    pub reading: Arc<dyn Fn() -> (String, ClaudeUsageReport) + Send + Sync>,
}

/// The account on Claude's side.
struct Account {
    used: BasisPoints,
    resets: u64,
    /// When set, use Vapor Browser's HTTP client to find the profile.
    browser: Option<std::net::SocketAddr>,
    /// The only profile in Vapor Browser that is signed in.
    profile: &'static str,
    /// The rows of the list that have a button.
    offers: Vec<String>,
    /// A press is lost.
    ignores: bool,
    confirms: bool,
    offline: bool,
    /// Only the settings frame has loaded.
    changed: bool,
    disabled: bool,
    presses: usize,
    visits: usize,
    handoff: Option<Vec<String>>,
    reused: bool,
}

struct Browser {
    account: Arc<StdMutex<Account>>,
    now: StdMutex<Instant>,
}

impl BrowserTransport for Browser {
    fn now(&self) -> Instant {
        *lock(&self.now)
    }

    fn sleep(&self, duration: Duration) {
        *lock(&self.now) += duration;
    }

    fn list_connected_profiles(&self, until: Instant) -> Result<Vec<String>, String> {
        let (browser, profile) = {
            let account = lock(&self.account);
            if account.offline {
                return Err("Browser disconnected".into());
            }
            (account.browser, account.profile)
        };
        if let Some(address) = browser {
            let client = vapor_providers::browser::HttpBrowserClient::new(
                &format!("http://{address}"),
                None,
            );
            return client.list_connected_profiles(until);
        }
        Ok(vec![profile.into()])
    }

    fn open_tab(&self, url: &str, profile: &str, _: Instant) -> Result<String, String> {
        let mut account = lock(&self.account);
        account.visits += 1;
        if let Some(log) = &mut account.handoff {
            log.push(format!("open {profile} {url}"));
        }
        Ok(url.into())
    }

    fn eval_js(&self, url: &str, expression: &str, _: Instant) -> Result<Value, String> {
        let mut account = lock(&self.account);
        if !expression.ends_with("()") {
            account.presses += 1;
            if !account.ignores {
                account.used = BasisPoints::ZERO;
                account.offers.remove(0);
            }
            return Ok(Value::Bool(true));
        }
        let usage = url == USAGE_PAGE && !account.changed;
        // A disabled button still has a visible row, but no row Vapor can press.
        let list = if !usage {
            String::new()
        } else if account.offers.is_empty() {
            "No resets right now".to_owned()
        } else {
            account.offers.join(" ")
        };
        let page = serde_json::json!({
            "url": "https://claude.ai/new",
            "title": "New session - Claude",
            "text": format!("Settings Organization ID {ORG} {list}"),
            "disabled": usage && account.disabled,
            "rows": if usage && !account.disabled { account.offers.clone() } else { Vec::new() },
            "dialogs": if account.confirms && account.presses > 0 {
                vec!["Limits reset. Your weekly limits start fresh. Your week still resets Dec 28 at 7:00 PM."]
            } else {
                vec![]
            },
        });
        Ok(Value::String(page.to_string()))
    }

    fn close_tab(&self, tab: &str) {
        if let Some(log) = &mut lock(&self.account).handoff {
            log.push(format!("close {tab}"));
        }
    }

    fn present_sign_in(
        &self,
        tab: &str,
        _: &str,
        message: &str,
        _: bool,
        by: Instant,
    ) -> Result<Option<String>, vapor_providers::browser::SignInError> {
        use vapor_providers::browser::SignInError;
        if lock(&self.account).reused {
            return Err(SignInError::Gone);
        }
        self.show_window(tab, true, Some(message), by)
            .map_err(|_| SignInError::Unavailable)?;
        Ok(None)
    }

    fn show_window(
        &self,
        tab: &str,
        visible: bool,
        message: Option<&str>,
        _: Instant,
    ) -> Result<(), String> {
        let mut account = lock(&self.account);
        let log = account
            .handoff
            .as_mut()
            .expect("a look at the offers never shows a window");
        assert!(visible && message.unwrap().contains("Read again"));
        log.push(format!("show {tab}"));
        if account.offline {
            return Err("private browser detail".into());
        }
        Ok(())
    }
}

/// A row of the list on this machine's clock, such as "Weekly reset Expires Dec 24 at 11:59 PM
/// Reset for free".
fn row(ends: u64) -> String {
    let offset = utc_offset(ends);
    let date = day(ends, offset);
    let (date, month) = date.split_once(' ').unwrap();
    let minutes = ends.saturating_add_signed(offset.into()) / 60 % 1_440;
    let (hour, minute) = (minutes / 60, minutes % 60);
    let half = if hour < 12 { "AM" } else { "PM" };
    let hour = (hour + 11) % 12 + 1;
    format!("Weekly reset Expires {month} {date} at {hour}:{minute:02} {half} Reset for free")
}

/// One login, with a reset on offer for two more days.
struct Scene {
    state: DaemonState,
    id: AccountId,
    account: Arc<StdMutex<Account>>,
    ends: u64,
    _dir: tempfile::TempDir,
}

impl Scene {
    /// The week resets by itself in four days, and the pool knows how much of it is used.
    async fn new(used: u16) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let state = Some(dir.path().join("pool.json"));
        let state = DaemonState::new(RoutingPolicy::default(), state, None)
            .with_home_dir(dir.path().to_owned());
        let ends = (DaemonState::now_secs() + 2 * DAY) / 60 * 60;
        let account = Arc::new(StdMutex::new(Account {
            used: BasisPoints(used),
            resets: ends + 2 * DAY,
            browser: None,
            profile: "claude:work",
            offers: vec![row(ends)],
            ignores: false,
            confirms: false,
            offline: false,
            changed: false,
            disabled: false,
            presses: 0,
            visits: 0,
            handoff: None,
            reused: false,
        }));
        let (page, meter) = (Arc::clone(&account), Arc::clone(&account));
        *lock(&state.resets().stand_in) = Some(StandIn {
            browser: Arc::new(move || {
                Box::new(Browser {
                    account: Arc::clone(&page),
                    now: StdMutex::new(Instant::now()),
                })
            }),
            reading: Arc::new(move || (ORG.into(), reading(&lock(&meter)))),
        });
        let scene = Self {
            state,
            id: AccountId("claude:work".into()),
            account,
            ends,
            _dir: dir,
        };
        scene.read(1).await;
        scene
    }

    /// The pool takes a reading while this many sessions run on the login.
    async fn read(&self, sessions: u32) {
        let row = AccountRecord {
            facets: Default::default(),
            id: self.id.clone(),
            label: "work@example.test".into(),
            provider: ProviderKind::Claude,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: Some(reading(&lock(&self.account)).snapshot),
            active_sessions: sessions,
            active_frontier_sessions: 0,
            supports_images: true,
        };
        self.state.upsert_account(row).await.unwrap();
    }

    async fn turn_off_claims(&self) {
        use vapor_proto::settings::Setting::ClaimResets;
        crate::settings::set(&self.state, [(ClaimResets, false)].into(), false)
            .await
            .unwrap();
    }

    /// What follows a pass over the logins.
    async fn pass(&self) {
        self.state.look_after(&self.id, false, "").await;
    }

    /// Move the deadline back by the time between passes without waiting on the wall clock.
    async fn pass_after(&self, seconds: u64) {
        self.state.resets().note(&self.id, |seen| {
            seen.look = seen.look.saturating_sub(seconds);
        });
        self.pass().await;
    }

    fn attempt(&self, row: &AccountRecord, confirmed: bool) -> Attempt {
        Attempt {
            login: login(ORG.into()),
            before: row.usage.clone(),
            pressed_at: DaemonState::now_secs(),
            confirmed_at: confirmed.then(DaemonState::now_secs),
        }
    }

    async fn used(&self) -> u16 {
        let row = self.state.account(&self.id).await.unwrap();
        week(row.usage.as_ref(), DaemonState::now_secs()).used.0
    }

    /// Lets everything in the background end. The clock stands still, so this takes no time.
    async fn rest(&self) {
        for _ in 0..30 {
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    }

    fn presses(&self) -> usize {
        lock(&self.account).presses
    }

    fn change(&self, change: impl FnOnce(&mut Account)) {
        change(&mut lock(&self.account));
    }

    /// The words of what waits for the person, and the answers.
    fn items(&self) -> Vec<(String, Vec<String>)> {
        let items = needs::read(&self.state).into_iter().map(|need| {
            let Reply::One { answers } = need.reply else {
                panic!("no answers: {need:?}");
            };
            (need.text, answers.into_iter().map(|a| a.label).collect())
        });
        items.collect()
    }

    async fn answer(&self, action: &str) {
        let need = needs::read(&self.state).remove(0);
        let given = Given::One(action.into());
        let done = needs::answer(&self.state, need.id, need.seen, given).await;
        done.ok().unwrap();
    }

    fn until(&self) -> String {
        day_and_time(self.ends, utc_offset(self.ends))
    }
}

fn reading(account: &Account) -> ClaudeUsageReport {
    ClaudeUsageReport {
        snapshot: UsageSnapshot {
            observed_at_secs: DaemonState::now_secs(),
            five_hour: None,
            weekly: Some(QuotaWindow {
                used: account.used,
                resets_at_secs: Some(account.resets),
                window_secs: 7 * DAY,
            }),
            groups: Vec::new(),
            earned_reset_available: false,
        },
        fable_weekly: None,
        five_hour_limit_reset_offered: None,
        summary_windows: None,
        reset_meter_verified: true,
    }
}

// [limit.claim]
#[test]
fn a_reset_week_can_drift_by_at_most_a_minute_in_either_direction() {
    let end = Timestamp::from_millis(1_800_000_000_000);
    for (drift, same) in [(59_999, true), (60_000, true), (60_001, false)] {
        let later = Timestamp::from_millis(end.millis() + drift);
        assert_eq!(same_end(end, later), same);
        assert_eq!(same_end(later, end), same);
    }
}

// [limit.claim]
#[test]
fn a_reset_is_for_the_moment_before_the_limit_or_before_it_ends() {
    // Thursday, 17 December 2026, 3pm UTC.
    let now = 1_797_519_600;
    let due = |used, sessions, resets, ends: Option<u64>| {
        let week = QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs: Some(now + resets),
            window_secs: 7 * DAY,
        };
        let (claude, ends) = (ProviderKind::Claude, ends.map(|ends| now + ends));
        due(claude, &week, sessions, ends, now, |_| 0)
    };
    let (far, never) = (3 * DAY, None);
    assert!(!due(9_800, 1, far, never));
    assert!(due(9_900, 1, far, never));
    assert!(!due(9_600, 2, far, never));
    assert!(
        due(9_700, 2, far, never),
        "several sessions use it up sooner"
    );
    assert!(
        !due(10_000, 2, DAY, never),
        "the week starts over by itself"
    );
    // The offer ends at 5pm today.
    let soon = Some(2 * HOUR);
    assert!(due(3_400, 1, far, soon));
    assert!(!due(3_300, 1, far, soon), "too little comes back");
    assert!(!due(3_400, 1, HOUR, soon));
    assert!(!due(3_400, 1, far, Some(3 * HOUR)), "there is time left");
    // The offer ends within the hour.
    let last_hour = Some(HOUR - 600);
    assert!(due(1_000, 1, far, last_hour), "it would be lost");
    assert!(!due(0, 1, far, last_hour), "nothing comes back");
    assert!(
        !due(1_000, 1, far, Some(HOUR + 600)),
        "a session can need it"
    );

    let last = |hours| (last_call(now + hours * HOUR, |_| 0) - now) / HOUR;
    assert_eq!(last(8), 6, "11pm: 9pm");
    assert_eq!(last(10), 6, "1am: 9pm the day before");
    assert_eq!(last(18), 6, "9am: 9pm the day before");
    assert_eq!(last(20), 18, "11am: 9am");
    // Midnight in Tokyo.
    let tokyo = last_call(now + 2 * DAY, |_| 9 * 3_600);
    assert_eq!(tokyo, now + 2 * DAY - 3 * HOUR, "9pm there");
}

#[tokio::test(start_paused = true)]
async fn a_browser_that_starts_after_vapor_is_found_on_the_next_pass() {
    let scene = Scene::new(9_900).await;
    // Reserve the port, but leave it closed until the first pass has finished.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let address = socket.local_addr().unwrap();
    scene.change(|account| account.browser = Some(address));
    scene.pass().await;
    let items = scene.items();
    assert_eq!((scene.presses(), items.len()), (0, 1));
    assert!(items[0].0.contains("Vapor Browser isn't running"));

    // Another login already had an offer when its session reached the limit.
    let known = Scene::new(9_800).await;
    known.pass().await;
    known.change(|account| {
        account.used = BasisPoints::FULL;
        account.browser = Some(address);
    });
    known.read(1).await;
    known.state.look_after(&known.id, true, "").await;
    assert_eq!(known.presses(), 0);

    let listener = socket.listen(8).unwrap();
    let profiles = axum::routing::get(|| async {
        axum::Json(serde_json::json!({
            "ok": true, "data": {"profiles": [{"profile": "claude:work", "persisted": true}]}
        }))
    });
    let app = axum::Router::new().route("/profiles", profiles);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for login in [&scene, &known] {
        login.pass_after(3 * 60).await;
        login.rest().await;
        assert_eq!((login.presses(), login.used().await), (1, 0));
        assert!(login.items().is_empty());
    }
    server.abort();
}

#[tokio::test(start_paused = true)]
async fn a_page_without_an_offer_waits_an_hour() {
    let scene = Scene::new(9_900).await;
    scene.change(|account| account.offers.clear());
    scene.pass().await;
    scene.change(|account| account.offers.push(row(scene.ends)));
    scene.pass_after(HOUR - 3 * 60).await;
    assert_eq!(scene.presses(), 0);
    scene.pass_after(3 * 60).await;
    scene.rest().await;
    assert_eq!((scene.presses(), scene.used().await), (1, 0));
}

// [limit.claim]
#[tokio::test(start_paused = true)]
async fn vapor_uses_a_reset_just_before_the_limit() {
    let scene = Scene::new(9_800).await;
    scene.pass().await;
    scene.rest().await;
    assert_eq!(scene.presses(), 0);
    let login = crate::home::usage::read(&scene.state).logins.remove(0);
    let shown = (login.to_claim, login.claim_by, login.claims_itself);
    assert_eq!(shown, (1, Some(scene.ends), true));

    // The pool's number may be old, so Vapor reads the login again before it presses.
    scene.change(|account| account.used = BasisPoints(9_900));
    scene.read(1).await;
    scene.change(|account| account.used = BasisPoints(9_500));
    scene.pass().await;
    scene.rest().await;
    assert_eq!(scene.presses(), 0);

    scene.change(|account| account.used = BasisPoints(9_900));
    scene.pass().await;
    scene.rest().await;
    assert_eq!((scene.presses(), scene.used().await), (1, 0));
    scene.pass().await;
    let login = crate::home::usage::read(&scene.state).logins.remove(0);
    assert_eq!((login.to_claim, scene.items()), (0, vec![]));
}

#[tokio::test(start_paused = true)]
async fn a_claim_that_changes_nothing_is_said_once() {
    let scene = Scene::new(9_900).await;
    scene.change(|account| account.ignores = true);
    scene.pass().await;
    scene.rest().await;
    let words = format!(
        "The free reset of Claude work@example.test did nothing\nVapor pressed \"Reset for \
         free\", and the week isn't back. Vapor doesn't try again. Look at {USAGE_PAGE}."
    );
    let item = vec![(words, vec!["Dismiss".to_owned()])];
    for _ in 0..3 {
        assert_eq!((scene.presses(), scene.items()), (1, item.clone()));
        scene.pass().await;
        scene.rest().await;
    }
    scene.answer("dismiss").await;
    scene.pass().await;
    scene.rest().await;
    assert_eq!((scene.presses(), scene.items()), (1, vec![]));
    // Only the person can press again.
    let login = crate::home::usage::read(&scene.state).logins.remove(0);
    assert_eq!((login.to_claim, login.claims_itself), (1, false));
}

#[tokio::test(start_paused = true)]
async fn vapor_asks_about_a_login_that_it_may_not_use() {
    let held = "Vapor isn't using this login, so it leaves this to you.";
    let off = "Automatic claims are off, so Vapor leaves this to you.";
    for (why, answer, presses) in [
        (held, "approve", 1),
        (off, "approve", 1),
        (held, "dismiss", 0),
    ] {
        let scene = Scene::new(10_000).await;
        if why == held {
            let hold = scene.state.hold_account(&scene.id, "travel".into());
            hold.await.unwrap();
        } else {
            scene.turn_off_claims().await;
        }
        let until = scene.until();
        let words =
            format!("Claude work@example.test has a free reset until {until}. Claim it?\n{why}");
        let answers = vec!["Claim it".to_owned(), "Dismiss".to_owned()];
        for _ in 0..2 {
            scene.pass().await;
            scene.rest().await;
            let item = vec![(words.clone(), answers.clone())];
            assert_eq!((scene.presses(), scene.items()), (0, item));
        }
        scene.answer(answer).await;
        scene.rest().await;
        scene.pass().await;
        // [usage.actions] Claiming a reset gives an old paused login room again.
        // Resuming it is a separate choice.
        if why == held && presses == 1 {
            let items = scene.items();
            assert_eq!(items.len(), 1);
            assert!(items[0].0.contains("Resume this login?"));
            assert_eq!(items[0].1, ["Resume", "Dismiss"]);
            scene.answer("dismiss").await;
            scene.pass().await;
        }
        assert_eq!((scene.presses(), scene.items()), (presses, vec![]), "{why}");
        assert_eq!(scene.used().await == 0, presses == 1);
    }
}

#[tokio::test(start_paused = true)]
async fn words_that_vapor_doesnt_know_are_for_the_person() {
    let scene = Scene::new(9_900).await;
    scene.change(|account| {
        let row = &mut account.offers[0];
        *row = row.replace("Weekly reset", "Weekly reset $5");
    });
    scene.pass().await;
    scene.rest().await;
    let words = format!(
        "Claude work@example.test has a free reset until {}\nClaude's usage page has words that \
         Vapor doesn't know. You can claim it on {USAGE_PAGE}.",
        scene.until()
    );
    let item = vec![(words, vec!["Dismiss".to_owned()])];
    assert_eq!((scene.presses(), scene.items()), (0, item));
    scene.answer("dismiss").await;
    scene.pass().await;
    assert_eq!(scene.items(), vec![]);

    // Someone used it, so the question goes away.
    let scene = Scene::new(9_900).await;
    scene.turn_off_claims().await;
    scene.pass().await;
    assert_eq!(scene.items().len(), 1);
    scene.change(|account| account.offers.clear());
    scene.state.resets().look_again();
    scene.pass().await;
    assert_eq!(scene.items(), vec![]);
}

#[tokio::test(start_paused = true)]
async fn an_unpressed_offer_gets_another_look_before_it_expires() {
    for disabled in [true, false] {
        let scene = Scene::new(9_800).await;
        scene.pass().await;
        scene.change(|account| {
            account.disabled = disabled;
            account.changed = !disabled;
            account.used = BasisPoints(9_900);
        });
        scene.read(1).await;
        let start = DaemonState::now_secs();
        scene.pass().await;
        let notes = scene.state.resets();
        assert!(scene.items().is_empty());
        if !disabled {
            scene.pass().await;
            assert_eq!(scene.items().len(), 1);
        }
        let retry = notes.seen(&scene.id).look;
        assert!((start + 900..=DaemonState::now_secs() + 900).contains(&retry));
        scene.change(|account| {
            account.disabled = false;
            account.changed = false;
        });
        scene.pass().await;
        assert_eq!(scene.presses(), 0);
        // Reach the deadline without waiting on the wall clock.
        notes.note(&scene.id, |seen| seen.look = 0);
        scene.pass().await;
        scene.rest().await;
        assert_eq!(
            (scene.presses(), scene.items(), scene.used().await),
            (1, vec![], 0)
        );
    }
}

// [usage.actions] At a session limit, the settings frame can arrive before the list.
#[tokio::test(start_paused = true)]
async fn a_slow_page_at_the_limit_gets_another_look_soon() {
    let scene = Scene::new(9_800).await;
    scene.pass().await;
    scene.change(|account| {
        account.used = BasisPoints::FULL;
        account.changed = true;
    });
    scene.state.note_login_limit(&scene.id).await;
    scene.rest().await;
    assert_eq!((scene.presses(), scene.items()), (0, vec![]));

    scene.change(|account| account.changed = false);
    scene.read(1).await;
    scene.pass().await;
    scene.rest().await;
    assert_eq!(
        (scene.presses(), scene.items(), scene.used().await),
        (1, vec![], 0)
    );
}

#[tokio::test(start_paused = true)]
async fn a_session_cannot_press_between_scheduled_looks() {
    let scene = Scene::new(9_800).await;
    scene.pass().await;
    scene.change(|account| {
        account.used = BasisPoints::FULL;
        account.disabled = true;
    });
    let ask = || {
        scene
            .state
            .claim_reset(&scene.id, ClaimRequester::Unattended)
    };
    assert_eq!(ask().await.unwrap().status, ClaimResetStatus::NotClaimed);
    scene.change(|account| account.disabled = false);
    assert_eq!(ask().await.unwrap().status, ClaimResetStatus::NotClaimed);
    assert_eq!(scene.presses(), 0);
    scene.state.resets().note(&scene.id, |seen| seen.look = 0);
    assert_eq!(ask().await.unwrap().status, ClaimResetStatus::Submitted);
    scene.rest().await;
    assert_eq!(scene.presses(), 1);
}

// [limit.claim] [limit.wait]
/// By itself, Vapor keeps a reset on the last day of the week. A session that found no room
/// anywhere asks for it all the same.
#[tokio::test(start_paused = true)]
async fn a_session_at_its_limit_gets_a_reset_that_vapor_would_keep() {
    use ClaimResetStatus::{NotClaimed, Submitted};
    for (used, hours, answer) in [
        (10_000, 20, Submitted),
        (10_000, 1, NotClaimed),
        (8_000, 90, NotClaimed),
    ] {
        let scene = Scene::new(used).await;
        scene.change(|account| account.resets = DaemonState::now_secs() + hours * HOUR);
        scene.read(1).await;
        scene.pass().await;
        scene.rest().await;
        assert_eq!(scene.presses(), 0, "{used} used, {hours} hours left");
        let claim = scene
            .state
            .claim_reset(&scene.id, ClaimRequester::Unattended);
        assert_eq!(claim.await.unwrap().status, answer, "{hours} hours left");
        scene.rest().await;
        assert_eq!(scene.presses(), usize::from(answer == Submitted));
    }
}

#[test]
fn the_last_call_can_come_before_the_next_retry() {
    let end = 1_800_000_000;
    let last = last_call(end, utc_offset);
    assert_eq!(retry_at(last - 30, Some(end), TRY_AGAIN), last);
    assert_eq!(retry_at(last, Some(end), TRY_AGAIN), last + TRY_AGAIN);
}

// [limit.claim] [usage.actions]
/// A reset that nobody uses is lost, so in its last hour a small share is enough.
#[tokio::test(start_paused = true)]
async fn a_free_reset_is_used_before_it_is_lost() {
    for (used, minutes, presses) in [(1_000, 50, 1), (1_000, 70, 0), (0, 50, 0)] {
        let scene = Scene::new(used).await;
        let ends = (DaemonState::now_secs() + minutes * 60) / 60 * 60;
        scene.change(|account| account.offers = vec![row(ends)]);
        scene.pass().await;
        scene.rest().await;
        let seen = (scene.presses(), scene.items());
        assert_eq!(
            seen,
            (presses, vec![]),
            "{used} used, {minutes} minutes left"
        );
    }
}

// [limit.claim] [usage.actions] The button can be disabled from the first time Vapor sees it.
#[tokio::test(start_paused = true)]
async fn a_disabled_reset_gets_one_reminder_at_the_last_call() {
    let scene = Scene::new(4_000).await;
    let ends = (DaemonState::now_secs() + HOUR) / 60 * 60;
    scene.change(|account| {
        account.offers = vec![row(ends)];
        account.disabled = true;
    });
    let notes = scene.state.resets();
    scene.pass().await;
    let words = format!(
        "Claude work@example.test has a free reset until {}\nClaude isn't letting Vapor use the \
         reset yet. Check {USAGE_PAGE}.",
        day_and_time(ends, utc_offset(ends))
    );
    assert_eq!(scene.items(), [(words, vec!["Dismiss".to_owned()])]);
    let first = needs::read(&scene.state).remove(0).id;
    notes.note(&scene.id, |seen| seen.look = 0);
    scene.pass().await;
    assert_eq!(needs::read(&scene.state)[0].id, first);
    scene.answer("dismiss").await;
    notes.note(&scene.id, |seen| seen.look = 0);
    scene.pass().await;
    assert_eq!((scene.presses(), scene.items()), (0, vec![]));

    // Dismissing the reminder leaves automatic claims on.
    scene.change(|account| account.disabled = false);
    notes.note(&scene.id, |seen| seen.look = 0);
    scene.pass().await;
    scene.rest().await;
    assert_eq!((scene.presses(), scene.items()), (1, vec![]));
}

#[tokio::test(start_paused = true)]
async fn a_blocked_offer_needs_attention_only_from_last_call_until_expiry() {
    let scene = Scene::new(9_900).await;
    scene.change(|account| account.disabled = true);
    scene.pass().await;
    assert!(scene.items().is_empty());
    let login = scene.state.account(&scene.id).await.unwrap();
    let last = last_call(scene.ends, utc_offset);
    for (now, count) in [
        (last - 1, 0),
        (last, 1),
        (scene.ends - 1, 1),
        (scene.ends, 0),
    ] {
        scene.state.remind_blocked(&login, now);
        assert_eq!(scene.items().len(), count);
    }
    assert_eq!(scene.presses(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_button_disabled_during_a_claim_keeps_the_offers_deadline() {
    let scene = Scene::new(2_000).await;
    let ends = (DaemonState::now_secs() + 2 * HOUR) / 60 * 60;
    scene.change(|account| account.offers = vec![row(ends)]);
    scene.pass().await;
    assert!(scene.items().is_empty());

    // The session reaches its limit. This time the page omits the date.
    scene.change(|account| {
        account.used = BasisPoints::FULL;
        account.disabled = true;
        account.offers = vec!["Reset for free".into()];
    });
    scene.state.look_after(&scene.id, true, "").await;
    assert_eq!(scene.items().len(), 1);
    assert!(
        scene.items()[0]
            .0
            .contains(&day_and_time(ends, utc_offset(ends)))
    );
    scene.change(|account| {
        account.disabled = false;
        account.offers.clear();
    });
    scene.state.resets().note(&scene.id, |seen| seen.look = 0);
    scene.pass().await;
    assert_eq!((scene.presses(), scene.items()), (0, vec![]));
}

#[tokio::test(start_paused = true)]
async fn an_unfamiliar_button_gets_one_more_look_at_the_last_call() {
    let scene = Scene::new(9_900).await;
    scene.change(|account| account.offers[0].push_str(" $5"));
    scene.pass().await;
    let notes = scene.state.resets();
    assert_eq!(
        notes.seen(&scene.id).look,
        last_call(scene.ends, utc_offset)
    );
    assert_eq!((scene.items().len(), scene.presses()), (1, 0));
    scene.answer("dismiss").await;
    scene.change(|account| account.offers[0] = row(scene.ends));
    notes.look_again();
    scene.pass().await;
    assert_eq!((scene.items(), scene.presses()), (vec![], 0));
    notes.note(&scene.id, |seen| seen.look = 0);
    scene.pass().await;
    scene.rest().await;
    assert_eq!((scene.items(), scene.presses()), (vec![], 1));
}

// [limit.claim] A missed read is safe to repeat. A press with no reply is not.
#[tokio::test(start_paused = true)]
async fn a_missed_usage_page_gets_one_quiet_retry() {
    let scene = Scene::new(9_900).await;
    scene.change(|account| account.changed = true);
    scene.pass().await;
    assert_eq!((scene.presses(), scene.items()), (0, vec![]));
    assert!(!scene.state.reset_journal().exists());
    scene.change(|account| account.changed = false);
    scene.pass().await;
    scene.rest().await;
    assert_eq!((scene.presses(), scene.items()), (1, vec![]));
}

// [limit.claim] Each look succeeds, but both visits to claim fail before the press.
#[tokio::test(start_paused = true)]
async fn the_second_failed_claim_page_needs_the_person() {
    let scene = Scene::new(9_900).await;
    let account = Arc::clone(&scene.account);
    // The first read finds the offer and the second checks the week before pressing.
    scene.change(|account| account.changed = true);
    lock(&scene.state.resets().stand_in)
        .as_mut()
        .unwrap()
        .reading = Arc::new(move || {
        let mut account = lock(&account);
        account.changed = !account.changed;
        (ORG.into(), reading(&account))
    });
    scene.pass().await;
    assert_eq!((scene.presses(), scene.items().len()), (0, 0));
    scene.pass().await;
    assert_eq!((scene.presses(), scene.items().len()), (0, 1));
    assert!(!scene.state.reset_journal().exists());
}

// [limit.claim] Going offline must not open more tabs or turn one missed read into a request.
#[tokio::test(start_paused = true)]
async fn the_usage_page_waits_until_the_network_returns() {
    let scene = Scene::new(9_900).await;
    let network = scene.state.network();
    network.set_route(State::Offline);
    scene.pass().await;
    assert_eq!(lock(&scene.account).visits, 0);

    network.set_route(State::Unknown);
    scene.change(|account| account.changed = true);
    scene.pass().await;
    let visits = lock(&scene.account).visits;
    assert!(visits > 0);
    network.set_route(State::Offline);
    scene.change(|account| account.changed = false);
    for _ in 0..2 {
        scene.pass_after(TRY_AGAIN).await;
        assert_eq!(lock(&scene.account).visits, visits);
        assert_eq!((scene.presses(), scene.items()), (0, vec![]));
    }
    network.set_route(State::Online);
    scene.pass().await;
    scene.rest().await;
    assert_eq!((scene.presses(), scene.items()), (1, vec![]));
}

// [limit.claim] A session can ask about a known offer while the computer is offline.
#[tokio::test(start_paused = true)]
async fn a_known_offer_waits_for_a_connection_without_losing_the_persons_choice() {
    let scene = Scene::new(9_800).await;
    scene.pass().await;
    let visits = lock(&scene.account).visits;
    scene.change(|account| account.used = BasisPoints::FULL);
    scene.state.network().set_route(State::Offline);
    let answer = scene
        .state
        .claim_reset(&scene.id, ClaimRequester::Unattended)
        .await
        .unwrap();
    assert_eq!(answer.status, ClaimResetStatus::Unavailable);
    assert_eq!(lock(&scene.account).visits, visits);
    scene.turn_off_claims().await;
    scene.read(1).await;
    scene.state.network().set_route(State::Online);
    scene.pass().await;
    assert_eq!((scene.presses(), scene.items().len()), (0, 1));
    assert!(scene.items()[0].0.contains("Automatic claims are off"));
    scene.change(|account| account.changed = true);
    scene.state.resets().look_again();
    let request = scene.items();
    scene.pass().await;
    assert_eq!(scene.items(), request);
}

#[tokio::test(start_paused = true)]
async fn a_page_that_vapor_cant_read_matters_only_at_the_limit() {
    let scene = Scene::new(9_800).await;
    scene.state.network().set_route(State::Online);
    scene.change(|account| account.changed = true);
    scene.pass().await;
    scene.pass().await;
    assert_eq!(scene.items(), vec![]);
    scene.change(|account| account.used = BasisPoints(9_900));
    scene.read(1).await;
    scene.state.network().set_route(State::Offline);
    scene.pass().await;
    assert_eq!(scene.items(), vec![]);
    scene.state.network().set_route(State::Online);
    let words = format!(
        "Claude work@example.test may have a free reset\nClaude's usage page didn't load. \
         Look at {USAGE_PAGE}."
    );
    for _ in 0..2 {
        scene.pass().await;
        let item = vec![(words.clone(), vec!["Dismiss".to_owned()])];
        assert_eq!((scene.presses(), scene.items()), (0, item));
    }
    scene.answer("dismiss").await;
    scene.pass().await;
    assert_eq!(scene.items(), vec![]);
    lock(&scene.state.resets().logins).clear();
    scene.pass().await;
    scene.pass().await;
    assert_eq!(scene.items(), vec![]);
}

// The numbers of a pool can be minutes old when a session stops at a limit.
#[tokio::test(start_paused = true)]
async fn a_limit_in_a_session_uses_a_reset_if_the_week_is_what_ran_out() {
    for (used, presses) in [(10_000, 1), (6_000, 0)] {
        let scene = Scene::new(3_800).await;
        scene.pass().await;
        scene.change(|account| account.used = BasisPoints(used));
        scene.state.note_login_limit(&scene.id).await;
        scene.rest().await;
        assert_eq!(scene.presses(), presses, "{used}");
        let row = scene.state.account(&scene.id).await.unwrap();
        assert_eq!(row.readiness == AccountReadiness::Ready, presses == 1);
        assert_eq!(scene.items(), vec![]);
    }
}

// Claude can give everybody a reset between two looks.
#[tokio::test(start_paused = true)]
async fn a_limit_in_a_session_finds_a_reset_that_is_newer_than_the_last_look() {
    let scene = Scene::new(3_800).await;
    scene.change(|account| account.offers.clear());
    scene.pass().await;
    scene.change(|account| {
        account.offers.push(row(scene.ends));
        account.used = BasisPoints(10_000);
    });
    scene.state.note_login_limit(&scene.id).await;
    scene.rest().await;
    assert_eq!(scene.presses(), 1);
}

// The service can stop between the note and the press, for example for an update.
#[tokio::test(start_paused = true)]
async fn the_person_hears_of_a_claim_that_was_cut_off() {
    let scene = Scene::new(10_000).await;
    let note = serde_json::json!({"entries": [{
        "idempotency_key": "claude:work:1", "account_id": "claude:work",
        "claim_url": USAGE_PAGE, "status": "submitted",
        "recorded_at_secs": DaemonState::now_secs(), "ends": scene.ends,
    }]});
    std::fs::write(scene.state.reset_journal(), note.to_string()).unwrap();
    scene.pass().await;
    scene.rest().await;
    assert_eq!((scene.presses(), scene.items().len()), (0, 1));
}

#[tokio::test(start_paused = true)]
async fn only_an_unanswered_press_for_this_offer_needs_a_check_after_restart() {
    for (status, later, count) in [
        ("submitted", 0, 1),
        ("confirmed", 0, 0),
        ("submitted", DAY, 0),
    ] {
        let scene = Scene::new(10_000).await;
        let note = serde_json::json!({"entries": [{
            "idempotency_key": "claude:work:1", "account_id": "claude:work",
            "claim_url": USAGE_PAGE, "status": status,
            "recorded_at_secs": DaemonState::now_secs(), "ends": scene.ends + later,
        }]});
        std::fs::write(scene.state.reset_journal(), note.to_string()).unwrap();
        for _ in 0..2 {
            scene.pass().await;
            assert_eq!((scene.presses(), scene.items().len()), (0, count));
        }
        if count == 1 {
            let (words, actions) = scene.items().remove(0);
            assert!(words.contains("couldn't verify") && words.contains(USAGE_PAGE));
            assert_eq!(actions, ["Dismiss"]);
            scene.answer("dismiss").await;
            lock(&scene.state.resets().logins).clear();
            scene.pass().await;
            assert_eq!((scene.presses(), scene.items()), (0, vec![]));
        }
    }
}

// Vapor Browser is signed in to another account.
#[tokio::test(start_paused = true)]
async fn a_login_that_vapor_cant_look_at_is_said_at_the_limit() {
    let scene = Scene::new(9_900).await;
    let meter = Arc::clone(&scene.account);
    let other = "99999999-8888-4777-8666-555555555555";
    lock(&scene.state.resets().stand_in)
        .as_mut()
        .unwrap()
        .reading = Arc::new(move || (other.into(), reading(&lock(&meter))));
    scene.pass().await;
    let items = scene.items();
    assert_eq!(items.len(), 1, "{items:?}");
    assert!(items[0].0.contains("claude.ai"), "{items:?}");
    // [limit.claim] Signing in and finding no offer clears the old warning.
    let meter = Arc::clone(&scene.account);
    lock(&scene.state.resets().stand_in)
        .as_mut()
        .unwrap()
        .reading = Arc::new(move || (ORG.into(), reading(&lock(&meter))));
    scene.change(|account| account.offers.clear());
    scene.pass_after(HOUR).await;
    assert_eq!(scene.presses(), 0);
    assert!(scene.items().is_empty());
}

// Each member of an organization has limits and resets of their own.
#[tokio::test(start_paused = true)]
async fn the_profile_of_another_login_never_claims_for_this_one() {
    let scene = Scene::new(9_900).await;
    let mut colleague = scene.state.account(&scene.id).await.unwrap();
    colleague.id = AccountId("claude:colleague".into());
    let mut ledger = scene.state.ledger().write().await;
    ledger.upsert_account(colleague);
    drop(ledger);
    scene.change(|account| account.profile = "claude:colleague");
    scene.pass().await;
    scene.rest().await;
    assert_eq!(scene.presses(), 0);
    let words = &scene.items()[0].0;
    assert!(words.contains("isn't signed in to this login"), "{words}");
    let open = format!("vapor-browser login claude:work {USAGE_PAGE}");
    assert!(words.contains("claude:work"), "{words}");
    assert!(!words.contains("claude:colleague"), "{words}");
    assert!(words.contains("Read again"), "{words}");
    let claim = scene
        .state
        .claim_reset(&scene.id, ClaimRequester::Person)
        .await
        .unwrap();
    assert_eq!(claim.status, ClaimResetStatus::Unavailable);
    assert!(claim.reason.unwrap().contains(&open));
    assert_eq!(scene.presses(), 0);
}

#[test]
fn only_plain_profile_names_go_in_a_browser_command() {
    for name in [
        "someone",
        "claude:",
        "claude:line\nnext",
        "claude:work;echo",
        "claude:$(echo)",
    ] {
        let text = sign_in::instructions(&AccountId(name.into()));
        assert!(!text.contains("vapor-browser login"), "{text}");
        assert!(!text.contains(name), "{text}");
        assert!(text.contains(USAGE_PAGE));
    }
}

// [limit.claim] Opening a missing profile never approves a claim.
#[tokio::test(start_paused = true)]
async fn only_the_person_can_open_a_reset_sign_in_and_only_in_this_profile() {
    for (action, offline) in [("dismiss", false), ("open", false), ("open", true)] {
        let scene = Scene::new(9_900).await;
        scene.change(|account| account.profile = "default");
        scene.pass().await;
        assert_eq!(scene.items()[0].1, ["Open Claude", "Dismiss"]);
        assert_eq!(lock(&scene.account).visits, 0);
        scene.change(|account| {
            account.offline = offline;
            account.handoff = Some(Vec::new());
        });
        let need = needs::read(&scene.state).remove(0);
        let answer = |seen, action: &str| {
            needs::answer(
                &scene.state,
                need.id.clone(),
                seen,
                Given::One(action.into()),
            )
        };
        assert!(answer("0".into(), "open").await.is_err());
        let result = answer(need.seen.clone(), action).await;
        assert_eq!(result.is_err(), offline);
        let mut expected = vec![];
        if action != "dismiss" {
            let pending = needs::read(&scene.state).remove(0);
            assert_eq!((pending.id, pending.seen), (need.id, need.seen));
            expected.push(format!("open claude:work {USAGE_PAGE}"));
            expected.push(format!("show {USAGE_PAGE}"));
            if offline {
                expected.push(format!("close {USAGE_PAGE}"));
                let text = result.unwrap_err().1;
                assert!(text.contains("vapor-browser login claude:work"), "{text}");
                assert!(!text.contains("private browser detail"), "{text}");
            }
        } else {
            assert!(scene.items().is_empty());
        }
        assert_eq!(lock(&scene.account).handoff.take().unwrap(), expected);
        assert_eq!(scene.presses(), 0);
    }
}

// [queue.next] [limit.claim]
#[tokio::test(start_paused = true)]
async fn a_sign_in_for_a_reset_never_closes_a_reused_tab() {
    let scene = Scene::new(9_900).await;
    scene.change(|account| account.profile = "default");
    scene.pass().await;
    scene.change(|account| {
        account.handoff = Some(Vec::new());
        account.reused = true;
    });
    let need = needs::read(&scene.state).remove(0);
    assert!(
        needs::answer(&scene.state, need.id, need.seen, Given::One("open".into()))
            .await
            .is_err()
    );
    assert_eq!(
        lock(&scene.account).handoff.take().unwrap(),
        [format!("open claude:work {USAGE_PAGE}")]
    );
}

// [queue.next] [limit.claim]
#[tokio::test(start_paused = true)]
async fn a_sign_in_can_return_to_the_reset_page_without_starting_over() {
    let scene = Scene::new(9_900).await;
    scene.change(|account| account.profile = "default");
    scene.pass().await;
    scene.change(|account| account.handoff = Some(Vec::new()));
    let need = needs::read(&scene.state).remove(0);
    for _ in 0..2 {
        needs::answer(
            &scene.state,
            need.id.clone(),
            need.seen.clone(),
            Given::One("open".into()),
        )
        .await
        .unwrap();
    }
    assert_eq!(
        lock(&scene.account).handoff.take().unwrap(),
        [
            format!("open claude:work {USAGE_PAGE}"),
            format!("show {USAGE_PAGE}"),
            format!("show {USAGE_PAGE}"),
        ]
    );
    assert_eq!(scene.presses(), 0);
}

// [limit.claim] Opening the page is no answer to a later question about the same offer.
#[tokio::test(start_paused = true)]
async fn opening_an_offer_keeps_the_choice_to_claim_it() {
    let scene = Scene::new(9_900).await;
    let row = scene.state.account(&scene.id).await.unwrap();
    let ask_about = |why| {
        let end = Some(scene.ends);
        let question = ask(&row, end, why, DaemonState::now_secs());
        scene.state.ask_once(&key(ASK, &scene.id), end, question);
    };
    scene.change(|account| account.handoff = Some(Vec::new()));
    ask_about(Stop::Page(Problem::SignedOut));
    scene.answer("open").await;
    assert_eq!(scene.items()[0].1, ["Open Claude", "Dismiss"]);
    ask_about(Stop::Off);
    assert_eq!(scene.items()[0].1, ["Claim it", "Dismiss"]);
    assert_eq!(scene.presses(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_known_offer_needs_the_person_until_the_browser_returns() {
    let scene = Scene::new(9_800).await;
    scene.pass().await;
    scene.change(|account| {
        account.used = BasisPoints(9_900);
        account.offline = true;
    });
    scene.read(1).await;
    for _ in 0..2 {
        scene.pass().await;
        assert_eq!((scene.presses(), scene.items().len()), (0, 1));
        assert!(scene.items()[0].0.contains("Vapor Browser isn't running"));
        assert!(!crate::home::usage::read(&scene.state).logins[0].claims_itself);
    }
    scene.change(|account| account.offline = false);
    scene.state.resets().look_again();
    scene.pass().await;
    scene.rest().await;
    assert_eq!((scene.presses(), scene.items()), (1, vec![]));
}

// A restart of the service forgets what is only in memory.
#[tokio::test(start_paused = true)]
async fn a_dismissed_question_stays_away_after_a_restart() {
    let scene = Scene::new(10_000).await;
    let hold = scene.state.hold_account(&scene.id, "travel".into());
    hold.await.unwrap();
    scene.pass().await;
    assert_eq!(scene.items().len(), 1);
    scene.answer("dismiss").await;
    lock(&scene.state.resets().logins).clear();
    scene.pass().await;
    assert_eq!(scene.items(), vec![]);
}

#[tokio::test(start_paused = true)]
async fn dismissing_one_reset_leaves_the_next_one_for_the_person() {
    let scene = Scene::new(10_000).await;
    scene.turn_off_claims().await;
    scene.pass().await;
    scene.answer("dismiss").await;
    lock(&scene.state.resets().logins).clear();
    scene.pass().await;
    assert!(scene.items().is_empty());

    let later = scene.ends + DAY;
    scene.change(|account| account.offers = vec![row(later)]);
    scene.state.resets().look_again();
    scene.pass().await;
    let items = scene.items();
    assert_eq!((scene.presses(), items.len()), (0, 1));
    assert!(items[0].0.contains(&moment(later, DaemonState::now_secs())));
    assert_eq!(items[0].1, ["Claim it", "Dismiss"]);
}

// [limit.wait] An open session meter says nothing about the week.
#[tokio::test(start_paused = true)]
async fn only_a_verified_current_week_can_clear_the_limit() {
    let scene = Scene::new(10_000).await;
    scene.state.note_login_limit(&scene.id).await;
    let row = scene.state.account(&scene.id).await.unwrap();
    assert!(matches!(row.readiness, AccountReadiness::Limited { .. }));
    let mut report = reading(&lock(&scene.account));
    report.snapshot.five_hour = Some(QuotaWindow {
        used: BasisPoints::ZERO,
        resets_at_secs: Some(report.snapshot.observed_at_secs + HOUR),
        window_secs: 5 * HOUR,
    });
    let mut missing = report.clone();
    missing.snapshot.weekly = None;
    let mut expired = report.clone();
    expired.snapshot.weekly.as_mut().unwrap().resets_at_secs = Some(0);
    report.snapshot.weekly.as_mut().unwrap().used = BasisPoints::ZERO;
    report.reset_meter_verified = false;
    let mut stale = report.clone();
    stale.reset_meter_verified = true;
    stale.snapshot.observed_at_secs -= 60;
    let attempt = scene.attempt(&row, false);
    for reply in [missing, expired, report, stale] {
        lock(&scene.state.resets().stand_in)
            .as_mut()
            .unwrap()
            .reading = Arc::new(move || (ORG.into(), reply.clone()));
        scene.state.confirm(&row, &attempt, "").await;
        let after = scene.state.account(&scene.id).await.unwrap();
        assert_eq!(after.readiness, row.readiness);
        assert_eq!(after.usage, row.usage);
        assert_eq!(scene.items().len(), 1);
        assert!(!scene.items()[0].0.contains("did nothing"));
    }
}

/// What Claude Code 2.1.357 prints for a login that rested for five hours. It names no reset
/// time for a limit that isn't in use.
fn rested(account: &Account) -> ClaudeUsageReport {
    let date = day(account.resets, 0);
    let (date, month) = date.split_once(' ').unwrap();
    let minutes = account.resets / 60 % 1_440;
    let (hour, minute) = (minutes / 60, minutes % 60);
    let half = if hour < 12 { "am" } else { "pm" };
    let hour = (hour + 11) % 12 + 1;
    let result = format!(
        "You are currently using your subscription to power your Claude Code usage\n\n\
         Current session: 0% used\n\
         Current week (all models): {}% used · resets {month} {date} at {hour}:{minute:02}{half} (UTC)",
        account.used.0 / 100
    );
    let printed = serde_json::json!({
        "type": "result", "subtype": "success", "is_error": false, "num_turns": 0,
        "duration_api_ms": 0, "total_cost_usd": 0, "result": result,
    });
    let now = DaemonState::now_secs();
    let read = vapor_providers::claude_usage::parse_claude_usage_json(&printed.to_string(), now);
    read.unwrap()
}

/// A login at its weekly limit, which nobody has used for five hours.
async fn rested_scene() -> Scene {
    let scene = Scene::new(10_000).await;
    scene.state.note_login_limit(&scene.id).await;
    let account = Arc::clone(&scene.account);
    lock(&scene.state.resets().stand_in)
        .as_mut()
        .unwrap()
        .reading = Arc::new(move || (ORG.into(), rested(&lock(&account))));
    scene
}

// [limit.wait] A reset that worked frees the login, and nobody hears that it did nothing.
#[tokio::test(start_paused = true)]
async fn a_claim_on_a_rested_login_counts() {
    let scene = rested_scene().await;
    let claim = scene
        .state
        .claim_reset(&scene.id, ClaimRequester::Person)
        .await;
    assert_eq!(claim.unwrap().status, ClaimResetStatus::Submitted);
    scene.rest().await;
    assert_eq!((scene.presses(), scene.items()), (1, vec![]));
    let row = scene.state.account(&scene.id).await.unwrap();
    assert_eq!(row.readiness, AccountReadiness::Ready);
}

// A free reset often comes while the login has been at its limit since yesterday.
#[tokio::test(start_paused = true)]
async fn a_rested_login_at_its_limit_gets_its_reset_without_the_person() {
    let scene = rested_scene().await;
    scene.pass().await;
    scene.rest().await;
    assert_eq!((scene.presses(), scene.items()), (1, vec![]));
    assert_eq!(
        scene.state.account(&scene.id).await.unwrap().readiness,
        AccountReadiness::Ready
    );
}

// [limit.wait] A changed date alone proves nothing. The week may still end on Monday.
#[tokio::test(start_paused = true)]
async fn a_claim_counts_when_the_meter_that_ran_out_falls_by_five_points() {
    for (used, moved, proved) in [
        (0, None, true),
        (9_500, None, true),
        (9_500, Some(0), true),
        (9_500, Some(DAY), true),
        (9_501, Some(DAY), false),
        (9_501, Some(0), false),
        (9_900, Some(0), false),
        (9_900, Some(DAY), false),
    ] {
        let scene = rested_scene().await;
        let row = scene.state.account(&scene.id).await.unwrap();
        // With no receipt the reading alone must prove the reset.
        let attempt = scene.attempt(&row, false);
        let mut after = reading(&lock(&scene.account));
        let week = after.snapshot.weekly.as_mut().unwrap();
        week.used = BasisPoints(used);
        week.resets_at_secs = moved.map(|by| scene.ends + 2 * DAY + by);
        lock(&scene.state.resets().stand_in)
            .as_mut()
            .unwrap()
            .reading = Arc::new(move || (ORG.into(), after.clone()));
        scene.state.confirm(&row, &attempt, "").await;
        let current = scene.state.account(&scene.id).await.unwrap();
        assert_eq!(current.readiness == AccountReadiness::Ready, proved);
        assert_eq!(scene.used().await, if proved { used } else { 10_000 });
        assert_eq!(scene.items().is_empty(), proved);
        if !proved {
            // A receipt releases the login, but a small drop still cannot
            // tell us how much of the new week has been used.
            let confirmed = Attempt {
                confirmed_at: Some(attempt.pressed_at),
                ..attempt
            };
            scene.state.confirm(&row, &confirmed, "").await;
            let current = scene.state.account(&scene.id).await.unwrap();
            assert_eq!(current.readiness, AccountReadiness::Ready);
            assert!(current.usage.unwrap().weekly.is_none());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn only_a_receipt_lets_the_five_hours_prove_a_weekly_claim() {
    let scene = Scene::new(1_200).await;
    let mut row = scene.state.account(&scene.id).await.unwrap();
    row.usage.as_mut().unwrap().five_hour = Some(QuotaWindow {
        window_secs: 5 * HOUR,
        used: BasisPoints::FULL,
        resets_at_secs: Some(scene.ends - DAY),
    });
    scene.state.upsert_account(row).await.unwrap();
    scene.state.note_login_limit(&scene.id).await;
    let row = scene.state.account(&scene.id).await.unwrap();
    let attempt = scene.attempt(&row, false);
    let mut after = reading(&lock(&scene.account));
    after.snapshot.five_hour = row.usage.as_ref().unwrap().five_hour.clone();
    after.snapshot.five_hour.as_mut().unwrap().used = BasisPoints(9_500);
    lock(&scene.state.resets().stand_in)
        .as_mut()
        .unwrap()
        .reading = Arc::new(move || (ORG.into(), after.clone()));
    scene.state.confirm(&row, &attempt, "").await;
    assert_eq!(scene.state.account(&scene.id).await.unwrap(), row);
    assert!(scene.items()[0].0.contains("did nothing"));

    // With "Limits reset" from Claude, either window can show the drop.
    let attempt = Attempt {
        confirmed_at: Some(attempt.pressed_at),
        ..attempt
    };
    scene.state.confirm(&row, &attempt, "").await;
    let current = scene.state.account(&scene.id).await.unwrap();
    assert_eq!(current.readiness, AccountReadiness::Ready);
    assert_eq!(scene.used().await, 1_200);
    assert!(scene.items().is_empty());
}

// [limit.wait] A page that explicitly confirmed the reset releases waiters without a probe pass.
#[tokio::test(start_paused = true)]
async fn a_confirmed_reset_with_unreadable_meters_wakes_waiters() {
    let scene = rested_scene().await;
    scene.change(|account| account.confirms = true);
    let mut unreadable = reading(&lock(&scene.account));
    unreadable.reset_meter_verified = false;
    lock(&scene.state.resets().stand_in)
        .as_mut()
        .unwrap()
        .reading = Arc::new(move || (ORG.into(), unreadable.clone()));
    let mut events = scene.state.subscribe();
    scene
        .state
        .claim_reset(&scene.id, ClaimRequester::Person)
        .await
        .unwrap();
    scene.rest().await;
    let row = scene.state.account(&scene.id).await.unwrap();
    assert_eq!(row.readiness, AccountReadiness::Ready);
    let receipt = row.usage.as_ref().unwrap();
    assert!(receipt.weekly.is_none() && receipt.five_hour.is_none());
    assert!(vapor_core::ranking::is_account_eligible(
        &row,
        scene.state.host_id(),
        &[],
        false,
        DaemonState::now_secs()
    ));
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, PoolEvent::AccountUpdated(updated) if updated == row))
    );
    let message = "The reset was claimed. Vapor couldn't read the new numbers yet.";
    assert_eq!(scene.items()[0].0, message);
    scene.pass().await;
    assert_eq!(scene.items()[0].0, message);
    // The next reading decides, even when most of the week is already gone.
    scene.change(|account| account.used = BasisPoints(9_500));
    scene.read(1).await;
    scene.pass().await;
    assert!(scene.items().is_empty());
    assert_eq!(scene.presses(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_confirmation_cannot_release_another_login_or_organization() {
    let scene = rested_scene().await;
    let row = scene.state.account(&scene.id).await.unwrap();
    let mut attempt = scene.attempt(&row, true);
    scene.change(|account| {
        account.used = BasisPoints::ZERO;
        account.resets += DAY;
    });
    attempt.login.org = "other".into();
    scene.state.confirm(&row, &attempt, "").await;
    assert_eq!(
        scene.state.account(&scene.id).await.unwrap().readiness,
        row.readiness
    );
    attempt.login.org = ORG.into();
    attempt.login.payer = "somebody else".into();
    scene.state.confirm(&row, &attempt, "").await;
    assert_eq!(
        scene.state.account(&scene.id).await.unwrap().readiness,
        row.readiness
    );
    // The same ID can belong to another folder by now.
    attempt.login = login(ORG.into());
    let mut moved = row.clone();
    moved.config_dir = Some("/elsewhere".into());
    scene.state.ledger().write().await.upsert_account(moved);
    scene.state.confirm(&row, &attempt, "").await;
    assert_eq!(
        scene.state.account(&scene.id).await.unwrap().readiness,
        row.readiness
    );
    assert!(scene.items().is_empty());
}

// [usage.login] The reset worked and the login has its whole week again. Nobody has to look at
// a page, and the new numbers are there at once.
#[tokio::test(start_paused = true)]
async fn a_claimed_week_that_keeps_its_end_counts() {
    for confirms in [false, true] {
        let scene = Scene::new(10_000).await;
        scene.state.note_login_limit(&scene.id).await;
        scene.change(|account| account.confirms = confirms);
        scene.pass().await;
        scene.rest().await;
        let row = scene.state.account(&scene.id).await.unwrap();
        assert_eq!(scene.presses(), 1);
        assert_eq!(scene.items(), vec![], "the page answered: {confirms}");
        assert_eq!(row.readiness, AccountReadiness::Ready);
        let week = row.usage.unwrap().weekly.unwrap();
        assert_eq!(week.used, BasisPoints::ZERO);
        assert_eq!(week.resets_at_secs, Some(scene.ends + 2 * DAY));
    }
}

/// A login whose client also shows a five-hour meter. A weekly reset leaves that one alone.
fn with_five_hours(scene: &Scene, used: u16) {
    let account = Arc::clone(&scene.account);
    let resets = DaemonState::now_secs() + 3 * HOUR;
    lock(&scene.state.resets().stand_in)
        .as_mut()
        .unwrap()
        .reading = Arc::new(move || {
        let mut report = reading(&lock(&account));
        report.snapshot.five_hour = Some(QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs: Some(resets),
            window_secs: 5 * HOUR,
        });
        (ORG.into(), report)
    });
}

// [usage.login] Vapor presses "Weekly reset", so the week says whether that worked. The five
// hours can be fuller than the week, and they stay as they are.
#[tokio::test(start_paused = true)]
async fn a_weekly_reset_is_judged_by_the_week() {
    // Just before the limit, and at the last call for an offer that ends within the hour.
    for (five_hours, week, last_call, receipt) in [
        (10_000, 9_900, false, false),
        (9_800, 9_700, true, true),
        (6_000, 4_000, true, false),
    ] {
        let scene = Scene::new(week).await;
        scene.change(|account| account.confirms = receipt);
        if last_call {
            let ends = (DaemonState::now_secs() + HOUR) / 60 * 60;
            scene.change(|account| account.offers = vec![row(ends)]);
        }
        with_five_hours(&scene, five_hours);
        scene.pass().await;
        scene.rest().await;
        assert_eq!(
            (scene.presses(), scene.items(), scene.used().await),
            (1, vec![], 0),
            "five hours {five_hours}, week {week}"
        );
        let login = scene.state.account(&scene.id).await.unwrap();
        assert_eq!(
            login.usage.unwrap().five_hour.unwrap().used,
            BasisPoints(five_hours)
        );
    }
}

// [usage.login] Five hours that ran out by themselves say nothing about a claim.
#[tokio::test(start_paused = true)]
async fn five_hours_that_ended_by_themselves_prove_no_claim() {
    let scene = Scene::new(9_700).await;
    let mut row = scene.state.account(&scene.id).await.unwrap();
    row.usage.as_mut().unwrap().five_hour = Some(QuotaWindow {
        used: BasisPoints(9_900),
        resets_at_secs: Some(DaemonState::now_secs()),
        window_secs: 5 * HOUR,
    });
    scene.state.upsert_account(row.clone()).await.unwrap();
    let attempt = scene.attempt(&row, false);
    // The press was lost. The week stays where it was, and five new hours have begun.
    with_five_hours(&scene, 0);
    scene.state.confirm(&row, &attempt, "").await;
    let items = scene.items();
    assert!(
        items.iter().any(|(words, _)| words.contains("did nothing")),
        "{items:?}"
    );
    assert_eq!(scene.used().await, 9_700);
}

// [usage.login] Claude confirmed the reset but the meter still shows the old week.
#[tokio::test(start_paused = true)]
async fn a_late_meter_never_takes_back_what_claude_confirmed() {
    let scene = Scene::new(9_900).await;
    scene.state.note_login_limit(&scene.id).await;
    scene.change(|account| {
        account.confirms = true;
        account.ignores = true;
    });
    let mut events = scene.state.subscribe();
    scene.pass().await;
    // The waiting session can return before the first scheduled retry.
    let login = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let PoolEvent::AccountUpdated(login) = events.recv().await.unwrap()
                && login.id == scene.id
                && login.readiness == AccountReadiness::Ready
            {
                break login;
            }
        }
    })
    .await
    .expect("the receipt should wake waiting sessions");
    assert!(login.usage.unwrap().weekly.is_none());
    scene.rest().await;
    assert_eq!(scene.presses(), 1);
    let message = "The reset was claimed. Vapor couldn't read the new numbers yet.";
    assert_eq!(
        scene.items(),
        [(message.to_owned(), vec!["Dismiss".to_owned()])]
    );

    scene.change(|account| account.used = BasisPoints(300));
    scene.read(1).await;
    scene.pass().await;
    assert_eq!(
        (scene.presses(), scene.items(), scene.used().await),
        (1, vec![], 300)
    );
}

/// What the daemon notes when a session of the login stops at a limit.
fn a_session_stops(state: &DaemonState, id: &AccountId) {
    let now = DaemonState::now_secs();
    let mut ledger = state.ledger().try_write().unwrap();
    ledger.note_account_limit(id, now + HOUR, now).unwrap();
}

// [usage.login] Vapor claims just before the limit, and the sessions go on meanwhile. One that
// stops during the claim gets the new week like the others.
#[tokio::test(start_paused = true)]
async fn a_limit_reached_during_the_claim_ends_with_it() {
    let scene = Scene::new(9_800).await;
    scene.pass().await;
    scene.change(|account| account.used = BasisPoints(9_900));
    let (state, id) = (scene.state.clone(), scene.id.clone());
    let account = Arc::clone(&scene.account);
    let stopped = std::sync::atomic::AtomicBool::new(false);
    lock(&scene.state.resets().stand_in)
        .as_mut()
        .unwrap()
        .reading = Arc::new(move || {
        // The claim reads the login once more before it opens the page.
        if !stopped.swap(true, std::sync::atomic::Ordering::SeqCst) {
            a_session_stops(&state, &id);
        }
        (ORG.into(), reading(&lock(&account)))
    });
    let claim = scene
        .state
        .claim_reset(&scene.id, ClaimRequester::Unattended)
        .await
        .unwrap();
    assert_eq!(claim.status, ClaimResetStatus::Submitted);
    scene.rest().await;
    *lock(&scene.state.resets().stand_in) = None;
    assert_eq!((scene.presses(), scene.items()), (1, vec![]));
    let row = scene.state.account(&scene.id).await.unwrap();
    assert_eq!(row.readiness, AccountReadiness::Ready);
}

// [limit.wait] The page confirmed the reset, and Claude Code says nothing about the week. What the
// pool's own look has found since then stays.
#[tokio::test(start_paused = true)]
async fn a_receipt_leaves_the_numbers_that_the_pool_read_after_it() {
    let scene = rested_scene().await;
    let row = scene.state.account(&scene.id).await.unwrap();
    let attempt = scene.attempt(&row, true);
    let mut unreadable = reading(&lock(&scene.account));
    unreadable.reset_meter_verified = false;
    lock(&scene.state.resets().stand_in)
        .as_mut()
        .unwrap()
        .reading = Arc::new(move || (ORG.into(), unreadable.clone()));
    scene.change(|account| account.used = BasisPoints(100));
    let new = reading(&lock(&scene.account)).snapshot;
    {
        let mut pool = scene.state.ledger().write().await;
        pool.update_account_usage(&scene.id, new).unwrap();
        pool.confirm_account_quota_reset(&scene.id).unwrap();
    }
    scene.state.confirm(&row, &attempt, "").await;
    assert_eq!(scene.used().await, 100);
    assert!(scene.items().is_empty());
}

// [limit.wait] Claude has given the week back. Whatever changed on the login since the press, it
// has its new week, and the session can stay.
#[tokio::test(start_paused = true)]
async fn a_claim_counts_whatever_happened_to_the_login_meanwhile() {
    type Meanwhile = fn(&mut vapor_core::PoolLedger, &AccountRecord, u64);
    let meanwhile: [(&str, Meanwhile); 4] = [
        ("a limit, and the old week read again", |pool, row, now| {
            let mut old = row.usage.clone().unwrap();
            old.weekly.as_mut().unwrap().used = BasisPoints::FULL;
            pool.update_account_usage(&row.id, old).unwrap();
            pool.note_account_limit(&row.id, now + HOUR, now).unwrap();
        }),
        ("the old week read again, and full", |pool, row, now| {
            let mut old = row.usage.clone().unwrap();
            old.weekly.as_mut().unwrap().used = BasisPoints::FULL;
            pool.update_account_usage(&row.id, old).unwrap();
            assert!(pool.sync_meter_readiness(&row.id, now));
        }),
        ("another name", |pool, row, _| {
            let label = "Work".into();
            pool.upsert_account(AccountRecord {
                label,
                ..row.clone()
            });
        }),
        ("a look at its sign-in", |pool, row, _| {
            pool.observe_account_readiness(&row.id, AccountReadiness::Ready)
                .unwrap();
        }),
    ];
    for receipt in [true, false] {
        for (what, happens) in meanwhile {
            let scene = Scene::new(9_900).await;
            let row = scene.state.account(&scene.id).await.unwrap();
            let attempt = scene.attempt(&row, receipt);
            {
                let mut pool = scene.state.ledger().write().await;
                happens(&mut pool, &row, DaemonState::now_secs());
            }
            scene.change(|account| account.used = BasisPoints::ZERO);
            scene.state.confirm(&row, &attempt, "").await;
            let after = scene.state.account(&scene.id).await.unwrap();
            assert_eq!(after.readiness, AccountReadiness::Ready, "{what}");
            assert_eq!(scene.used().await, 0, "{what}");
            assert!(scene.items().is_empty(), "{what}");
        }
    }
}

// [usage.login] The person hears of a press that did nothing, whatever a session did meanwhile.
#[tokio::test(start_paused = true)]
async fn a_claim_that_did_nothing_is_said_after_a_limit_too() {
    let scene = Scene::new(9_900).await;
    let row = scene.state.account(&scene.id).await.unwrap();
    let attempt = scene.attempt(&row, false);
    a_session_stops(&scene.state, &scene.id);
    scene.state.confirm(&row, &attempt, "").await;
    let items = scene.items();
    assert!(
        items.iter().any(|(words, _)| words.contains("did nothing")),
        "{items:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_claim_waiting_for_the_meter_respects_a_change_of_mind() {
    let scene = Scene::new(9_800).await;
    scene.pass().await;
    scene.change(|account| account.used = BasisPoints::FULL);
    let file = scene
        .state
        .effective_home_dir()
        .join(vapor_proto::settings::Saved::FILE);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let meter = Arc::clone(&scene.account);
    lock(&scene.state.resets().stand_in)
        .as_mut()
        .unwrap()
        .reading = Arc::new(move || {
        std::fs::write(&file, r#"{"claim-resets":false}"#).unwrap();
        (ORG.into(), reading(&lock(&meter)))
    });
    let answer = scene
        .state
        .claim_reset(&scene.id, ClaimRequester::Unattended)
        .await
        .unwrap();
    assert_eq!(answer.status, ClaimResetStatus::NotClaimed);
    assert_eq!(answer.reason, Some(format!("{}.", Stop::Off)));
    assert_eq!(scene.presses(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_person_claims_when_they_like() {
    let scene = Scene::new(4_000).await;
    let claim = || scene.state.claim_reset(&scene.id, ClaimRequester::Person);
    assert_eq!(claim().await.unwrap().status, ClaimResetStatus::Submitted);
    scene.rest().await;
    assert_eq!((scene.presses(), scene.used().await), (1, 0));
    let none = claim().await.unwrap();
    assert_eq!(none.status, ClaimResetStatus::NotOffered);
    assert_eq!(none.claim_url.as_deref(), Some(USAGE_PAGE));

    // Without a browser, there is still an address.
    *lock(&scene.state.resets().stand_in) = None;
    let none = claim().await.unwrap();
    assert_eq!(none.status, ClaimResetStatus::Unavailable);
    assert_eq!(none.reason.as_deref(), Some("Vapor Browser isn't running."));
}

// [limit.wait] A session hears which reset Vapor may claim, and since when a claim runs. It
// hears of one until the numbers are in, or until nothing came of it.
#[tokio::test(start_paused = true)]
async fn sessions_hear_of_a_free_reset_and_of_its_claim() {
    use vapor_core::order::FreeReset;
    let scene = Scene::new(9_800).await;
    let hears = async || {
        let row = scene.state.local_snapshot().await.accounts.remove(0);
        vapor_providers::at_limit::Notes::of(&row).reset
    };
    assert_eq!(hears().await, None, "Vapor hasn't looked for offers yet");
    scene.pass().await;
    let offer = FreeReset {
        ends: Some(scene.ends),
        claimed_at: None,
    };
    assert_eq!(hears().await, Some(offer));

    // Claude may take a while to count the press, or never do.
    scene.change(|account| (account.used, account.ignores) = (BasisPoints(9_900), true));
    let row = scene.state.account(&scene.id).await.unwrap();
    let claimed = scene
        .state
        .claim_claude_reset(row, ClaimRequester::Unattended, TURN_WITHIN);
    assert_eq!(claimed.await.status, ClaimResetStatus::Submitted);
    let runs = hears().await.expect("the claim is under way");
    let since = runs.claimed_at.unwrap();
    assert!(since <= DaemonState::now_secs());
    // A second claim doesn't end the first one's wait.
    drop(scene.state.claiming(&scene.id));
    assert_eq!(hears().await, Some(runs));
    scene.rest().await;
    assert_eq!(scene.presses(), 1);
    assert_eq!(hears().await, None, "the only offer is used up");

    let scene = Scene::new(9_800).await;
    scene.pass().await;
    scene.turn_off_claims().await;
    let row = scene.state.local_snapshot().await.accounts.remove(0);
    assert_eq!(vapor_providers::at_limit::Notes::of(&row).reset, None);
}
