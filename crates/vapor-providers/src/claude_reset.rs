// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The free resets of a week's limit that Claude offers in its settings, and nowhere else.
//!
//! Vapor reads those settings in hidden tabs of Vapor Browser and presses "Reset for free"
//! there. A reset can't be taken back, and other buttons on that page cost money. So a press
//! takes a profile that is signed in to the login's own organization, a row in which Vapor
//! knows every word, and a note on the disk that this offer has been tried.

use crate::browser::{BrowserTransport, TabGuard};
use crate::claude_usage::{
    civil_from_days, days_from_civil, days_in_month, parse_12h_time, parse_month_day,
};
use crate::codex_rpc::ClaimRequester;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::iter::Peekable;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use vapor_os::private_file::{self, Create};

/// Where a person finds the resets.
pub const USAGE_PAGE: &str = "https://claude.ai/settings/usage";
/// Names the organization that is signed in.
const ACCOUNT_PAGE: &str = "https://claude.ai/settings/account";
const PAGE_JS: &str = include_str!("claude_reset.js");

const HOUR: u64 = 3_600;
const DAY: u64 = 24 * HOUR;

/// How long a page may take, also on a Mac that builds in other windows.
const PAGE_WITHIN: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(400);
/// The list of resets can come after the card above it.
const LIST_WITHIN: Duration = Duration::from_secs(3);
const ANSWER_WITHIN: Duration = Duration::from_secs(12);
const LAST_WORDS: Duration = Duration::from_millis(1_500);
/// After this long, someone may have signed in to another account in a profile.
const SEAT_FOR: u64 = 6 * HOUR;

/// The address of Vapor Browser.
pub fn resolve_browser_url() -> String {
    let set = std::env::var("VAPOR_BROWSER_URL").unwrap_or_default();
    match set.trim().trim_end_matches('/') {
        "" => "http://127.0.0.1:7846".into(),
        url => url.into(),
    }
}

/// The token that Vapor Browser asks for, if it has one.
pub fn resolve_browser_token() -> Option<String> {
    let set = std::env::var("VAPOR_BROWSER_TOKEN").ok()?;
    Some(set.trim().to_owned()).filter(|token| !token.is_empty())
}

/// A reset that Claude offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Offer {
    /// The last moment to use it, where the page says so.
    pub ends: Option<u64>,
    /// Vapor knows every word around its button. Any other offer is for the person to judge.
    pub known: bool,
}

/// The button Vapor pressed and whether Claude said the week started over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Claim {
    pub offer: Offer,
    pub confirmed: bool,
}

/// Whether two offers that end then can be one. Claude names no other mark of an offer.
fn same_end(one: Option<u64>, other: Option<u64>) -> bool {
    one.zip(other)
        .map_or(one == other, |(a, b)| a.abs_diff(b) < HOUR)
}

/// Vapor doesn't press again by itself for the offer that ends then, or not yet.
pub fn tried(journal: &Path, login: &str, ends: Option<u64>, now: u64) -> bool {
    let journal = Journal::load(journal);
    journal.is_ok_and(|journal| journal.forbids(login, ends, now, ClaimRequester::Unattended))
}

/// A lost reply, including a daemon restart during the press, needs a new meter.
pub fn needs_reading(journal: &Path, login: &str) -> bool {
    Journal::load(journal).is_ok_and(|journal| journal.pending(login).is_some())
}

/// When Vapor recorded a claim for this offer without a receipt from Claude.
pub fn pending_since(journal: &Path, login: &str, ends: Option<u64>) -> Option<u64> {
    let journal = Journal::load(journal).ok()?;
    let entry = journal.pending(login)?;
    same_end(entry.ends, ends).then_some(entry.recorded_at_secs)
}

/// Why Vapor couldn't look at the offers of a login, or didn't press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// Vapor Browser isn't there.
    NoBrowser,
    /// The account or offer list didn't load. No press was attempted.
    NotLoaded,
    /// No profile in Vapor Browser is signed in to this login's organization.
    SignedOut,
    NoOffer,
    /// No press was possible. The offer may still be there.
    Blocked(Option<u64>),
    /// Vapor pressed before.
    Tried,
    /// Vapor found the offer but doesn't recognize its wording.
    OtherWords,
    Unclear(&'static str),
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match *self {
            Self::NoBrowser => "Vapor Browser isn't running",
            Self::NotLoaded => "Claude's usage page didn't load",
            Self::SignedOut => "Vapor Browser isn't signed in to this login on claude.ai",
            Self::NoOffer => "Claude has no reset for this login",
            Self::Blocked(_) => "Claude isn't letting Vapor use the reset yet",
            Self::Tried => "Vapor claimed this reset before",
            Self::OtherWords => "Claude's usage page has words that Vapor doesn't know",
            Self::Unclear(why) => why,
        })
    }
}

/// The organization that each profile of Vapor Browser is signed in to, and when Vapor saw
/// that. `None` is a profile that is signed out.
pub type Seats = BTreeMap<String, (Option<String>, u64)>;

/// One look at the offers of one login.
pub struct Visit<'a> {
    pub browser: &'a dyn BrowserTransport,
    /// The login's ID. A profile in Vapor Browser usually has the same name.
    pub login: &'a str,
    /// Vapor's other logins, which can be members of the same organization.
    pub others: &'a [String],
    /// The organization that Claude Code is signed in to there.
    pub org: &'a str,
    pub seats: &'a Mutex<Seats>,
    pub now: u64,
    /// The reader's clock, which the page uses for its dates.
    pub utc_offset: fn(u64) -> i32,
    pub until: Instant,
}

impl<'a> Visit<'a> {
    /// The resets on offer, the one to use first at the start.
    pub fn look(&self) -> Result<Vec<Offer>, Problem> {
        let (_tab, page) = self.usage_page()?;
        let offers = page.offers(self.now, self.utc_offset);
        Ok(offers.into_iter().map(|(offer, _)| offer).collect())
    }

    /// Presses the button of the reset that ends at `ends`, or that ends first if a person
    /// names none. A lost reply leaves the claim for Claude Code to verify.
    pub fn claim(
        &self,
        journal: &Path,
        ends: Option<Option<u64>>,
        by: ClaimRequester,
        verified_at: Option<u64>,
    ) -> Result<Claim, Problem> {
        let (tab, page) = self.usage_page()?;
        let offers = page.offers(self.now, self.utc_offset);
        let meant = |offer: &Offer| ends.is_none_or(|ends| same_end(offer.ends, ends));
        let missing = if offers
            .iter()
            .any(|(offer, _)| !offer.known && offer.ends.is_none())
        {
            Problem::OtherWords
        } else {
            Problem::NoOffer
        };
        let (offer, row) = offers
            .into_iter()
            .find(|(offer, _)| meant(offer))
            .ok_or(missing)?;
        if !offer.known {
            return Err(Problem::OtherWords);
        }
        let _lock = private_file::lock(&journal.with_extension("json.lock")).map_err(no_note)?;
        let mut tried = Journal::load(journal).map_err(no_note)?;
        if tried.forbids(self.login, offer.ends, self.now, by)
            || tried.pending(self.login).is_some_and(|press| {
                verified_at.is_none_or(|at| at <= press.recorded_at_secs || at > self.now)
            })
        {
            return Err(Problem::Tried);
        }
        // Written first, because a press can reach Claude although its answer is lost.
        tried.entries.push(Entry {
            idempotency_key: format!("{}:{}", self.login, offer.ends.unwrap_or(self.now)),
            account_id: self.login.into(),
            claim_url: USAGE_PAGE.into(),
            status: "submitted".into(),
            recorded_at_secs: self.now,
            ends: offer.ends,
        });
        tried.save(journal).map_err(no_note)?;
        let press = format!("({PAGE_JS})({})", json!(row));
        if let Ok(Value::Bool(false)) = self.browser.eval_js(&tab.id, &press, self.until) {
            tried.entries.pop();
            tried.save(journal).map_err(no_note)?;
            return Err(Problem::Blocked(offer.ends));
        }
        // Closing the tab too early would take the press back.
        // A disabled button can disappear before the answer arrives.
        let confirmed = self
            .read_until(&tab, ANSWER_WITHIN, |page| {
                page.url.starts_with("https://claude.ai/")
                    && !page.is_signed_out()
                    && page.organization().is_none_or(|org| org == self.org)
                    && page.dialogs.iter().any(|words| {
                        words.starts_with("Limits reset. Your weekly limits start fresh.")
                    })
            })
            .is_ok();
        if confirmed {
            // A failed write leaves the stricter check in force on the next visit.
            tried.entries.last_mut().expect("recorded press").status = "confirmed".into();
            let _ = tried.save(journal);
        }
        self.browser.sleep(LAST_WORDS);
        Ok(Claim { offer, confirmed })
    }

    /// Opens the page with the resets as the account of this login.
    fn usage_page(&self) -> Result<(Tab<'a>, Page), Problem> {
        let profile = self.profile()?;
        let tab = self.open(USAGE_PAGE, &profile)?;
        let listed = |page: &Page| {
            !page.rows.is_empty()
                || page.disabled
                || page.at_limit()
                || page.text.contains("Weekly reset Expires ")
                || page.text.contains("No resets right now")
        };
        // The settings frame can load before the list. Only an offer can have unfamiliar words.
        let page = self
            .read_until(&tab, PAGE_WITHIN, listed)
            .map_err(|_| Problem::NotLoaded)?;
        let known = |page: &Page| {
            let offers = page.offers(self.now, self.utc_offset);
            !page.at_limit() && offers.first().is_some_and(|(offer, _)| offer.known)
        };
        if known(&page) {
            return Ok((tab, page));
        }
        let later = self.read_until(&tab, LIST_WITHIN, known);
        let page = later.or_else(|last| last.map(|page| *page).ok_or(Problem::NotLoaded))?;
        if !listed(&page) {
            return Err(Problem::NotLoaded);
        }
        if page.at_limit() || (page.disabled && !known(&page)) {
            let ends = page
                .offers(self.now, self.utc_offset)
                .first()
                .and_then(|(offer, _)| offer.ends)
                .or_else(|| offer(&page.text, self.now, self.utc_offset).ends);
            return Err(Problem::Blocked(ends));
        }
        Ok((tab, page))
    }

    /// Members of one organization have separate resets, so another login's profile is never
    /// used. Check the login's own profile first and verify the organization on the account
    /// page every time.
    fn profile(&self) -> Result<String, Problem> {
        let profiles = self.browser.list_connected_profiles(self.until);
        let mut profiles = profiles.map_err(|_| Problem::NoBrowser)?;
        let seats = self.seats().clone();
        let ours = |profile: &str| {
            let (org, seen) = seats.get(profile)?;
            let recent = self.now.saturating_sub(*seen) < SEAT_FOR;
            recent.then(|| org.as_deref() == Some(self.org))
        };
        profiles.retain(|name| {
            name.starts_with("claude:") && !self.others.contains(name) && ours(name) != Some(false)
        });
        profiles.sort_by_key(|name| (name != self.login, ours(name).is_none()));
        let mut problem = Problem::SignedOut;
        for profile in profiles {
            let says = |page: &Page| page.is_signed_out() || page.organization().is_some();
            let tab = self.open(ACCOUNT_PAGE, &profile);
            let read = |tab| {
                self.read_until(&tab, PAGE_WITHIN, says)
                    .map_err(|_| Problem::NotLoaded)
            };
            let page = match tab.and_then(read) {
                Ok(page) => page,
                Err(why) if profile == self.login => return Err(why),
                Err(why) => {
                    problem = why;
                    continue;
                }
            };
            let org = page.organization().map(str::to_owned);
            let found = org.as_deref() == Some(self.org);
            self.seats().insert(profile.clone(), (org, self.now));
            if found {
                return Ok(profile);
            }
        }
        // A failed search can ask the person to sign in here. The next scheduled
        // visit must see that change even while we remember unrelated profiles.
        self.seats().remove(self.login);
        Err(problem)
    }

    fn seats(&self) -> MutexGuard<'_, Seats> {
        self.seats.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn open(&self, url: &str, profile: &str) -> Result<Tab<'a>, Problem> {
        let id = self.browser.open_tab(url, profile, self.until);
        let id = id.map_err(|_| Problem::NotLoaded)?;
        Ok(Tab {
            _closes: TabGuard::new(self.browser, id.clone()),
            id,
        })
    }

    /// Reads a tab until `done` says so, or returns what it showed last.
    fn read_until(
        &self,
        tab: &Tab,
        within: Duration,
        done: impl Fn(&Page) -> bool,
    ) -> Result<Page, Option<Box<Page>>> {
        let end = self.until.min(self.browser.now() + within);
        let read = format!("({PAGE_JS})()");
        let mut last = None;
        loop {
            let says = self.browser.eval_js(&tab.id, &read, end).ok();
            let page = says.and_then(|says| serde_json::from_str(says.as_str()?).ok());
            if let Some(page) = page {
                if done(&page) {
                    return Ok(page);
                }
                last = Some(Box::new(page));
            }
            let left = end.saturating_duration_since(self.browser.now());
            if left.is_zero() {
                return Err(last);
            }
            self.browser.sleep(POLL.min(left));
        }
    }
}

/// A hidden tab, open as long as this is there.
struct Tab<'a> {
    id: String,
    _closes: TabGuard<'a, dyn BrowserTransport + 'a>,
}

fn no_note(_: io::Error) -> Problem {
    Problem::Unclear("Vapor couldn't write down that it claims this reset")
}

/// What Claude's settings show, from `claude_reset.js`. White space counts as one space.
#[derive(Debug, Clone, Default, Deserialize)]
struct Page {
    /// Without what follows a `?`, which can be a sign-in code.
    url: String,
    title: String,
    text: String,
    /// The words around each button that says "Reset for free".
    rows: Vec<String>,
    #[serde(default)]
    disabled: bool,
    /// The words of the dialogs over the settings.
    dialogs: Vec<String>,
}

impl Page {
    fn at_limit(&self) -> bool {
        self.text
            .replace('’', "'")
            .to_ascii_lowercase()
            .split_once("can't be used while you're at your ")
            .is_some_and(|(_, rest)| rest.contains("limit"))
    }

    fn is_signed_out(&self) -> bool {
        let path = self.url.strip_prefix("https://claude.ai").unwrap_or("");
        let login = ["/login", "/signin", "/auth"];
        login.iter().any(|start| path.starts_with(start)) || self.title.starts_with("Sign in")
    }

    fn organization(&self) -> Option<&str> {
        let (_, rest) = self.text.split_once("Organization ID ")?;
        rest.split(' ').next().filter(|id| id.len() == 36)
    }

    /// Each reset with the words of its row, the one that ends first at the start.
    fn offers(&self, now: u64, utc_offset: fn(u64) -> i32) -> Vec<(Offer, &str)> {
        // The list can name the offer even when its button has changed.
        // A date from the settings text alone never authorizes a press.
        if self.rows.is_empty()
            && let Some(at) = self.text.find("Weekly reset Expires ")
        {
            let text = &self.text[at..];
            let ends = offer(text, now, utc_offset).ends;
            if ends.is_none_or(|end| end > now) {
                return vec![(Offer { ends, known: false }, text)];
            }
        }
        let mut offers: Vec<_> = self
            .rows
            .iter()
            .map(|row| (offer(row, now, utc_offset), row.as_str()))
            .filter(|(offer, _)| offer.ends.is_none_or(|ends| ends > now))
            .collect();
        offers.sort_by_key(|(offer, _)| (!offer.known, offer.ends.unwrap_or(u64::MAX)));
        // The card above the list repeats one of them.
        let known = offers.iter().filter(|(offer, _)| offer.known).count();
        offers.truncate(known.max(1));
        offers
    }
}

/// Reads a row such as "Weekly reset Expires Dec 24 at 11:59 PM PST Reset for free".
fn offer(row: &str, now: u64, utc_offset: fn(u64) -> i32) -> Offer {
    // The button can repeat the name of this row for screen readers.
    let known = row.strip_prefix("Weekly reset Expires ").and_then(|row| {
        row.strip_suffix(" Reset for free")
            .or_else(|| row.strip_suffix(" Reset for free Weekly reset"))
    });
    if let Some(says) = known {
        let mut words = says.split(' ').peekable();
        let ends = moment(&mut words, now, utc_offset);
        if ends.is_some() && words.next().is_none() {
            return Offer { ends, known: true };
        }
    }
    let ends = ["Expires ", "use by "].iter().find_map(|before| {
        let (_, rest) = row.split_once(before)?;
        moment(&mut rest.split(' ').peekable(), now, utc_offset)
    });
    Offer { ends, known: false }
}

/// Takes a time such as "Dec 24 at 11:59 PM PST" off the words. The page names no year, and
/// uses the reader's own time zone. Without a time it's the start of the day, because too
/// early costs less than too late.
fn moment<'w>(
    words: &mut Peekable<impl Iterator<Item = &'w str>>,
    now: u64,
    utc_offset: fn(u64) -> i32,
) -> Option<u64> {
    let day = 86_400;
    let (month, date) = parse_month_day(&two(words)?)?;
    let mut time = 0;
    if words.next_if_eq(&"at").is_some() {
        time = i64::try_from(parse_12h_time(&two(words)?)?).ok()?;
        let of_zone = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || "+-:.".contains(c);
        let is_zone = |word: &str| {
            word.starts_with(|c: char| c.is_ascii_uppercase()) && word.chars().all(of_zone)
        };
        words.next_if(|word| is_zone(word));
    }
    let local = |at: i64| at + i64::from(utc_offset(u64::try_from(at).unwrap_or(0)));
    let now = i64::try_from(now).ok()?;
    let (year, _, _) = civil_from_days(local(now).div_euclid(day));
    let wall = (year - 1..=year + 1)
        .filter(|year| (1..=days_in_month(*year, month)).contains(&date))
        .map(|year| days_from_civil(year, month, date) * day + time)
        .min_by_key(|wall| wall.abs_diff(local(now)))?;
    // The clocks can change before then.
    let about = wall - (local(now) - now);
    u64::try_from(wall - (local(about) - about)).ok()
}

fn two<'w>(words: &mut impl Iterator<Item = &'w str>) -> Option<String> {
    let (first, second) = (words.next()?, words.next()?);
    Some(format!("{first} {}", second.trim_end_matches(['.', ','])))
}

/// The resets that Vapor has pressed for. Vapor 0.7 reads and writes the same file.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Journal {
    #[serde(default)]
    entries: Vec<Entry>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Entry {
    idempotency_key: String,
    account_id: String,
    claim_url: String,
    status: String,
    recorded_at_secs: u64,
    /// When the offer ended. Vapor 0.7 doesn't write this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ends: Option<u64>,
}

impl Journal {
    fn pending(&self, login: &str) -> Option<&Entry> {
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.account_id == login)
            .filter(|entry| entry.status == "submitted")
    }

    /// By itself Vapor presses once for an offer, and at most once a day for a login. A
    /// person who sees that the offer is still there may press again.
    fn forbids(&self, login: &str, ends: Option<u64>, now: u64, by: ClaimRequester) -> bool {
        let of_login = |entry: &&Entry| entry.account_id == login;
        self.entries.iter().filter(of_login).any(|entry| {
            let age = now.saturating_sub(entry.recorded_at_secs);
            match by {
                ClaimRequester::Person => age < 600,
                // Without a time, only a week tells two offers apart.
                _ if entry.ends.is_none() || ends.is_none() => age < 7 * DAY,
                _ => age < DAY || same_end(entry.ends, ends),
            }
        })
    }

    fn load(path: &Path) -> io::Result<Self> {
        match fs::read(path) {
            Ok(raw) if raw.trim_ascii().is_empty() => Ok(Self::default()),
            Ok(raw) => serde_json::from_slice(&raw).map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    /// Returns when the file would survive a power cut.
    fn save(&self, path: &Path) -> io::Result<()> {
        let new = path.with_extension("json.new");
        let _ = fs::remove_file(&new);
        let mut file = private_file::open(&new, Create::New)?;
        file.write_all(&serde_json::to_vec_pretty(self)?)?;
        file.sync_all()?;
        fs::rename(&new, path)?;
        private_file::sync_dir(path.parent().unwrap_or(Path::new(".")))
    }
}

#[cfg(test)]
#[path = "claude_reset_tests.rs"]
mod tests;
