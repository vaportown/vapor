// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The pages are recorded ones with other accounts and dates.

use super::*;
use proptest::prelude::*;

const ORG: &str = "11111111-2222-4333-8444-555555555555";
const OTHER: &str = "99999999-8888-4777-8666-555555555555";
/// The account page doesn't load.
const SLOW: &str = "";
/// It has changed, and doesn't say whose it is.
const CHANGED: &str = "?";

const ROW: &str = "Weekly reset Expires Dec 24 at 11:59 PM PST Reset for free";
const CARD: &str = "2x usage and a free reset As a holiday gift, you get up to 2x usage until \
    Jan 3 at 4 PM PT, plus a limit reset to use by Dec 24 at 11:59 PM PST. Usage limits and \
    terms apply. Reset for free";
const WEEK: &str = "This week 2x Resets Monday 7:00 PM 2x usage until Jan 3 Now: day 2 of 7";
const COVERS: &str = "Usage we’re covering for you Holiday usage Ends Jan 3 2x as far Limit resets";
const NONE: &str = "No resets right now When you get one, it shows up here with its expiry date. \
    Usage credits Available for any task. $0 Turn on usage credits to keep using Claude if you \
    hit a plan limit. Learn more Buy usage credits · Up to 20% off";
const DONE: &str = "Limits reset. Your weekly limits start fresh. Your week still resets Dec 28 \
    at 7:00 PM.";

/// Noon on 22 December in California.
fn now() -> u64 {
    at(2026, 12, 22, 20 * HOUR)
}

/// 11:59pm on 24 December there.
fn ends() -> u64 {
    at(2026, 12, 25, 7 * HOUR + 59 * 60)
}

fn at(year: i64, month: u32, day: u32, time: u64) -> u64 {
    days_from_civil(year, month, day).cast_unsigned() * DAY + time
}

fn california(at_secs: u64) -> i32 {
    let summer = at(2027, 3, 14, 10 * HOUR)..at(2027, 11, 7, 9 * HOUR);
    if summer.contains(&at_secs) {
        -7 * 3_600
    } else {
        -8 * 3_600
    }
}

/// Vapor Browser with recorded pages. Its clock moves only while Vapor sleeps.
struct Fake {
    now: Mutex<Instant>,
    /// Each profile, and who is signed in there.
    profiles: Vec<(&'static str, Option<&'static str>)>,
    rows: Mutex<Vec<String>>,
    /// The button is gone when Vapor presses it.
    refuses: bool,
    /// What Claude says after a press.
    answer: &'static str,
    notice: &'static str,
    /// The usage page has changed, and the list isn't on it.
    changed: bool,
    journal: Option<std::path::PathBuf>,
    log: Mutex<Vec<String>>,
    open: Mutex<usize>,
}

impl Fake {
    fn new(rows: &[&str]) -> Self {
        Self {
            now: Mutex::new(Instant::now()),
            profiles: vec![("claude:a", Some(ORG))],
            rows: Mutex::new(rows.iter().map(|row| (*row).to_owned()).collect()),
            refuses: false,
            answer: DONE,
            notice: "",
            changed: false,
            journal: None,
            log: Mutex::default(),
            open: Mutex::default(),
        }
    }

    /// The pages that were opened and the rows that were pressed since the last call.
    fn log(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }

    fn page(&self, tab: &str) -> Value {
        let (page, profile) = tab.split_once(' ').unwrap();
        let mut signed_in = self.profiles.iter().filter(|(name, _)| *name == profile);
        let Some(org) = signed_in.next().unwrap().1 else {
            return json!({
                "url": "https://claude.ai/login",
                "title": "Sign in or create an account | Claude.ai",
                "text": "", "rows": [], "dialogs": [],
            });
        };
        let menu = "Settings Account Billing Usage Appearance Privacy Plugins Code Settings";
        let rows = self.rows.lock().unwrap().clone();
        let text = match (page, rows.is_empty()) {
            ("account", _) if org == SLOW => String::new(),
            ("account", _) => format!(
                "{menu} Account Profile Profile photo B Full name Organization ID {org} Two-step \
                 verification"
            ),
            _ if self.changed => format!("{menu} Usage Plan and credits 97%"),
            (_, true) => format!("{menu} Usage Your usage Ultra {WEEK} 0% {COVERS} {NONE}"),
            (_, false) => format!(
                "{menu} Usage Your usage Ultra {CARD} {WEEK} 97% {COVERS} {}",
                rows.join(" ")
            ),
        };
        let pressed = self
            .log
            .lock()
            .unwrap()
            .iter()
            .any(|did| did.starts_with("press"));
        let dialogs: Vec<_> = pressed.then_some(self.answer).into_iter().collect();
        json!({
            "url": "https://claude.ai/new",
            "title": "New session - Claude",
            "text": format!("{text} {}", self.notice),
            "rows": if page == "usage" && !self.changed { rows } else { Vec::new() },
            "dialogs": dialogs,
        })
    }
}

impl BrowserTransport for Fake {
    fn now(&self) -> Instant {
        *self.now.lock().unwrap()
    }

    fn sleep(&self, duration: Duration) {
        *self.now.lock().unwrap() += duration;
    }

    fn list_connected_profiles(&self, _: Instant) -> Result<Vec<String>, String> {
        if self.profiles.is_empty() {
            return Err("nobody listens".into());
        }
        Ok(self
            .profiles
            .iter()
            .map(|(name, _)| (*name).into())
            .collect())
    }

    fn open_tab(&self, url: &str, profile: &str, _: Instant) -> Result<String, String> {
        let page = url.strip_prefix("https://claude.ai/settings/").unwrap();
        let tab = format!("{page} {profile}");
        self.log.lock().unwrap().push(tab.clone());
        *self.open.lock().unwrap() += 1;
        Ok(tab)
    }

    fn eval_js(&self, tab: &str, expression: &str, _: Instant) -> Result<Value, String> {
        let (_, row) = expression.rsplit_once(")(").unwrap();
        let row = row.strip_suffix(')').unwrap();
        if row.is_empty() {
            return Ok(Value::String(self.page(tab).to_string()));
        }
        if let Some(journal) = &self.journal {
            let noted = fs::read_to_string(journal).unwrap();
            assert!(
                noted.contains("submitted"),
                "nothing was written before the press"
            );
        }
        if self.refuses {
            return Ok(Value::Bool(false));
        }
        let row: String = serde_json::from_str(row).unwrap();
        self.log.lock().unwrap().push(format!("press {row}"));
        self.rows.lock().unwrap().clear();
        Ok(Value::Bool(true))
    }

    fn close_tab(&self, _: &str) {
        *self.open.lock().unwrap() -= 1;
    }

    fn show_window(&self, _: &str, _: bool, _: Option<&str>, _: Instant) -> Result<(), String> {
        panic!("a look at the offers never shows a window");
    }
}

/// One folder for the journal, and what Vapor knows about the profiles.
struct Scene {
    dir: tempfile::TempDir,
    seats: Mutex<Seats>,
}

impl Scene {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            seats: Mutex::default(),
        }
    }

    fn journal(&self) -> std::path::PathBuf {
        self.dir.path().join("claude-resets.json")
    }

    fn visit<'a>(&'a self, browser: &'a Fake, now: u64) -> Visit<'a> {
        Visit {
            browser,
            login: "claude:a",
            others: &[],
            org: ORG,
            seats: &self.seats,
            now,
            utc_offset: california,
            until: browser.now() + Duration::from_secs(120),
        }
    }

    /// Claims the offer that ends at [`ends`].
    fn claim(&self, browser: &Fake, now: u64, by: ClaimRequester) -> Result<Offer, Problem> {
        self.claim_until(Some(ends()), browser, now, by)
    }

    fn claim_until(
        &self,
        ends: Option<u64>,
        browser: &Fake,
        now: u64,
        by: ClaimRequester,
    ) -> Result<Offer, Problem> {
        let visit = self.visit(browser, now);
        let answer = visit.claim(&self.journal(), Some(ends), by, None);
        assert_eq!(*browser.open.lock().unwrap(), 0, "a tab stayed open");
        answer.map(|claim| claim.offer)
    }
}

const fn known(ends: u64) -> Offer {
    Offer {
        ends: Some(ends),
        known: true,
    }
}

#[test]
fn the_list_says_until_when_a_reset_is_there() {
    let scene = Scene::new();
    let look = |rows: &[&str]| scene.visit(&Fake::new(rows), now()).look();
    // The card above the list is about the same reset.
    assert_eq!(look(&[CARD, ROW]), Ok(vec![known(ends())]));
    let next = "Weekly reset Expires Jan 3 at 4 PM PST Reset for free";
    let january = known(at(2027, 1, 4, 0));
    assert_eq!(look(&[next, CARD, ROW]), Ok(vec![known(ends()), january]));
    assert_eq!(look(&[]), Ok(vec![]));
    let over = "Weekly reset Expires Dec 22 at 11:59 AM PST Reset for free";
    assert_eq!(look(&[over]), Ok(vec![]));
}

// Exercise the actual reader on a local page with the Linux runner's Chrome.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "starts Chrome (scripts/long-tests.sh)"]
fn the_reset_reader_keeps_the_screen_reader_text_for_the_parser() {
    let chrome = Path::new("/usr/bin/google-chrome");
    if !chrome.is_file() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let page = dir.path().join("usage.html");
    let title = ROW.strip_suffix(" Reset for free").unwrap();
    let html = format!(
        r#"<!doctype html><body><div role="dialog">Settings
        <div>{title} <button>Reset for free<span style="position:absolute;width:1px;height:1px;overflow:hidden;clip:rect(0,0,0,0)">Weekly reset</span></button></div>
        <div>{title} <button aria-label="Reset for free Weekly reset">Reset for free</button></div>
        <div>{title} <button>Reset for free Weekly reset $5</button></div>
        <div>{title} <button>Reset for free 5-hour reset</button></div>
        <div>{title} <button disabled>Reset for free</button></div>
        <div>{title} <button aria-disabled="true">Reset for free</button></div>
        </div><script>
        const page = JSON.parse(({PAGE_JS})());
        document.body.textContent = JSON.stringify(page.disabled && page.rows);
        </script>"#
    );
    fs::write(&page, html).unwrap();
    let output = std::process::Command::new(chrome)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir.path())
        .arg(format!("--user-data-dir={}", dir.path().display()))
        .args([
            "--headless",
            "--no-first-run",
            "--disable-background-networking",
            "--host-resolver-rules=MAP * ~NOTFOUND",
            "--dump-dom",
        ])
        .arg(format!("file://{}", page.display()))
        .output()
        .unwrap();
    assert!(output.status.success());
    let dom = String::from_utf8(output.stdout).unwrap();
    let body = dom
        .split_once("<body>")
        .unwrap()
        .1
        .split_once("</body>")
        .unwrap()
        .0;
    let rows: [String; 4] = serde_json::from_str(body).unwrap();
    assert_eq!(
        rows,
        [
            format!("{ROW} Weekly reset"),
            ROW.to_owned(),
            format!("{ROW} Weekly reset $5"),
            format!("{ROW} 5-hour reset")
        ]
    );
    assert_eq!(
        rows.map(|row| offer(&row, now(), california).known),
        [true, true, false, false]
    );
}

// [limit.claim]
#[test]
fn an_offer_with_other_words_is_for_the_person() {
    let read = |row| offer(row, now(), california);
    let person = |ends| Offer { ends, known: false };
    assert_eq!(read(CARD), person(Some(ends())));
    let end = Some(ends());
    for (row, end) in [
        (
            "Weekly reset $5 Expires Dec 24 at 11:59 PM PST Reset for free",
            end,
        ),
        (
            "Weekly reset Expires Dec 24 at 11:59 PM PST Uses your saved card Reset for free",
            end,
        ),
        (
            "5-hour reset Expires Dec 24 at 11:59 PM PST Reset for free",
            end,
        ),
        (
            "Weekly reset Expires Dec 24 at 11:59 PM PST Reset for free Weekly reset $5",
            end,
        ),
        (
            "Weekly reset Expires Dec 24 at 11:59 PM PST Reset for free 5-hour reset",
            end,
        ),
        (
            "Weekly reset Expires Dec 24 at 11:59 PM PST Reset for free Weekly reset now",
            end,
        ),
        ("Weekly reset Expires tomorrow Reset for free", None),
        ("Weekly reset Expires Dec 32 Reset for free", None),
        ("Reset for free", None),
    ] {
        assert_eq!(read(row), person(end), "{row}");
        let (scene, browser) = (Scene::new(), Fake::new(&[row]));
        let claimed = scene.claim_until(end, &browser, now(), ClaimRequester::Person);
        assert_eq!(claimed, Err(Problem::OtherWords), "{row}");
        assert_eq!(
            browser.log(),
            ["account claude:a", "usage claude:a"],
            "{row}"
        );
    }
}

#[test]
fn a_date_is_the_nearest_one_on_the_readers_clock() {
    let read = |says: &str, now| {
        let mut words = says.split(' ').peekable();
        let ends = moment(&mut words, now, california);
        ends.filter(|_| words.next().is_none())
    };
    assert_eq!(read("Dec 24 at 11:59 PM PST", now()), Some(ends()));
    assert_eq!(read("Jan 3 at 4 PM PT", now()), Some(at(2027, 1, 4, 0)));
    // It ended an hour ago, and doesn't come back in a year.
    assert_eq!(read("Dec 24 at 11:59 PM PST", ends() + HOUR), Some(ends()));
    // Without a time, the first moment of that day.
    assert_eq!(read("Dec 24", now()), Some(at(2026, 12, 24, 8 * HOUR)));
    // The clocks change on 14 March.
    let march = at(2027, 3, 10, 0);
    let summer = at(2027, 3, 21, 6 * HOUR + 59 * 60);
    assert_eq!(read("Mar 20 at 11:59 PM PDT", march), Some(summer));
    for other in [
        "",
        "Dec",
        "Dec 24 at",
        "Dec 24 at noon",
        "Dec 24 at 11:59 PM or so",
    ] {
        assert_eq!(read(other, now()), None, "{other}");
    }
}

#[test]
fn a_press_needs_a_profile_that_is_signed_in_to_the_logins_organization() {
    let press = format!("press {ROW}");
    // The profile with the login's name is signed out, and another one has its account.
    let (scene, mut browser) = (Scene::new(), Fake::new(&[CARD, ROW]));
    browser.profiles = vec![
        ("default", Some(ORG)),
        ("claude:b", Some(OTHER)),
        ("claude:old", Some(ORG)),
        ("claude:a", None),
    ];
    let claimed = scene.claim(&browser, now(), ClaimRequester::Unattended);
    assert_eq!(claimed, Ok(known(ends())));
    let first = [
        "account claude:a",
        "account claude:b",
        "account claude:old",
        "usage claude:old",
    ];
    assert_eq!(browser.log(), [&first[..], &[press.as_str()]].concat());
    // For six hours it knows the others, and it asks this one again each time.
    let again = |now| {
        assert_eq!(scene.visit(&browser, now).look(), Ok(vec![]));
        browser.log()
    };
    assert_eq!(
        again(now() + HOUR),
        ["account claude:old", "usage claude:old"]
    );
    assert_eq!(again(now() + 7 * HOUR), first);

    for (profiles, problem) in [
        (
            vec![("claude:a", Some(OTHER)), ("claude:b", None)],
            Problem::SignedOut,
        ),
        (vec![("default", Some(ORG))], Problem::SignedOut),
        (vec![], Problem::NoBrowser),
    ] {
        let (scene, mut browser) = (Scene::new(), Fake::new(&[CARD, ROW]));
        browser.profiles = profiles;
        let claimed = scene.claim(&browser, now(), ClaimRequester::Person);
        assert_eq!(claimed, Err(problem));
        assert!(browser.log().iter().all(|did| did.starts_with("account")));
    }
}

// [limit.claim] The next scheduled look must see the sign-in the person just completed.
#[test]
fn a_failed_lookup_rechecks_its_own_profile_after_sign_in() {
    for before in [None, Some(OTHER)] {
        let (scene, mut browser) = (Scene::new(), Fake::new(&[ROW]));
        browser.profiles = vec![
            ("claude:a", before),
            ("claude:old", Some(OTHER)),
            ("claude:b", Some(ORG)),
        ];
        let others = ["claude:b".to_owned()];
        let look = |browser: &Fake, at| {
            let mut visit = scene.visit(browser, at);
            visit.others = &others;
            visit.look()
        };
        assert_eq!(look(&browser, now()), Err(Problem::SignedOut));
        assert_eq!(browser.log(), ["account claude:a", "account claude:old"]);

        browser.profiles[0].1 = Some(ORG);
        assert_eq!(look(&browser, now() + HOUR), Ok(vec![known(ends())]));
        assert_eq!(browser.log(), ["account claude:a", "usage claude:a"]);
        assert!(!scene.journal().exists());
    }
}

// Each member of an organization has limits and resets of their own.
#[test]
fn two_logins_of_one_organization_each_use_their_own_profile() {
    let (scene, mut browser) = (Scene::new(), Fake::new(&[CARD, ROW]));
    browser.profiles = vec![("claude:a", Some(ORG)), ("claude:b", Some(ORG))];
    for login in ["claude:a", "claude:b"] {
        let mut visit = scene.visit(&browser, now());
        visit.login = login;
        assert_eq!(visit.look(), Ok(vec![known(ends())]));
        let own = [format!("account {login}"), format!("usage {login}")];
        assert_eq!(browser.log(), own, "{login}");
    }
}

#[test]
fn a_slow_profile_never_spends_another_members_reset() {
    let (scene, mut browser) = (Scene::new(), Fake::new(&[ROW]));
    browser.profiles = vec![("claude:a", Some(ORG)), ("claude:b", Some(SLOW))];
    assert_eq!(scene.visit(&browser, now()).look(), Ok(vec![known(ends())]));
    assert_eq!(browser.log(), ["account claude:a", "usage claude:a"]);

    let claim = |browser: &Fake| {
        let mut visit = scene.visit(browser, now());
        visit.login = "claude:b";
        visit.claim(&scene.journal(), None, ClaimRequester::Unattended, None)
    };
    assert_eq!(claim(&browser), Err(Problem::NotLoaded));
    assert_eq!(browser.log(), ["account claude:b"]);
    assert!(!scene.journal().exists());

    browser.profiles[1].1 = Some(ORG);
    assert!(claim(&browser).unwrap().confirmed);
    let press = format!("press {ROW}");
    assert_eq!(
        browser.log(),
        ["account claude:b", "usage claude:b", &press]
    );
}

#[test]
fn vapor_presses_once_for_an_offer() {
    use ClaimRequester::{Person, Unattended};
    let scene = Scene::new();
    let press = |now, by| {
        // Claude's page still has the offer.
        let mut browser = Fake::new(&[CARD, ROW]);
        browser.journal = Some(scene.journal());
        let claimed = scene.claim(&browser, now, by);
        let pressed = browser.log().iter().any(|did| did.starts_with("press"));
        assert_eq!(pressed, claimed.is_ok());
        claimed
    };
    let tried = |ends, now| tried(&scene.journal(), "claude:a", Some(ends), now);
    assert!(!tried(ends(), now()));
    assert_eq!(press(now(), Unattended), Ok(known(ends())));
    for later in [1, DAY, 2 * DAY] {
        assert_eq!(press(now() + later, Unattended), Err(Problem::Tried));
        assert!(tried(ends(), now() + later));
    }
    // A second tap comes too soon. After that, the person has seen that the offer is there.
    assert_eq!(press(now() + 60, Person), Err(Problem::Tried));
    assert_eq!(press(now() + HOUR, Person), Ok(known(ends())));

    // Another offer has to wait a day.
    let january = at(2027, 1, 4, 0);
    let next = "Weekly reset Expires Jan 3 at 4 PM PST Reset for free";
    for (now, answer) in [
        (now() + DAY, Err(Problem::Tried)),
        (now() + HOUR + DAY, Ok(known(january))),
    ] {
        assert_eq!(tried(january, now), answer.is_err());
        let browser = Fake::new(&[next]);
        assert_eq!(
            scene.claim_until(Some(january), &browser, now, Unattended),
            answer
        );
    }
    assert!(!super::tried(
        &scene.journal(),
        "claude:b",
        Some(ends()),
        now()
    ));
}

#[test]
fn only_the_success_dialog_confirms_the_press() {
    for (answer, confirmed) in [(DONE, true), ("Try again later", false), ("", false)] {
        let (scene, mut browser) = (Scene::new(), Fake::new(&[ROW]));
        browser.answer = answer;
        let claim = scene
            .visit(&browser, now())
            .claim(&scene.journal(), None, ClaimRequester::Person, None)
            .unwrap();
        assert_eq!(claim.confirmed, confirmed);
    }
}

#[test]
fn a_press_takes_the_offer_that_was_meant() {
    let next = "Weekly reset Expires Jan 3 at 4 PM PST Reset for free";
    let january = at(2027, 1, 4, 0);
    let claim = |rows: &[&str], ends| {
        let (scene, browser) = (Scene::new(), Fake::new(rows));
        let visit = scene.visit(&browser, now());
        let claimed = visit.claim(&scene.journal(), ends, ClaimRequester::Person, None);
        (
            claimed.map(|claim| claim.offer),
            browser.log().pop().unwrap(),
        )
    };
    let pressed = |ends, row| (Ok(known(ends)), format!("press {row}"));
    let both = [next, CARD, ROW];
    assert_eq!(claim(&both, Some(Some(january))), pressed(january, next));
    // A person who names none gets the one that ends first.
    assert_eq!(claim(&both, None), pressed(ends(), ROW));
    let named = format!("{ROW} Weekly reset");
    assert_eq!(claim(&[&named], None), pressed(ends(), &named));
    // Someone has used the one that was meant.
    let gone = (Err(Problem::NoOffer), "usage claude:a".to_owned());
    assert_eq!(claim(&[next], Some(Some(ends()))), gone);
    assert_eq!(claim(&[], None), gone);
}

#[test]
fn a_press_that_never_happened_leaves_no_note() {
    let (scene, mut browser) = (Scene::new(), Fake::new(&[CARD, ROW]));
    browser.refuses = true;
    let refused = scene.claim(&browser, now(), ClaimRequester::Unattended);
    assert_eq!(refused, Err(Problem::Blocked(Some(ends()))));
    let next = scene.claim(&Fake::new(&[ROW]), now() + 60, ClaimRequester::Unattended);
    assert_eq!(next, Ok(known(ends())));
}

#[test]
fn a_lost_reply_needs_a_later_reading_even_after_a_restart() {
    let scene = Scene::new();
    let mut browser = Fake::new(&[ROW]);
    browser.answer = "";
    scene
        .claim(&browser, now(), ClaimRequester::Unattended)
        .unwrap();
    assert!(needs_reading(&scene.journal(), "claude:a"));
    let again = Scene::new();
    // A new offer and an expired cooldown still cannot replace a reading.
    let next = Fake::new(&["Weekly reset Expires Jan 3 at 4 PM PST Reset for free"]);
    let later = again.visit(&next, now() + DAY);
    assert_eq!(
        later.claim(&scene.journal(), None, ClaimRequester::Unattended, None),
        Err(Problem::Tried)
    );
    let browser = Fake::new(&[ROW]);
    let visit = again.visit(&browser, now() + HOUR);
    let press = |read| visit.claim(&scene.journal(), None, ClaimRequester::Person, read);
    for at in [None, Some(now()), Some(now() + 2 * HOUR)] {
        assert_eq!(press(at), Err(Problem::Tried));
        assert!(!browser.log().iter().any(|did| did.starts_with("press")));
    }
    assert!(press(Some(now() + HOUR)).is_ok());
    assert!(!needs_reading(&scene.journal(), "claude:a"));
}

#[test]
fn a_date_without_a_recognized_button_only_schedules_a_look() {
    let page = Page {
        text: "Weekly reset Expires Dec 24 at 11:59 PM PST Redeem now".into(),
        ..Default::default()
    };
    let offers = page.offers(now(), california);
    assert_eq!(offers.len(), 1);
    assert_eq!(offers[0].0.ends, Some(ends()));
    assert!(!offers[0].0.known);
}

#[test]
fn a_limit_notice_blocks_even_a_button_that_looks_ready() {
    for words in [
        "This reset can't be used while you're at your five-hour limit",
        "This reset can’t be used while you’re at your weekly limit.",
    ] {
        let mut browser = Fake::new(&[ROW]);
        browser.notice = words;
        let scene = Scene::new();
        let blocked = Problem::Blocked(Some(ends()));
        assert_eq!(scene.visit(&browser, now()).look(), Err(blocked));
        assert_eq!(
            scene.claim(&browser, now(), ClaimRequester::Unattended),
            Err(blocked)
        );
        assert!(!scene.journal().exists());
    }
}

#[test]
fn the_note_that_vapor_0_7_wrote_counts() {
    let scene = Scene::new();
    let old = json!({"entries": [{
        "idempotency_key": "claude:a:holiday:1", "account_id": "claude:a",
        "claim_url": USAGE_PAGE, "status": "holiday_submitted",
        "recorded_at_secs": now() - 2 * DAY,
    }]});
    fs::write(scene.journal(), old.to_string()).unwrap();
    let claim = |now| scene.claim(&Fake::new(&[ROW]), now, ClaimRequester::Unattended);
    assert_eq!(claim(now()), Err(Problem::Tried));
    fs::write(scene.journal(), "not JSON").unwrap();
    assert!(matches!(claim(now()), Err(Problem::Unclear(_))));
}

#[test]
fn an_incomplete_account_page_is_no_sign_out() {
    for org in [SLOW, CHANGED] {
        let (scene, mut browser) = (Scene::new(), Fake::new(&[ROW]));
        browser.profiles = vec![("claude:b", Some(org))];
        let visit = scene.visit(&browser, now());
        assert_eq!(visit.look(), Err(Problem::NotLoaded));
        assert_eq!(
            scene.claim(&browser, now(), ClaimRequester::Unattended),
            Err(Problem::NotLoaded)
        );
        // Vapor asks this profile again each time.
        assert_eq!(browser.log(), ["account claude:b", "account claude:b"]);
    }
}

#[test]
fn a_usage_page_without_the_list_is_still_loading() {
    let (scene, mut browser) = (Scene::new(), Fake::new(&[CARD, ROW]));
    browser.changed = true;
    let look = scene.visit(&browser, now()).look();
    assert_eq!(look, Err(Problem::NotLoaded));
    let claimed = scene.claim(&browser, now(), ClaimRequester::Unattended);
    assert_eq!(claimed, Err(Problem::NotLoaded));
    assert!(!browser.log().iter().any(|did| did.starts_with("press")));
    assert!(!scene.journal().exists(), "nothing was tried");
}

proptest! {
    // Whatever Claude writes there, Vapor presses only in the row it knows.
    #[test]
    fn only_the_exact_row_is_known(words in proptest::collection::vec(
        proptest::sample::select(vec![
            "Weekly", "reset", "Expires", "Dec", "24", "at", "11:59", "PM", "PST", "Reset", "for",
            "free", "$5", "Buy", "use", "by", "Jan", "3", "·", "",
        ]),
        0..16,
    ), exact in any::<bool>()) {
        let mut row = words.join(" ");
        if exact {
            row = format!("Weekly reset Expires {row} Reset for free");
        }
        let offer = offer(&row, now(), california);
        if offer.known {
            let date = row.strip_prefix("Weekly reset Expires ").unwrap();
            let date = date.strip_suffix(" Weekly reset").unwrap_or(date);
            let date = date.strip_suffix(" Reset for free").unwrap();
            let mut words = date.split(' ');
            prop_assert!(matches!(words.next(), Some("Dec" | "Jan")));
            prop_assert!(matches!(words.next(), Some("24" | "3")));
            let rest: Vec<_> = words.collect();
            prop_assert!(rest.is_empty() || (rest[0] == "at" && rest.len() <= 4), "{row}");
        }
    }
}
