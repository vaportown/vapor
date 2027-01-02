//! Renews a Claude Code sign-in through the harness's Vapor Browser profile.
//!
//! `claude auth login` prints nothing secret on its terminal: it hands the authorize
//! URL to `$BROWSER`. Vapor sets `$BROWSER` to a private helper that writes the URL
//! to a file only this user can read, opens it in the harness's browser profile,
//! brings the window to the front so Claude enables its Authorize button, and clicks
//! Authorize once, only when the page shows the account the harness is signed in to.
//! The CLI then receives its callback and exits 0.
//!
//! Safety rules:
//! - The authorize URL carries OAuth state. It is never logged, is written only to a
//!   0600 file in a 0700 directory, and the directory is removed on every exit path.
//! - Vapor clicks only a single visible, enabled button whose whole text is
//!   "Authorize", on `https://claude.ai/oauth/authorize`, when the page shows exactly
//!   one "Logged in as" email equal to the harness's own. It never clicks Decline,
//!   Switch account, or anything about plans or billing, and clicks at most once per
//!   CLI login.
//! - While a login is pending, and after it is stopped, the existing sign-in stays
//!   valid, so a stopped attempt changes nothing.

use crate::browser::{BrowserTransport, SignInTab, verification_fields};
use crate::login_url::{self, WaitError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Vapor renews a sign-in that expires within this many seconds.
pub const RENEW_WITHIN_SECS: u64 = 7 * 86_400;
/// Status lines mention a sign-in that expires within this many seconds.
pub const SHOW_WITHIN_SECS: u64 = RENEW_WITHIN_SECS;

const URL_TIMEOUT: Duration = Duration::from_secs(20);
const PAGE_POLL: Duration = Duration::from_millis(300);
const PAGE_TIMEOUT: Duration = Duration::from_secs(30);
const ENABLE_TIMEOUT: Duration = Duration::from_secs(15);
const AFTER_CLICK_TIMEOUT: Duration = Duration::from_secs(120);
/// The longest one renewal waits, including for the person to sign in.
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);

const AUTHORIZE_ORIGIN: &str = "https://claude.ai";
const AUTHORIZE_PATH: &str = "/oauth/authorize";
const SUCCESS_ORIGIN: &str = "https://platform.claude.com";
const SUCCESS_PATH: &str = "/oauth/code/success";
const AUTHORIZE_LABEL: &str = "authorize";
/// Text that must never appear on a control Vapor clicks.
pub const NEVER_CLICK: [&str; 5] = ["decline", "switch", "upgrade", "buy", "billing"];

static SEQ: AtomicU64 = AtomicU64::new(0);

/// When the sign-in of `status` (`claude auth status --json`) expires, in Unix
/// seconds. `None` when it is signed out or does not say.
pub fn expires_at(status: &Value) -> Option<u64> {
    if status.get("loggedIn")?.as_bool()? {
        crate::antigravity::parse_rfc3339_to_unix_secs(status.get("loginExpiresAt")?.as_str()?)
    } else {
        None
    }
}

/// Claude's reported end date stays distinct from the day to start renewing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expiry {
    pub latest: u64,
    pub earliest: Option<u64>,
}

impl From<u64> for Expiry {
    fn from(latest: u64) -> Self {
        Self {
            latest,
            earliest: None,
        }
    }
}

impl Expiry {
    pub fn from_status(status: &Value) -> Option<Self> {
        let latest = expires_at(status)?;
        let earliest = status["loginExpiresAtEarliest"]
            .as_str()
            .and_then(crate::antigravity::parse_rfc3339_to_unix_secs)
            .filter(|at| *at < latest);
        Some(Self { latest, earliest })
    }

    pub fn renew_at(self) -> u64 {
        let week_before = self.latest.saturating_sub(RENEW_WITHIN_SECS);
        self.earliest
            .map_or(week_before, |at| week_before.min(at.saturating_sub(86_400)))
    }
}

/// "2d", "5h", "40m", or "expired": how long until `expires_at_secs`.
pub fn remaining(expires_at_secs: u64, now_secs: u64) -> String {
    let left = expires_at_secs.saturating_sub(now_secs);
    match left {
        0 => "expired".into(),
        s if s >= 86_400 => format!("{}d", s / 86_400),
        s if s >= 3_600 => format!("{}h", s / 3_600),
        s => format!("{}m", s.div_ceil(60)),
    }
}

/// Who a profile is signed in to, from `claude auth status --json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signer {
    pub email: String,
    pub org_id: Option<String>,
    pub expiry: Option<Expiry>,
}

impl Signer {
    pub fn from_status(status: &Value) -> Option<Self> {
        if status.get("loggedIn")?.as_bool() != Some(true) {
            return None;
        }
        let email = status.get("email")?.as_str()?.trim();
        let (name, domain) = email.split_once('@')?;
        if name.is_empty()
            || domain.is_empty()
            || domain.contains('@')
            || email.len() > 254
            || email.bytes().any(|c| !c.is_ascii_graphic())
        {
            return None;
        }
        Some(Self {
            email: email.to_ascii_lowercase(),
            org_id: status
                .get("orgId")
                .and_then(Value::as_str)
                .map(str::to_owned),
            expiry: Expiry::from_status(status),
        })
    }

    /// The new expiry when `after` is the same email and organization, signed in,
    /// with an expiry later than before and outside the renewal window at `now`.
    pub fn renewed_by(&self, after: Option<&Value>, now_secs: u64) -> Result<Expiry, String> {
        let Some(next) = after.and_then(Self::from_status) else {
            return Err(
                "Claude Code reports no sign-in after renewal. In Needs you, choose “Use Claude Code…”."
                    .into(),
            );
        };
        if next.email != self.email {
            return Err(
                "Claude Code reports a different email after renewal. In Needs you, choose “Use Claude Code…” and sign in with the intended email."
                    .into(),
            );
        }
        if next.org_id != self.org_id {
            return Err(ORG_CHANGED.into());
        }
        let new = match (next.expiry, self.expiry) {
            (Some(new), Some(old)) if new.latest > old.latest => new,
            (Some(new), None) => new,
            _ => return Err("The sign-in expiry did not move after the renewal.".into()),
        };
        if now_secs >= new.renew_at() {
            return Err(SHORT_SIGN_IN.into());
        }
        Ok(new)
    }
}

/// One visible button on the authorize page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageButton {
    pub text: String,
    #[serde(default)]
    pub disabled: bool,
}

/// The email link can show a code in the window that used to accept it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EmailStep {
    #[default]
    SignIn,
    EmailForm,
    CodeField,
    CodeShown,
}

/// What [`PAGE_INSPECTION_JS`] reports. It carries the page's origin and path but
/// never its query, which holds OAuth state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageObservation {
    pub origin: String,
    pub path: String,
    #[serde(default)]
    pub logged_in_as: Vec<String>,
    #[serde(default)]
    pub is_login_page: bool,
    #[serde(default)]
    pub is_challenge_page: bool,
    #[serde(default)]
    pub email_step: EmailStep,
    #[serde(default)]
    pub buttons: Vec<PageButton>,
}

impl PageObservation {
    // Page hints only change the directions. They never grant permission to click.
    fn email_step(&self) -> EmailStep {
        if self.origin != AUTHORIZE_ORIGIN || !self.is_login_page {
            return EmailStep::SignIn;
        }
        match (trimmed_path(&self.path), self.email_step) {
            ("/login", EmailStep::EmailForm | EmailStep::CodeField)
            | ("/magic-link", EmailStep::CodeShown) => self.email_step,
            _ => EmailStep::SignIn,
        }
    }
}

/// What the page in the tab is, for the email the harness is signed in to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageState {
    /// The authorize page for the expected account. `enabled` when exactly one
    /// Authorize button can be clicked.
    Authorize { enabled: bool },
    /// Claude asks the person to sign in first.
    SignIn,
    /// The browser profile is signed in to another account.
    WrongAccount,
    /// The page Claude shows after Authorize.
    Done,
    /// Not loaded far enough to tell.
    Loading,
    /// A page Vapor does not act on, and why.
    Refused(String),
}

fn normalize(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn trimmed_path(path: &str) -> &str {
    path.strip_suffix('/').unwrap_or(path)
}

/// Classifies one observation. The same rules guard the click in
/// [`authorize_click_js`], which checks them again in the page before clicking.
pub fn classify(page: &PageObservation, expected_email: &str) -> PageState {
    if page.origin == SUCCESS_ORIGIN && trimmed_path(&page.path) == SUCCESS_PATH {
        return PageState::Done;
    }
    let on_authorize =
        page.origin == AUTHORIZE_ORIGIN && trimmed_path(&page.path) == AUTHORIZE_PATH;
    if !on_authorize {
        let sign_in_origin = matches!(
            page.origin.as_str(),
            AUTHORIZE_ORIGIN
                | SUCCESS_ORIGIN
                | "https://claude.com"
                | "https://console.anthropic.com"
                | "https://accounts.google.com"
        );
        return if sign_in_origin && (page.is_login_page || page.is_challenge_page) {
            PageState::SignIn
        } else {
            PageState::Loading
        };
    }
    let mut emails: Vec<String> = page.logged_in_as.iter().map(|e| normalize(e)).collect();
    emails.sort();
    emails.dedup();
    match emails.as_slice() {
        [] if page.is_login_page || page.is_challenge_page => PageState::SignIn,
        [] => PageState::Loading,
        [one] if one.eq_ignore_ascii_case(expected_email.trim()) => {
            if page.is_challenge_page || page.is_login_page {
                return PageState::SignIn;
            }
            let authorize: Vec<&PageButton> = page
                .buttons
                .iter()
                .filter(|b| normalize(&b.text) == AUTHORIZE_LABEL)
                .collect();
            let enabled = authorize.len() == 1
                && !authorize[0].disabled
                && !NEVER_CLICK
                    .iter()
                    .any(|word| normalize(&authorize[0].text).contains(word));
            if authorize.len() > 1 {
                return PageState::Refused("The page shows more than one Authorize button.".into());
            }
            PageState::Authorize { enabled }
        }
        [_] => PageState::WrongAccount,
        _ => PageState::Refused("The page shows more than one signed-in account.".into()),
    }
}

// The page can change between the observation and the click. Check the
// same visible fields and verification prompts on both sides of the trip.
macro_rules! verification {
    () => {
        concat!(
            r#"Array.from(document.querySelectorAll('"#,
            verification_fields!(),
            r#", input[type="email"], input[name="email"], input[type="password"], #challenge-running, #cf-challenge-running')).some(isVisible) ||
    Array.from(document.querySelectorAll('iframe[src*="challenges.cloudflare.com"]')).some((el) => {
      const rect = el.getBoundingClientRect();
      return isVisible(el) && rect.width > 20 && rect.height > 20 && rect.bottom > 0 && rect.right > 0;
    }) ||
    (document.title || '').toLowerCase().includes('just a moment') ||
    /verify you are human|enter (?:the |your )?(?:verification |sign-in )?code/i.test(body)"#
        )
    };
}

// Only offer to focus a single editable field on Claude's email form.
// The page can change between showing the action and the person choosing it.
macro_rules! email_field {
    () => {
        r#"(() => {
  if (location.origin !== 'https://claude.ai' || !/^\/login\/?$/.test(location.pathname)) return null;
  const fields = Array.from(document.querySelectorAll('input[autocomplete~="one-time-code" i], input[aria-label="Enter verification code" i], input[placeholder="Enter verification code" i]'))
    .filter(el => {
      if (!['text', 'tel', 'number'].includes(el.type) || el.matches(':disabled, [readonly]') ||
          el.closest('[inert], [aria-hidden="true"], [aria-disabled="true"]')) return false;
      const rect = el.getBoundingClientRect();
      return rect.width > 0 && rect.height > 0 &&
        el.checkVisibility?.({checkOpacity: true, checkVisibilityCSS: true});
    });
  return fields.length === 1 ? fields[0] : null;
})()"#
    };
}

const FOCUS_CODE_JS: &str = concat!(
    r#"(() => {
  const field = "#,
    email_field!(),
    r#";
  if (!field) return false;
  field.scrollIntoView({block: 'center'});
  field.focus();
  return document.activeElement === field;
})();"#
);

/// Synchronous: Vapor Browser's `eval` cannot return a Promise.
pub const PAGE_INSPECTION_JS: &str = concat!(
    r#"(() => {
  const normalize = (s) => (s || '').replace(/\s+/g, ' ').trim();
  const isVisible = (el) => {
    if (!el) return false;
    const style = window.getComputedStyle(el);
    if (!style || style.display === 'none' || style.visibility === 'hidden' || style.opacity === '0') return false;
    const rect = el.getBoundingClientRect();
    return rect.width > 0 && rect.height > 0;
  };
  const path = location.pathname || '';
  const origin = location.origin || '';
  if (origin === 'https://claude.ai') {
    const signIn = emailStep => JSON.stringify({
      origin, path, isLoginPage: true, isChallengePage: emailStep === 'codeField', emailStep, buttons: []
    });
    const named = (selector, pattern) => Array.from(document.querySelectorAll(selector))
      .some(el => isVisible(el) && el.checkVisibility?.({checkOpacity: true, checkVisibilityCSS: true}) &&
        pattern.test(normalize(el.innerText || el.getAttribute('aria-label'))));
    if (/^\/magic-link\/?$/.test(path)) {
      // Copy code can change to Copied. Check the labels without returning the code.
      const shown = named('h1, h2, [role="heading"], button, [role="button"]',
        /^(?:Use verification code to continue|Copy code|Copied)$/i);
      return signIn(shown ? 'codeShown' : 'signIn');
    }
    if ("#,
    email_field!(),
    r#") return signIn('codeField');
    if (/^\/login\/?$/.test(path) && named('button, [role="button"]', /^Continue with email$/i))
      return signIn('emailForm');
  }
  const lowerPath = path.toLowerCase();
  const body = normalize(document.body ? document.body.innerText : '');
  const loggedInAs = [];
  const re = /Logged in as\s+([A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,})/gi;
  let m;
  while ((m = re.exec(body)) !== null) loggedInAs.push(m[1].toLowerCase());
  const isLoginPage =
    lowerPath.startsWith('/login') || lowerPath.startsWith('/signin') || lowerPath.startsWith('/auth') ||
    lowerPath.startsWith('/verify');
  const isChallengePage = "#,
    verification!(),
    r#";
  const buttons = isChallengePage || isLoginPage ? [] : Array.from(document.querySelectorAll('button, [role="button"]'))
    .filter(isVisible)
    .map((el) => ({
      text: normalize(el.innerText || el.textContent || el.getAttribute('aria-label') || ''),
      disabled: Boolean(el.disabled || el.getAttribute('aria-disabled') === 'true')
    }));
  return JSON.stringify({
    origin, path, loggedInAs, isLoginPage, isChallengePage, buttons
  });
})();"#
);

/// A synchronous expression that clicks Authorize once and returns `true`, or
/// returns `false` without clicking when any rule of [`classify`] fails in the page.
pub fn authorize_click_js(expected_email: &str) -> String {
    let verification = verification!();
    let email = serde_json::to_string(&expected_email.trim().to_ascii_lowercase()).expect("string");
    let never = serde_json::to_string(&NEVER_CLICK).expect("strings");
    format!(
        r#"(() => {{
  if (location.origin !== '{AUTHORIZE_ORIGIN}' || !['{AUTHORIZE_PATH}', '{AUTHORIZE_PATH}/'].includes(location.pathname)) return false;
  const normalize = (s) => (s || '').replace(/\s+/g, ' ').trim();
  const expected = {email};
  const body = normalize(document.body ? document.body.innerText : '');
  const emails = new Set();
  const re = /Logged in as\s+([A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{{2,}})/gi;
  let m;
  while ((m = re.exec(body)) !== null) emails.add(m[1].toLowerCase());
  if (emails.size !== 1 || !emails.has(expected)) return false;
  const isVisible = (el) => {{
    const style = window.getComputedStyle(el);
    if (!style || style.display === 'none' || style.visibility === 'hidden' || style.opacity === '0') return false;
    const rect = el.getBoundingClientRect();
    return rect.width > 0 && rect.height > 0;
  }};
  if ({verification}) return false;
  const label = (el) => normalize(el.innerText || el.textContent || el.getAttribute('aria-label') || '').toLowerCase();
  const matches = Array.from(document.querySelectorAll('button, [role="button"]'))
    .filter((el) => isVisible(el) && label(el) === '{AUTHORIZE_LABEL}');
  if (matches.length !== 1) return false;
  const el = matches[0];
  if ({never}.some((word) => label(el).includes(word))) return false;
  if (el.disabled || el.getAttribute('aria-disabled') === 'true') return false;
  el.click();
  return true;
}})();"#
    )
}

/// A running `claude auth login`, as the renewal sees it.
pub trait LoginProcess {
    /// `Some(true)` once it exited 0, `Some(false)` once it exited otherwise.
    fn try_wait(&mut self) -> Option<bool>;
}

/// `claude auth login` with its `$BROWSER` captured. Dropping it stops the login
/// and removes the private directory that held the URL.
pub struct CliLogin {
    child: Option<Child>,
    dir: PathBuf,
    exited: Option<bool>,
}

impl CliLogin {
    /// Starts `<bin> auth login --claudeai --email <email>` for `profile`.
    pub fn start(bin: &str, profile: &Path, email: &str) -> Result<Self, String> {
        let proxy = crate::proxy::client()?;
        // The browser helper below is a POSIX shell script. Refuse before creating
        // a folder where no shell can run it.
        let shell = vapor_os::process::posix_shell()
            .map_err(|e| format!("Vapor could not start the sign-in: {e}"))?;
        let dir = std::env::temp_dir().join(format!(
            "vapor-claude-login-{}-{}-{:016x}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed),
            rand::random::<u64>()
        ));
        vapor_os::private_file::create_dir(&dir, false)
            .map_err(|e| format!("Vapor could not create a private folder for the sign-in: {e}"))?;
        let mut login = Self {
            child: None,
            dir,
            exited: None,
        };
        let helper = login_url::write_helper(shell, &login.dir)?;
        let mut command = Command::new(bin);
        // Keep --email so Claude opens the sign-in page for the right account.
        // The address appears in the arguments. Other programs running as this
        // user can already read it in Claude's own files.
        command
            .args(["auth", "login", "--claudeai", "--email", email])
            .envs(proxy)
            .env("BROWSER", &helper)
            .current_dir(&login.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::claude_auth::use_folder(&mut command, bin, profile);
        let child = vapor_os::process::own_group(&mut command)
            .spawn()
            .map_err(|e| format!("Vapor could not start Claude Code: {e}"))?;
        login.child = Some(child);
        Ok(login)
    }

    /// Waits for the authorize URL the helper wrote, and deletes it once read.
    pub fn wait_for_url(&mut self) -> Result<String, String> {
        let file = self.dir.join("url");
        let raw =
            login_url::wait(&file, URL_TIMEOUT, || self.try_wait().is_some()).map_err(|error| {
                match error {
                    WaitError::Exited => "Claude Code exited before it opened its sign-in page.",
                    WaitError::TimedOut => "Claude Code did not open its sign-in page.",
                }
            })?;
        let url = raw.trim();
        if !(url.starts_with("https://claude.com/") || url.starts_with("https://claude.ai/")) {
            return Err("Claude Code opened a sign-in page Vapor does not recognize.".into());
        }
        Ok(url.to_owned())
    }
}

impl LoginProcess for CliLogin {
    fn try_wait(&mut self) -> Option<bool> {
        if self.exited.is_none()
            && let Some(child) = self.child.as_mut()
            && let Ok(Some(status)) = child.try_wait()
        {
            self.exited = Some(status.success());
        }
        self.exited
    }
}

impl Drop for CliLogin {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            if self.exited.is_none() && matches!(child.try_wait(), Ok(None)) {
                let _ = vapor_os::process::kill_group(child.id());
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Who the renewal is for.
pub struct Renewal<'a> {
    /// The Vapor Browser profile: the harness id.
    pub profile: &'a str,
    /// The harness's label, for the window's banner.
    pub label: &'a str,
    /// The email `claude auth status` reports for the profile.
    pub email: &'a str,
    /// The person asked for this renewal, with `vapor harness renew` or the Renew
    /// action. Only then may Vapor show the sign-in page for the person to sign in;
    /// an automatic renewal brings a window forward only to click Authorize, and
    /// needs an existing browser profile.
    pub interactive: bool,
    /// Whether the person asked for the window again. It says so once for each time.
    pub again: &'a (dyn Fn() -> bool + Sync),
    /// Whether to stop now, because the daemon is shutting down.
    pub cancelled: &'a (dyn Fn() -> bool + Sync),
}

/// Why a renewal stopped, and whether the person has to sign in to Claude in the
/// browser profile first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub reason: String,
    pub sign_in: bool,
}

impl Failure {
    fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            sign_in: false,
        }
    }

    fn sign_in(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            sign_in: true,
        }
    }
}

pub use crate::browser::SignInProgress as Progress;

pub fn renew_message(label: &str) -> String {
    format!("Renewing the Claude Code sign-in for {label}.")
}

pub fn sign_in_message(email: &str) -> String {
    format!(
        "Use Vapor Browser. Sign in as {email}. If Claude asks for a code, open the email link in another browser and paste the code in the original form."
    )
}

fn browser_message(email: &str) -> String {
    format!(
        "Open Claude’s email link in another browser. If it opened here, choose “Copy code”, then Back. Sign in as {email}."
    )
}

impl EmailStep {
    fn message(self, email: &str) -> String {
        match self {
            Self::SignIn => sign_in_message(email),
            Self::EmailForm => format!(
                "Use Vapor Browser. Choose “Continue with email” for {email}. Open the newest link in another browser, then return to enter the code."
            ),
            Self::CodeField => format!(
                "Use Vapor Browser. Paste the code into “Enter verification code” and choose “Verify email address”. To get the code, open the newest link sent to {email} in another browser."
            ),
            Self::CodeShown => format!(
                "Copy code. Go Back in Vapor Browser. If you see “Continue with email”, request a new link for {email}. Open it in another browser."
            ),
        }
    }
}

pub const WRONG_ACCOUNT: &str = "This browser profile is signed in to a different Claude account.";
/// Claude chooses the organization on its own; the authorize page offers no choice.
pub const ORG_CHANGED: &str = "Claude Code reports a different organization after renewal. Before resuming work, select the intended organization. Choose “Use Claude Code…” in Needs you or run /login in a session for this login.";
pub const SHORT_SIGN_IN: &str = "The new Claude sign-in is already due for renewal.";
pub const NOT_RUNNING: &str = "Vapor Browser is not running. Open it and try again.";
pub const NOT_OPENED: &str = "Vapor Browser could not open the sign-in page.";
pub const NOT_SHOWN: &str = "Vapor Browser could not show the sign-in window.";
pub const SIGNED_OUT_PROFILE: &str =
    "The Vapor Browser profile for this harness is not signed in to Claude.";
pub const STOPPED: &str = "Vapor stopped the renewal because the daemon is shutting down.";

/// Checks, before Claude Code starts, that Vapor Browser answers and, for an
/// automatic renewal, that the harness's profile exists. Browser error text is
/// never copied into a reason: it can quote the sign-in URL.
pub fn preflight<T: BrowserTransport + ?Sized>(
    client: &T,
    who: &Renewal<'_>,
) -> Result<(), Failure> {
    let profiles = client
        .list_connected_profiles(client.now() + PAGE_TIMEOUT)
        .map_err(|_| Failure::new(NOT_RUNNING))?;
    if !who.interactive && !profiles.iter().any(|p| p == who.profile) {
        return Err(Failure::sign_in(SIGNED_OUT_PROFILE));
    }
    Ok(())
}

/// Opens `url` in the harness's profile and drives the page until `process` exits.
/// `Ok(())` means the CLI exited 0; the caller still checks the new status.
pub fn drive<T: BrowserTransport + ?Sized, P: LoginProcess + ?Sized>(
    client: &T,
    process: &mut P,
    url: &str,
    who: &Renewal<'_>,
    progress: &mut dyn FnMut(Progress),
) -> Result<(), Failure> {
    let start = client.now();
    let deadline = start + LOGIN_TIMEOUT;
    // Browser errors are dropped, never quoted: Vapor Browser's navigation errors
    // include the URL, which carries OAuth state.
    let tab = client
        .open_sign_in_tab(url, who.profile, start + PAGE_TIMEOUT)
        .map_err(|_| Failure::new(NOT_OPENED))?;
    let mut window = SignInTab::new(client, &tab);
    let mut authorize_since: Option<Instant> = None;
    let mut clicked_at: Option<Instant> = None;
    let mut reported = None;
    let mut known = false;
    loop {
        if let Some(success) = process.try_wait() {
            return if success {
                Ok(())
            } else {
                Err(Failure::new(
                    "Claude Code exited before the sign-in finished.",
                ))
            };
        }
        if (who.cancelled)() {
            return Err(Failure::new(STOPPED));
        }
        let now = client.now();
        if now >= deadline {
            return Err(Failure::new(
                "Sign-in timed out after 10 minutes. Choose Renew sign-in and request a new code.",
            ));
        }
        let again = who.interactive && (who.again)();
        window.poll(again, deadline).map_err(Failure::new)?;
        if again && reported == Some(EmailStep::CodeField) && !(who.cancelled)() {
            // Reopening verified the handoff. Recheck the page in the same
            // operation that focuses the field. The person enters the code.
            let _ = client.eval_js(&tab.id, FOCUS_CODE_JS, window.inspect_by(deadline));
        }
        if clicked_at.is_some_and(|at| now.saturating_duration_since(at) >= AFTER_CLICK_TIMEOUT) {
            return Err(Failure::new(
                "Claude Code did not finish after Authorize. In Needs you, choose “Use Claude Code…” to sign in.",
            ));
        }
        let page = client
            .eval_js(&tab.id, PAGE_INSPECTION_JS, window.inspect_by(deadline))
            .ok()
            .and_then(|v| serde_json::from_str::<PageObservation>(v.as_str()?).ok());
        let state = page
            .as_ref()
            .map_or(PageState::Loading, |p| classify(p, who.email));
        match state {
            // Consent can lead to a verification page. Keep looking for
            // that request, but never press Authorize a second time.
            _ if clicked_at.is_some() && state != PageState::SignIn => {}
            PageState::Done => known = true,
            PageState::WrongAccount => return Err(Failure::sign_in(WRONG_ACCOUNT)),
            PageState::Refused(reason) => return Err(Failure::new(reason)),
            PageState::SignIn => {
                if !who.interactive {
                    return Err(Failure::sign_in(SIGNED_OUT_PROFILE));
                }
                known = true;
                authorize_since = None;
                if let Some(at) = &mut clicked_at {
                    // Time spent verifying counts against the ten-minute
                    // login limit, not the shorter wait for the callback.
                    *at = now;
                }
                if !window.waiting() {
                    window
                        .show(browser_message(who.email), deadline)
                        .map_err(|_| Failure::new(NOT_SHOWN))?;
                }
            }
            PageState::Authorize { enabled } => {
                known = true;
                if !window.shown {
                    window
                        .verify(deadline)
                        .map_err(|_| Failure::new(NOT_SHOWN))?;
                    client
                        .show_window(
                            &tab.id,
                            true,
                            Some(&renew_message(who.label)),
                            window.inspect_by(deadline),
                        )
                        .map_err(|_| Failure::new(NOT_SHOWN))?;
                    window.shown = true;
                }
                let since = *authorize_since.get_or_insert(now);
                if enabled
                    && window
                        .click(&authorize_click_js(who.email), deadline, who.cancelled)
                        .map_err(Failure::new)?
                {
                    clicked_at = Some(now);
                } else if now.saturating_duration_since(since) >= ENABLE_TIMEOUT {
                    return Err(Failure::new(
                        "The Authorize button did not become available.",
                    ));
                }
            }
            PageState::Loading => {
                if !known && now.saturating_duration_since(start) >= PAGE_TIMEOUT {
                    return Err(Failure::new("The Claude sign-in page did not load."));
                }
            }
        }
        // [queue.next] Follow redirects without raising the window over the
        // person's email. Keep the last prompt through an unreadable page.
        if window.waiting()
            && let Some(step) = page.as_ref().map(PageObservation::email_step)
            && reported != Some(step)
        {
            reported = Some(step);
            progress(Progress {
                message: step.message(who.email),
                remaining: deadline.saturating_duration_since(client.now()),
                code_field: step == EmailStep::CodeField,
            });
        }
        client.sleep(PAGE_POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::{Cell, RefCell};

    const EMAIL: &str = "builder@example.org";

    fn authorize(email: &str, disabled: bool) -> PageObservation {
        PageObservation {
            origin: AUTHORIZE_ORIGIN.into(),
            path: AUTHORIZE_PATH.into(),
            logged_in_as: vec![email.into()],
            buttons: vec![
                PageButton {
                    text: "Authorize".into(),
                    disabled,
                },
                PageButton {
                    text: "Decline".into(),
                    disabled: false,
                },
                PageButton {
                    text: "Switch account".into(),
                    disabled: false,
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn expiry_is_read_only_from_a_signed_in_status() {
        let status = json!({"loggedIn": true, "loginExpiresAt": "2026-12-12T08:34:15.921Z"});
        assert_eq!(expires_at(&status), Some(1_797_064_455));
        assert_eq!(
            expires_at(&json!({"loggedIn": false, "loginExpiresAt": "2026-12-12T08:34:15Z"})),
            None
        );
        assert_eq!(expires_at(&json!({"loggedIn": true})), None);
        assert_eq!(
            expires_at(&json!({"loggedIn": true, "loginExpiresAt": "soon"})),
            None
        );
        assert_eq!(remaining(1_000 + 2 * 86_400 + 5, 1_000), "2d");
        assert_eq!(remaining(1_000 + 5 * 3_600, 1_000), "5h");
        assert_eq!(remaining(1_000 + 61, 1_000), "2m");
        assert_eq!(remaining(1_000, 2_000), "expired");
    }

    #[test]
    fn renew_a_week_before_the_latest_end_or_a_day_before_the_earliest() {
        const DAY: u64 = 86_400;
        let mut status = json!({"loggedIn": true, "loginExpiresAt": "2026-12-12T08:34:15Z"});
        let latest = 1_797_064_455;
        for (earlier, days) in [
            ("soon", 7),
            ("2026-12-09T08:34:15Z", 7),
            ("2026-12-02T08:34:15Z", 11),
        ] {
            status["loginExpiresAtEarliest"] = earlier.into();
            let expiry = Expiry::from_status(&status).unwrap();
            assert_eq!(expiry.latest, latest);
            assert_eq!(expiry.renew_at(), latest - days * DAY);
        }
        status["loggedIn"] = false.into();
        assert!(Expiry::from_status(&status).is_none());
    }

    #[test]
    fn a_renewal_counts_only_for_the_same_account_with_a_later_expiry() {
        let before = Signer::from_status(&json!({
            "loggedIn": true, "email": "Builder@Example.org", "orgId": "org-1",
            "loginExpiresAt": "2026-12-12T08:34:15Z"
        }))
        .unwrap();
        assert_eq!(before.email, EMAIL);
        let after = |email: &str, org: &str, at: &str| json!({"loggedIn": true, "email": email, "orgId": org, "loginExpiresAt": at});
        let now = 1_797_000_000;
        assert_eq!(
            before.renewed_by(Some(&after(EMAIL, "org-1", "2027-01-09T08:34:15Z")), now),
            Ok(Expiry::from(1_799_483_655))
        );
        let mut range = after(EMAIL, "org-1", "2027-01-09T08:34:15Z");
        range["loginExpiresAtEarliest"] = "2026-12-12T08:34:15Z".into();
        assert_eq!(
            before.renewed_by(Some(&range), now),
            Err(SHORT_SIGN_IN.into())
        );
        // A sign-in that lands inside the window again would renew on every pass.
        assert_eq!(
            before.renewed_by(
                Some(&after(EMAIL, "org-1", "2027-01-09T08:34:15Z")),
                1_799_483_655 - 7 * 86_400
            ),
            Err(SHORT_SIGN_IN.into())
        );
        assert_eq!(
            before.renewed_by(Some(&after(EMAIL, "org-2", "2027-01-09T08:34:15Z")), now),
            Err(ORG_CHANGED.into())
        );
        assert!(ORG_CHANGED.contains("/login"));
        for wrong in [
            after("other@example.org", "org-1", "2027-01-09T08:34:15Z"),
            after(EMAIL, "org-2", "2027-01-09T08:34:15Z"),
            after(EMAIL, "org-1", "2026-12-12T08:34:15Z"),
            json!({"loggedIn": false}),
        ] {
            assert!(before.renewed_by(Some(&wrong), now).is_err(), "{wrong}");
        }
        assert!(before.renewed_by(None, now).is_err());
        assert!(Signer::from_status(&json!({"loggedIn": true, "email": "no-at"})).is_none());
    }

    // [queue.next] Renewing can be the first thing a person does on this machine.
    #[test]
    fn a_sign_in_with_a_missing_or_changed_account_needs_no_session_to_recover() {
        let before = Signer {
            email: EMAIL.into(),
            org_id: Some("work".into()),
            expiry: None,
        };
        for after in [
            None,
            Some(json!({"loggedIn": false})),
            Some(json!({"loggedIn": true, "email": "other@example.org", "orgId": "work"})),
            Some(json!({"loggedIn": true, "email": EMAIL, "orgId": "other"})),
        ] {
            let reason = before.renewed_by(after.as_ref(), 0).unwrap_err();
            assert!(reason.contains("Use Claude Code…"), "{reason}");
        }
    }

    #[test]
    fn only_the_expected_accounts_enabled_authorize_button_is_clickable() {
        assert_eq!(
            classify(&authorize(EMAIL, false), "BUILDER@example.org"),
            PageState::Authorize { enabled: true }
        );
        assert_eq!(
            classify(&authorize(EMAIL, true), EMAIL),
            PageState::Authorize { enabled: false }
        );
        assert_eq!(
            classify(&authorize("someone@example.org", false), EMAIL),
            PageState::WrongAccount
        );
        let mut two = authorize(EMAIL, false);
        two.logged_in_as.push("someone@example.org".into());
        assert!(matches!(classify(&two, EMAIL), PageState::Refused(_)));
        let mut doubled = authorize(EMAIL, false);
        doubled.buttons.push(PageButton {
            text: " authorize ".into(),
            disabled: false,
        });
        assert!(matches!(classify(&doubled, EMAIL), PageState::Refused(_)));
        let mut none = authorize(EMAIL, false);
        none.buttons.retain(|b| b.text != "Authorize");
        assert_eq!(
            classify(&none, EMAIL),
            PageState::Authorize { enabled: false }
        );
        let mut elsewhere = authorize(EMAIL, false);
        elsewhere.origin = "https://claude.ai.example.org".into();
        assert_eq!(classify(&elsewhere, EMAIL), PageState::Loading);
        let mut other_path = authorize(EMAIL, false);
        other_path.path = "/oauth/authorize/extra".into();
        assert_eq!(classify(&other_path, EMAIL), PageState::Loading);
        let login = PageObservation {
            origin: AUTHORIZE_ORIGIN.into(),
            path: "/login".into(),
            is_login_page: true,
            ..PageObservation::default()
        };
        assert_eq!(classify(&login, EMAIL), PageState::SignIn);
        let done = PageObservation {
            origin: SUCCESS_ORIGIN.into(),
            path: SUCCESS_PATH.into(),
            ..PageObservation::default()
        };
        assert_eq!(classify(&done, EMAIL), PageState::Done);
        let challenge = PageObservation {
            is_challenge_page: true,
            ..authorize(EMAIL, false)
        };
        assert_eq!(classify(&challenge, EMAIL), PageState::SignIn);
        let wrong = PageObservation {
            is_challenge_page: true,
            ..authorize("other@example.org", false)
        };
        assert_eq!(classify(&wrong, EMAIL), PageState::WrongAccount);
        let unknown = PageObservation {
            origin: "https://claude.ai.example.org".into(),
            ..challenge
        };
        assert_eq!(classify(&unknown, EMAIL), PageState::Loading);
    }

    #[test]
    fn the_click_expression_repeats_every_guard_in_the_page() {
        let js = authorize_click_js("Builder@Example.org");
        for needle in [
            "location.origin !== 'https://claude.ai'",
            "'/oauth/authorize'",
            "\"builder@example.org\"",
            "emails.size !== 1",
            "matches.length !== 1",
            "aria-disabled",
            "\"decline\"",
            "\"switch\"",
            "el.click()",
        ] {
            assert!(js.contains(needle), "{needle}");
        }
        for expression in [PAGE_INSPECTION_JS, &js] {
            assert!(
                expression
                    .split(".click()")
                    .next()
                    .unwrap()
                    .contains(verification!())
            );
            assert!(!expression.contains(".value"));
            assert!(!expression.contains("location.href"));
            assert!(!expression.contains("location.search"));
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(64))]
        // [queue.next] Only Claude's matching page can change the instructions.
        #[test]
        fn email_directions_require_the_expected_origin_and_path(
            suffix in proptest::prop_oneof![
                proptest::strategy::Just(String::new()),
                proptest::strategy::Just("/".to_owned()),
                ".{1,20}",
            ],
            on_login: bool,
            field: bool,
        ) {
            let path = if on_login { "/login" } else { "/magic-link" };
            let mut page: PageObservation = serde_json::from_value(json!({
                "origin": AUTHORIZE_ORIGIN,
                "path": format!("{path}{suffix}"),
                "isLoginPage": true,
                "emailStep": if field { "codeField" } else { "codeShown" },
            })).unwrap();
            let expected = if field == on_login && matches!(suffix.as_str(), "" | "/") {
                page.email_step
            } else {
                EmailStep::SignIn
            };
            proptest::prop_assert_eq!(page.email_step(), expected);
            page.origin.push_str(".example.org");
            proptest::prop_assert_eq!(page.email_step(), EmailStep::SignIn);
            proptest::prop_assert_eq!(classify(&page, EMAIL), PageState::Loading);
        }
    }

    // [queue.next] The form may have changed since Needs you was drawn.
    #[test]
    fn the_email_form_leaves_code_entry_to_the_person() {
        for expression in [PAGE_INSPECTION_JS, FOCUS_CODE_JS] {
            assert!(expression.contains(email_field!()));
            for disallowed in [
                ".value",
                ".click(",
                ".submit(",
                "location.href",
                "location.search",
                "location.hash",
            ] {
                assert!(!expression.contains(disallowed), "{disallowed}");
            }
        }
        assert!(!PAGE_INSPECTION_JS.contains(".focus("));
        assert!(FOCUS_CODE_JS.contains("field.focus()"));

        // CI runs the same expressions in Chrome after the timed tests.
        if let Some(path) = std::env::var_os("VAPOR_TEST_CLAUDE_PAGE") {
            use std::io::Write;
            let page = include_str!("../tests/claude_email.html")
                .replace("/* inspect */", PAGE_INSPECTION_JS)
                .replace("/* focus */", FOCUS_CODE_JS);
            fs::File::create_new(path)
                .unwrap()
                .write_all(page.as_bytes())
                .unwrap();
        }
    }

    /// A page that walks through `pages` one inspection at a time and stays on the
    /// last, with virtual time.
    struct MockBrowser {
        now: Cell<Instant>,
        profiles: Vec<String>,
        pages: RefCell<Vec<PageObservation>>,
        clicks: Cell<usize>,
        focuses: Cell<usize>,
        shown: RefCell<Vec<(bool, Option<String>)>>,
        opened: Cell<usize>,
        closed: Cell<usize>,
        down: bool,
        open_error: bool,
        handoff: Cell<Result<crate::browser::SignInState, crate::browser::SignInError>>,
        miss_next_poll: Cell<bool>,
        miss_next_inspection: Cell<bool>,
    }

    impl MockBrowser {
        fn new(pages: Vec<PageObservation>) -> Self {
            Self {
                now: Cell::new(Instant::now()),
                profiles: vec!["claude:work".into()],
                pages: RefCell::new(pages),
                clicks: Cell::new(0),
                focuses: Cell::new(0),
                shown: RefCell::default(),
                opened: Cell::new(0),
                closed: Cell::new(0),
                down: false,
                open_error: false,
                handoff: Cell::new(Ok(crate::browser::SignInState::Waiting)),
                miss_next_poll: Cell::new(false),
                miss_next_inspection: Cell::new(false),
            }
        }
    }

    impl BrowserTransport for MockBrowser {
        fn now(&self) -> Instant {
            self.now.get()
        }
        fn sleep(&self, duration: Duration) {
            self.now.set(self.now.get() + duration);
        }
        fn list_connected_profiles(&self, _: Instant) -> Result<Vec<String>, String> {
            if self.down {
                return Err("failed connecting to vapor-browser at 127.0.0.1:7846: refused".into());
            }
            Ok(self.profiles.clone())
        }
        fn open_tab(&self, url: &str, profile: &str, _: Instant) -> Result<String, String> {
            assert_eq!(profile, "claude:work");
            assert!(url.starts_with("https://claude.com/"));
            if self.open_error {
                return Err(format!(
                    "Navigation timed out while loading '{url}&state=secret'"
                ));
            }
            self.opened.set(self.opened.get() + 1);
            Ok("tab-1".into())
        }
        fn eval_js(&self, tab: &str, expression: &str, _: Instant) -> Result<Value, String> {
            assert_eq!(tab, "tab-1");
            if expression == FOCUS_CODE_JS {
                self.focuses.set(self.focuses.get() + 1);
                return Ok(Value::Bool(true));
            }
            if expression == PAGE_INSPECTION_JS && self.miss_next_inspection.replace(false) {
                return Err("The page is loading.".into());
            }
            if expression.contains("el.click()") {
                let pages = self.pages.borrow();
                let page = pages.first().unwrap();
                let ok = classify(page, EMAIL) == PageState::Authorize { enabled: true };
                if ok {
                    self.clicks.set(self.clicks.get() + 1);
                }
                return Ok(Value::Bool(ok));
            }
            let mut pages = self.pages.borrow_mut();
            let page = if pages.len() > 1 {
                pages.remove(0)
            } else {
                pages[0].clone()
            };
            Ok(Value::String(serde_json::to_string(&page).unwrap()))
        }
        fn close_tab(&self, _: &str) {
            self.closed.set(self.closed.get() + 1);
        }
        fn present_sign_in(
            &self,
            tab: &str,
            _: &str,
            message: &str,
            _: bool,
            by: Instant,
        ) -> Result<Option<String>, crate::browser::SignInError> {
            self.handoff.get()?;
            self.show_window(tab, true, Some(message), by).unwrap();
            Ok(None)
        }
        fn sign_in_state(
            &self,
            _: &crate::browser::SignInPage,
            _: Option<&str>,
            _: Instant,
        ) -> Result<crate::browser::SignInState, crate::browser::SignInError> {
            if self.miss_next_poll.replace(false) {
                return Err(crate::browser::SignInError::Unavailable);
            }
            self.handoff.get()
        }
        fn show_window(
            &self,
            _: &str,
            visible: bool,
            message: Option<&str>,
            _: Instant,
        ) -> Result<(), String> {
            self.shown
                .borrow_mut()
                .push((visible, message.map(str::to_owned)));
            Ok(())
        }
    }

    /// Exits 0 once the browser has clicked, or never.
    struct MockLogin<'a> {
        browser: &'a MockBrowser,
        exits_after_click: bool,
    }

    impl LoginProcess for MockLogin<'_> {
        fn try_wait(&mut self) -> Option<bool> {
            (self.exits_after_click && self.browser.clicks.get() > 0).then_some(true)
        }
    }

    const AUTO: bool = false;
    const PERSON: bool = true;

    fn who(interactive: bool) -> Renewal<'static> {
        Renewal {
            profile: "claude:work",
            label: "Work",
            email: EMAIL,
            interactive,
            again: &|| false,
            cancelled: &|| false,
        }
    }

    const URL: &str = "https://claude.com/cai/oauth/authorize?fixture=1";

    #[test]
    fn an_enabled_authorize_button_is_clicked_once_and_the_window_hidden() {
        let loading = PageObservation::default();
        let browser = MockBrowser::new(vec![
            loading,
            authorize(EMAIL, true),
            authorize(EMAIL, false),
        ]);
        let mut login = MockLogin {
            browser: &browser,
            exits_after_click: true,
        };
        let mut reported = Vec::new();
        let result = drive(&browser, &mut login, URL, &who(AUTO), &mut |p| {
            reported.push(p)
        });
        assert_eq!(result, Ok(()));
        assert_eq!(browser.clicks.get(), 1);
        assert_eq!(browser.opened.get(), 1);
        assert_eq!(browser.closed.get(), 1);
        assert_eq!(
            *browser.shown.borrow(),
            vec![
                (
                    true,
                    Some("Renewing the Claude Code sign-in for Work.".into())
                ),
                (false, None)
            ]
        );
        assert!(reported.is_empty());
    }

    #[test]
    fn a_button_that_never_enables_falls_back_without_a_click() {
        let browser = MockBrowser::new(vec![authorize(EMAIL, true)]);
        let mut login = MockLogin {
            browser: &browser,
            exits_after_click: true,
        };
        let result = drive(&browser, &mut login, URL, &who(AUTO), &mut |_| {});
        assert_eq!(
            result,
            Err(Failure::new(
                "The Authorize button did not become available."
            ))
        );
        assert_eq!(browser.clicks.get(), 0);
        assert_eq!(browser.closed.get(), 1);
        assert_eq!(
            browser.shown.borrow().last(),
            Some(&(false, None)),
            "the window hides when the renewal stops"
        );
    }

    // Regression: a profile signed in to another account must never be authorized for
    // this harness, and the window is not brought forward for it.
    #[test]
    fn a_different_account_aborts_without_showing_or_clicking() {
        let browser = MockBrowser::new(vec![authorize("someone@example.org", false)]);
        let mut login = MockLogin {
            browser: &browser,
            exits_after_click: true,
        };
        let result = drive(&browser, &mut login, URL, &who(AUTO), &mut |_| {});
        assert_eq!(result, Err(Failure::sign_in(WRONG_ACCOUNT)));
        assert_eq!(browser.clicks.get(), 0);
        assert!(browser.shown.borrow().is_empty());
        assert_eq!(browser.closed.get(), 1);
    }

    #[test]
    fn a_sign_in_page_shows_the_window_and_reports_it() {
        let login_page = PageObservation {
            origin: AUTHORIZE_ORIGIN.into(),
            path: "/login".into(),
            is_login_page: true,
            ..PageObservation::default()
        };
        let browser = MockBrowser::new(vec![
            login_page.clone(),
            login_page,
            authorize(EMAIL, false),
        ]);
        let mut login = MockLogin {
            browser: &browser,
            exits_after_click: true,
        };
        let mut reported = Vec::new();
        let result = drive(&browser, &mut login, URL, &who(PERSON), &mut |p| {
            reported.push(p)
        });
        assert_eq!(result, Ok(()));
        assert_eq!(
            reported,
            [Progress {
                message: sign_in_message(EMAIL),
                remaining: LOGIN_TIMEOUT,
                code_field: false,
            }]
        );
        assert_eq!(
            browser.shown.borrow()[0],
            (true, Some(browser_message(EMAIL)))
        );
        assert_eq!(browser.clicks.get(), 1);
    }

    #[test]
    fn an_automatic_renewal_needs_an_existing_profile() {
        let mut browser = MockBrowser::new(vec![authorize(EMAIL, false)]);
        browser.profiles.clear();
        let failure = preflight(&browser, &who(AUTO)).unwrap_err();
        assert_eq!(failure, Failure::sign_in(SIGNED_OUT_PROFILE));
        assert_eq!(preflight(&browser, &who(PERSON)), Ok(()));
        assert_eq!(browser.opened.get(), 0);
        let mut down = MockBrowser::new(vec![]);
        down.down = true;
        assert_eq!(
            preflight(&down, &who(PERSON)),
            Err(Failure::new(NOT_RUNNING)),
            "no socket error text"
        );
    }

    // Regression: an automatic renewal never brings a sign-in page forward; only a
    // renewal the person asked for does.
    #[test]
    fn an_automatic_renewal_never_shows_a_sign_in_page() {
        let login_page = PageObservation {
            origin: AUTHORIZE_ORIGIN.into(),
            path: "/login".into(),
            is_login_page: true,
            ..PageObservation::default()
        };
        let browser = MockBrowser::new(vec![login_page]);
        let mut login = MockLogin {
            browser: &browser,
            exits_after_click: true,
        };
        let mut reported = Vec::new();
        let result = drive(&browser, &mut login, URL, &who(AUTO), &mut |p| {
            reported.push(p)
        });
        assert_eq!(result, Err(Failure::sign_in(SIGNED_OUT_PROFILE)));
        assert!(browser.shown.borrow().is_empty());
        assert!(reported.is_empty());
        assert_eq!(browser.closed.get(), 1);
    }

    // Regression: Vapor Browser's navigation errors quote the URL, which carries
    // OAuth state. No reason may repeat them.
    #[test]
    fn a_browser_error_never_reaches_the_reason() {
        let mut browser = MockBrowser::new(vec![authorize(EMAIL, false)]);
        browser.open_error = true;
        let mut login = MockLogin {
            browser: &browser,
            exits_after_click: true,
        };
        let failure = drive(&browser, &mut login, URL, &who(PERSON), &mut |_| {}).unwrap_err();
        assert_eq!(failure.reason, NOT_OPENED);
        assert!(!failure.reason.contains("state="));
    }

    // The person can lose the window behind others, and then asks for it in the queue.
    #[test]
    fn a_window_that_waits_comes_forward_again_when_the_person_asks() {
        use std::sync::atomic::{AtomicU8, Ordering};
        let login_page = PageObservation {
            origin: AUTHORIZE_ORIGIN.into(),
            path: "/login".into(),
            is_login_page: true,
            ..PageObservation::default()
        };
        let mut pages = vec![login_page; 4];
        pages.push(authorize(EMAIL, false));
        let browser = MockBrowser::new(pages);
        let mut login = MockLogin {
            browser: &browser,
            exits_after_click: true,
        };
        let looks = AtomicU8::new(0);
        let asks = Renewal {
            again: &|| looks.fetch_add(1, Ordering::Relaxed) == 2,
            ..who(PERSON)
        };
        let mut reported = Vec::new();
        let result = drive(&browser, &mut login, URL, &asks, &mut |p| reported.push(p));
        assert_eq!(result, Ok(()));
        assert_eq!(
            reported,
            [Progress {
                message: sign_in_message(EMAIL),
                remaining: LOGIN_TIMEOUT,
                code_field: false,
            }]
        );
        let shown = browser.shown.borrow();
        assert_eq!(shown.iter().filter(|(visible, _)| *visible).count(), 2);
    }

    // [queue.next] Opening the email link in the sign-in tab can replace
    // the code field. Back can then return to the email form.
    #[test]
    fn the_email_link_and_the_field_that_accepts_its_code_need_different_directions() {
        let page = |path: &str, step: &str| -> PageObservation {
            serde_json::from_value(json!({
                "origin": AUTHORIZE_ORIGIN, "path": path, "isLoginPage": true,
                "emailStep": step,
            }))
            .unwrap()
        };
        let email = page("/login", "emailForm");
        let field = page("/login", "codeField");
        let link = page("/magic-link", "codeShown");
        let browser = MockBrowser::new(vec![
            email.clone(),
            field.clone(),
            field.clone(),
            link.clone(),
            link,
            email,
            field,
            authorize(EMAIL, false),
        ]);
        let mut login = MockLogin {
            browser: &browser,
            exits_after_click: true,
        };
        let mut reports = Vec::new();
        drive(&browser, &mut login, URL, &who(PERSON), &mut |p| {
            browser.miss_next_inspection.set(p.code_field);
            reports.push(p)
        })
        .unwrap();
        assert_eq!(reports.len(), 6);
        assert!(reports[0].message.contains("Continue with email"));
        assert!(reports[0].message.contains("newest"));
        assert_eq!(
            reports.iter().map(|p| p.code_field).collect::<Vec<_>>(),
            [false, true, false, false, true, false]
        );
        assert!(reports[1].message.contains("Enter verification code"));
        assert!(reports[1].message.contains("another browser"));
        assert!(reports[2].message.contains("Back"));
        assert!(reports[2].message.contains("Continue with email"));
        assert_eq!(reports[3].message, reports[0].message);
        assert!(!reports[3].message.contains("Back"));
        assert_eq!(reports[4].message, reports[1].message);
        assert!(!reports[5].message.contains("Enter verification code"));
        assert!(
            reports
                .windows(2)
                .all(|pair| pair[0].remaining > pair[1].remaining)
        );
        assert_eq!(browser.opened.get(), 1);
        assert_eq!(
            browser.shown.borrow().len(),
            2,
            "only the initial show and final hide"
        );
        assert_eq!(browser.focuses.get(), 0);
        assert_eq!(browser.clicks.get(), 1);
    }

    // [queue.next] [queue.changed]
    #[test]
    fn enter_code_only_focuses_the_original_waiting_form_on_request() {
        use crate::browser::SignInError::{Cancelled, Gone};
        use std::sync::atomic::AtomicBool;
        for lost in [None, Some(Gone), Some(Cancelled)] {
            let field = PageObservation {
                origin: AUTHORIZE_ORIGIN.into(),
                path: "/login".into(),
                is_login_page: true,
                email_step: EmailStep::CodeField,
                ..Default::default()
            };
            let browser = MockBrowser::new(vec![field.clone(), field, authorize(EMAIL, false)]);
            let mut login = MockLogin {
                browser: &browser,
                exits_after_click: true,
            };
            let again = AtomicBool::new(false);
            let asks = Renewal {
                again: &|| again.swap(false, Ordering::Relaxed),
                ..who(PERSON)
            };
            let result = drive(&browser, &mut login, URL, &asks, &mut |step| {
                if !step.code_field {
                    return;
                }
                assert_eq!(browser.focuses.get(), 0);
                if let Some(error) = lost {
                    browser.handoff.set(Err(error));
                }
                again.store(true, Ordering::Relaxed);
            });
            assert_eq!(result.is_ok(), lost.is_none());
            assert_eq!(browser.focuses.get(), usize::from(lost.is_none()));
            assert_eq!(browser.clicks.get(), usize::from(lost.is_none()));
        }
    }

    // [queue.next] The code can be on a redirect with none of the original form.
    #[test]
    fn a_sign_in_can_return_to_the_same_tab_after_a_redirect() {
        use std::sync::atomic::AtomicBool;
        for next in [
            PageObservation::default(),
            PageObservation {
                origin: AUTHORIZE_ORIGIN.into(),
                path: "/verify".into(),
                is_challenge_page: true,
                ..Default::default()
            },
            authorize(EMAIL, true),
        ] {
            let browser = MockBrowser::new(vec![
                PageObservation {
                    origin: AUTHORIZE_ORIGIN.into(),
                    path: "/login".into(),
                    is_login_page: true,
                    ..Default::default()
                },
                next,
                authorize(EMAIL, false),
            ]);
            let mut login = MockLogin {
                browser: &browser,
                exits_after_click: true,
            };
            let again = AtomicBool::new(false);
            let asks = Renewal {
                again: &|| again.swap(false, Ordering::Relaxed),
                ..who(PERSON)
            };
            let mut reports = 0;
            let result = drive(&browser, &mut login, URL, &asks, &mut |_| {
                // Losing one read of the handoff shouldn't cost the person their code.
                browser.miss_next_poll.set(true);
                again.store(true, Ordering::Relaxed);
                reports += 1;
            });
            assert_eq!(result, Ok(()));
            assert_eq!(reports, 1);
            assert_eq!(
                (
                    browser.opened.get(),
                    browser.closed.get(),
                    browser.clicks.get()
                ),
                (1, 1, 1)
            );
            let shown = browser.shown.borrow();
            assert_eq!(
                shown.iter().map(|x| x.0).collect::<Vec<_>>(),
                [true, true, false]
            );
            assert_eq!(shown[0], shown[1]);
        }
    }

    // [queue.next]
    #[test]
    fn a_sign_in_timeout_closes_the_page_and_explains_how_to_get_a_fresh_code() {
        let browser = MockBrowser::new(vec![PageObservation {
            origin: AUTHORIZE_ORIGIN.into(),
            path: "/login".into(),
            is_login_page: true,
            ..Default::default()
        }]);
        let mut login = MockLogin {
            browser: &browser,
            exits_after_click: true,
        };
        let started = browser.now();
        let failure = drive(&browser, &mut login, URL, &who(PERSON), &mut |_| {}).unwrap_err();
        assert_eq!(browser.now() - started, LOGIN_TIMEOUT);
        assert!(failure.reason.contains("10 minutes") && failure.reason.contains("new code"));
        assert_eq!(browser.closed.get(), 1);
        assert_eq!(browser.clicks.get(), 0);
    }

    // [queue.changed] The tab can change hands between polling and Authorize.
    #[test]
    fn a_sign_in_that_ended_in_the_browser_cannot_authorize_or_close_a_replacement() {
        use crate::browser::SignInError::{Cancelled, Gone};
        for state in [Cancelled, Gone] {
            let browser = MockBrowser::new(vec![
                PageObservation {
                    origin: AUTHORIZE_ORIGIN.into(),
                    path: "/verify".into(),
                    is_challenge_page: true,
                    ..Default::default()
                },
                authorize(EMAIL, false),
            ]);
            let mut login = MockLogin {
                browser: &browser,
                exits_after_click: true,
            };
            let result = drive(&browser, &mut login, URL, &who(PERSON), &mut |_| {
                browser.handoff.set(Err(state))
            });
            assert!(result.is_err());
            assert_eq!(browser.clicks.get(), 0);
            assert_eq!(browser.closed.get(), usize::from(state == Cancelled));
            assert_eq!(browser.shown.borrow().len(), 1 + browser.closed.get());
        }
    }

    // [queue.changed] The same number can name someone else's tab before the first handoff.
    #[test]
    fn a_sign_in_never_closes_or_authorizes_a_tab_reused_before_presentation() {
        use crate::browser::SignInError::{Gone, Unavailable};
        for page in [
            PageObservation {
                origin: AUTHORIZE_ORIGIN.into(),
                path: "/verify".into(),
                is_challenge_page: true,
                ..Default::default()
            },
            authorize(EMAIL, false),
        ] {
            for error in [Gone, Unavailable] {
                let browser = MockBrowser::new(vec![page.clone()]);
                browser.handoff.set(Err(error));
                let mut login = MockLogin {
                    browser: &browser,
                    exits_after_click: true,
                };
                let result = drive(&browser, &mut login, URL, &who(PERSON), &mut |_| {
                    panic!("not our window")
                });
                assert!(result.is_err());
                assert_eq!(browser.closed.get(), 0);
                assert!(browser.shown.borrow().is_empty());
                assert_eq!(browser.clicks.get(), 0);
            }
        }
    }

    #[test]
    fn a_shutdown_stops_the_renewal_and_closes_the_tab() {
        let browser = MockBrowser::new(vec![authorize(EMAIL, true)]);
        let mut login = MockLogin {
            browser: &browser,
            exits_after_click: true,
        };
        let stop = Renewal {
            cancelled: &|| true,
            ..who(AUTO)
        };
        let result = drive(&browser, &mut login, URL, &stop, &mut |_| {});
        assert_eq!(result, Err(Failure::new(STOPPED)));
        assert_eq!(browser.closed.get(), 1);
        assert_eq!(browser.clicks.get(), 0);
    }

    #[test]
    fn a_login_that_never_exits_after_the_click_times_out_after_one_click() {
        let browser = MockBrowser::new(vec![authorize(EMAIL, false)]);
        let mut login = MockLogin {
            browser: &browser,
            exits_after_click: false,
        };
        let result = drive(&browser, &mut login, URL, &who(AUTO), &mut |_| {});
        assert!(result.is_err());
        assert_eq!(browser.clicks.get(), 1);
    }

    // [queue.next] The page changes between the inspection and the click.
    #[test]
    fn a_sign_in_that_replaces_authorize_before_the_click_keeps_the_page() {
        let browser = MockBrowser::new(vec![
            authorize(EMAIL, false),
            PageObservation {
                origin: AUTHORIZE_ORIGIN.into(),
                path: "/verify".into(),
                is_challenge_page: true,
                ..Default::default()
            },
            authorize(EMAIL, false),
        ]);
        let mut login = MockLogin {
            browser: &browser,
            exits_after_click: true,
        };
        let mut steps = 0;
        drive(&browser, &mut login, URL, &who(PERSON), &mut |_| steps += 1).unwrap();
        assert_eq!(steps, 1);
        assert_eq!(browser.clicks.get(), 1);
        assert_eq!(browser.opened.get(), 1);
        assert_eq!(browser.closed.get(), 1);
    }

    // [queue.next] A redirect can ask the person to verify after Authorize.
    #[test]
    fn a_sign_in_after_authorize_keeps_the_page_and_never_clicks_twice() {
        for interactive in [AUTO, PERSON] {
            let browser = MockBrowser::new(vec![
                authorize(EMAIL, false),
                authorize(EMAIL, false),
                PageObservation {
                    origin: AUTHORIZE_ORIGIN.into(),
                    path: "/verify".into(),
                    is_challenge_page: true,
                    ..Default::default()
                },
                authorize(EMAIL, false),
            ]);
            let mut login = MockLogin {
                browser: &browser,
                exits_after_click: false,
            };
            let mut steps = 0;
            let error = drive(&browser, &mut login, URL, &who(interactive), &mut |_| {
                steps += 1
            })
            .unwrap_err();
            assert_eq!(steps, usize::from(interactive));
            if !interactive {
                assert_eq!(error, Failure::sign_in(SIGNED_OUT_PROFILE));
            }
            assert_eq!(browser.clicks.get(), 1);
            assert_eq!(browser.opened.get(), 1);
            assert_eq!(browser.closed.get(), 1);
        }
    }

    #[test]
    fn a_failed_login_discards_an_unrecognized_url() {
        let mut login = CliLogin {
            child: None,
            dir: tempfile::tempdir().unwrap().keep(),
            exited: Some(false),
        };
        let file = login.dir.join("url");
        fs::write(&file, "https://example.com/authorize").unwrap();
        assert_eq!(
            login.wait_for_url().unwrap_err(),
            "Claude Code opened a sign-in page Vapor does not recognize."
        );
        assert!(!file.exists());
        assert_eq!(login.try_wait(), Some(false));
    }

    #[test]
    fn the_cli_login_hands_its_url_to_a_private_file_and_cleans_up() {
        let fixture = std::env::temp_dir().join(format!(
            "vapor-claude-login-fixture-{}-{:016x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        fs::create_dir_all(&fixture).unwrap();
        let bin = fixture.join("claude");
        vapor_test_support::write_ready_script(
            &bin,
            r#"#!/bin/sh
[ "$1 $2 $3 $4" = "auth login --claudeai --email" ] || exit 9
[ -n "$CLAUDE_CONFIG_DIR" ] || exit 8
mode=$(ls -ld "$(dirname "$BROWSER")" | cut -c1-10)
[ "$mode" = "drwx------" ] || exit 7
"$BROWSER" "https://claude.com/cai/oauth/authorize?state=fixture&email=$5"
exit 0
"#,
            0o700,
        );
        let mut login = CliLogin::start(bin.to_str().unwrap(), &fixture, EMAIL).unwrap();
        let dir = login.dir.clone();
        // This client exits as soon as its browser helper returns. The URL must
        // survive that exit even if the reader has not had a turn to run.
        assert!(login.child.as_mut().unwrap().wait().unwrap().success());
        let url = login.wait_for_url().unwrap();
        assert_eq!(
            url,
            format!("https://claude.com/cai/oauth/authorize?state=fixture&email={EMAIL}")
        );
        assert!(
            !dir.join("url").exists(),
            "the URL file is deleted once read"
        );
        assert_eq!(login.try_wait(), Some(true));
        drop(login);
        assert!(!dir.exists(), "the private folder is removed");
        let _ = fs::remove_dir_all(&fixture);
    }
}
