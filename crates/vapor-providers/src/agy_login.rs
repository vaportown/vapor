// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Exclusive-slot sign-out and Vapor Browser Google OAuth sign-in for Antigravity (`agy`).
//!
//! Only logins that share Antigravity's native sign-in take turns here. A switch
//! signs out of the shared login and completes Google OAuth in the target
//! harness's Vapor Browser profile. Private homes stay signed in.
//!
//! Safety rules:
//! - Authorization URLs carry OAuth state. They are never logged, are stored only in a
//!   `0600` file inside a `0700` directory, and are deleted immediately upon reading and
//!   on every exit path.
//! - Vapor never types passwords, bypasses challenges, or clicks billing/cancel controls.
//!   On `https://accounts.google.com`, Vapor only clicks a single matching account tile
//!   for the harness's registered email and a single enabled `Continue` or `Allow` button
//!   when the page displays that same email.
//! - If sign-in, 2FA, or a passkey is needed, an interactive switch brings the Vapor
//!   Browser window forward with an instructional banner; an automatic switch closes
//!   the tab and reports `sign_in = true` so `vapord` opens a `needs_you` record.

use crate::browser::{BrowserTransport, SignInTab, verification_fields};
use crate::login_url::{self, WaitError};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const URL_TIMEOUT: Duration = Duration::from_secs(25);
const PAGE_POLL: Duration = Duration::from_millis(300);
const PAGE_TIMEOUT: Duration = Duration::from_secs(30);
const AFTER_CLICK_TIMEOUT: Duration = Duration::from_secs(120);
/// Maximum duration for one slot switch, including interactive owner sign-in.
pub const SWITCH_TIMEOUT: Duration = Duration::from_secs(600);

const GOOGLE_ACCOUNTS_ORIGIN: &str = "https://accounts.google.com";
/// Control labels Vapor must never click on Google OAuth pages.
pub const NEVER_CLICK: [&str; 8] = [
    "cancel",
    "deny",
    "remove",
    "use another",
    "switch",
    "billing",
    "upgrade",
    "buy",
];

static SEQ: AtomicU64 = AtomicU64::new(0);

/// Abstract driver for switching a host-exclusive login slot on any provider.
pub trait SlotAuthDriver: Send + Sync {
    /// Checks Vapor Browser reachability and profile readiness before signing out.
    fn preflight(
        &self,
        browser: &dyn BrowserTransport,
        target: &SlotSwitchTarget<'_>,
    ) -> Result<(), SwitchFailure> {
        preflight(browser, target)
    }
    /// Signs out of the host's currently active exclusive slot.
    fn sign_out(&self, home_dir: &Path) -> Result<(), String>;
    /// Completes browser-backed sign-in for `target` through `browser`.
    fn sign_in(
        &self,
        browser: &dyn BrowserTransport,
        home_dir: &Path,
        target: &SlotSwitchTarget<'_>,
        progress: &mut dyn FnMut(SwitchProgress),
    ) -> Result<(), SwitchFailure>;
}

/// Target harness identity and Vapor Browser profile for one slot switch.
pub struct SlotSwitchTarget<'a> {
    /// Vapor Browser profile name (typically the harness ID, e.g. `antigravity:work`).
    pub browser_profile: &'a str,
    /// Human-readable harness label for window banners.
    pub label: &'a str,
    /// Expected Google email address for the target harness.
    pub email: &'a str,
    /// `true` when triggered directly by a person (`vapor harness switch`).
    /// Only interactive switches bring a sign-in page forward for the person.
    pub interactive: bool,
    /// One request to return to this switch's page.
    pub again: &'a (dyn Fn() -> bool + Sync),
    /// Returns `true` if the daemon is shutting down.
    pub cancelled: &'a (dyn Fn() -> bool + Sync),
}

pub use crate::browser::SignInProgress as SwitchProgress;

/// Failure returned when a slot switch cannot complete automatically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchFailure {
    pub reason: String,
    pub sign_in: bool,
}

impl SwitchFailure {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            sign_in: false,
        }
    }

    pub fn sign_in(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            sign_in: true,
        }
    }
}

pub const NOT_RUNNING: &str = "Vapor Browser is not running. Open it and try again.";
pub const NOT_OPENED: &str = "Vapor Browser could not open the Google sign-in page.";
pub const NOT_SHOWN: &str = "Vapor Browser could not show the Google sign-in window.";
pub const SIGNED_OUT_PROFILE: &str =
    "The Vapor Browser profile for this harness is not signed in to Google.";
pub const WRONG_GOOGLE_SIGN_IN: &str =
    "This Vapor Browser profile is signed in to a different Google email.";
pub const STOPPED: &str = "Vapor stopped the harness switch because the daemon is shutting down.";

#[must_use]
pub fn sign_in_message(email: &str) -> String {
    format!("Use Vapor Browser. Enter codes on Google’s page. Sign in as {email} for Antigravity.")
}

/// One visible button observed on the OAuth page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageButton {
    pub text: String,
    pub disabled: bool,
}

/// Structured summary read from the active Vapor Browser tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GooglePageObservation {
    pub origin: String,
    pub path: String,
    pub emails: Vec<String>,
    pub has_password_or_email_input: bool,
    pub is_challenge_page: bool,
    pub is_success_page: bool,
    pub buttons: Vec<PageButton>,
}

/// Classification of the current Google OAuth tab state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GooglePageState {
    Loading,
    ChooseAccount,
    ConsentReady,
    ConsentDisabled,
    SignInRequired,
    WrongEmail,
    Success,
    Refused(String),
}

fn is_exact_loopback_origin(origin: &str) -> bool {
    origin == "http://127.0.0.1"
        || origin.starts_with("http://127.0.0.1:")
        || origin == "http://localhost"
        || origin.starts_with("http://localhost:")
}

// Check the same paths again at click time. Other Google pages can have
// the expected address and a Continue button, including a verification step.
const CHOOSERS: [&str; 2] = ["/accountchooser", "/oauthchooseaccount"];
const AUTH: &str = "/o/oauth2/v2/auth";
const CONSENT: [&str; 4] = ["/oauth/consent", "/signin/oauth/id", AUTH, "/o/oauth2/auth"];

/// Pure classifier for one Google OAuth page snapshot.
#[must_use]
pub fn classify_google_page(obs: &GooglePageObservation, expected_email: &str) -> GooglePageState {
    let expected = expected_email.trim().to_ascii_lowercase();
    if obs.origin.is_empty() {
        return GooglePageState::Loading;
    }
    if is_exact_loopback_origin(&obs.origin) {
        return GooglePageState::Success;
    }
    if obs.origin != GOOGLE_ACCOUNTS_ORIGIN {
        return GooglePageState::Loading;
    }
    if obs.is_success_page {
        return GooglePageState::Success;
    }
    if obs.is_challenge_page {
        return GooglePageState::SignInRequired;
    }
    if obs.has_password_or_email_input {
        return GooglePageState::SignInRequired;
    }

    let mut normalized_emails: Vec<String> = obs
        .emails
        .iter()
        .map(|e| e.trim().to_ascii_lowercase())
        .filter(|e| !e.is_empty())
        .collect();
    normalized_emails.sort();
    normalized_emails.dedup();
    let matches_expected = normalized_emails.iter().filter(|e| **e == expected).count();

    let lower_path = obs.path.trim_end_matches('/').to_ascii_lowercase();
    let is_chooser = CHOOSERS.iter().any(|path| lower_path.ends_with(path));
    let is_consent = CONSENT.iter().any(|path| lower_path.ends_with(path));

    if is_chooser {
        if matches_expected == 1 {
            return GooglePageState::ChooseAccount;
        }
        if !normalized_emails.is_empty() && matches_expected == 0 {
            return GooglePageState::WrongEmail;
        }
        return GooglePageState::SignInRequired;
    }

    if is_consent {
        if normalized_emails.is_empty() {
            return GooglePageState::Loading;
        }
        if normalized_emails.len() != 1 || matches_expected != 1 {
            return GooglePageState::WrongEmail;
        }
        let matching_buttons: Vec<&PageButton> = obs
            .buttons
            .iter()
            .filter(|b| is_allow_or_continue_label(&b.text))
            .collect();
        if matching_buttons.len() == 1 {
            return if matching_buttons[0].disabled {
                GooglePageState::ConsentDisabled
            } else {
                GooglePageState::ConsentReady
            };
        }
        if matches_expected == 1 && lower_path.ends_with(AUTH) {
            return GooglePageState::ChooseAccount;
        }
        return GooglePageState::Loading;
    }

    if obs
        .buttons
        .iter()
        .any(|b| is_allow_or_continue_label(&b.text))
    {
        return GooglePageState::SignInRequired;
    }

    GooglePageState::Loading
}

fn is_allow_or_continue_label(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    if NEVER_CLICK.iter().any(|bad| lower.contains(bad)) {
        return false;
    }
    matches!(lower.as_str(), "continue" | "allow")
}

// Check the same controls at the moment of the click. A redirect can
// replace a chooser or consent page after the observation.
macro_rules! google_inputs {
    () => {
        r#"Array.from(document.querySelectorAll('input[type="password"], input[type="email"], input[name="identifier"]')).some(isVisible)"#
    };
}

macro_rules! google_challenge {
    () => {
        concat!(
            r#"Array.from(document.querySelectorAll('"#,
            verification_fields!(),
            r#"')).some(isVisible) ||
    (location.pathname || '').toLowerCase().includes('/challenge/') ||
    /2-step\s+verification|verify\s+it[’']s\s+you|use\s+your\s+passkey/i.test(document.body ? document.body.innerText : '')"#
        )
    };
}

/// Read-only JavaScript snippet inspecting the Google OAuth tab.
pub const GOOGLE_PAGE_INSPECTION_JS: &str = concat!(
    r#"(() => {
  const normalize = (s) => (s || '').replace(/\s+/g, ' ').trim();
  const isVisible = (el) => {
    const style = window.getComputedStyle(el);
    if (!style || style.display === 'none' || style.visibility === 'hidden' || style.opacity === '0') return false;
    const rect = el.getBoundingClientRect();
    return rect.width > 0 && rect.height > 0;
  };
  const body = normalize(document.body ? document.body.innerText : '');
  const lowerBody = body.toLowerCase();
  const emails = new Set();
  for (const el of document.querySelectorAll('[data-identifier], [data-email]')) {
    const val = (el.getAttribute('data-identifier') || el.getAttribute('data-email') || '').trim().toLowerCase();
    if (val.includes('@')) emails.add(val);
  }
  const re = /\b([A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,})\b/g;
  let m;
  while ((m = re.exec(body)) !== null) emails.add(m[1].toLowerCase());
  const path = location.pathname || '';
  const hasPasswordOrEmailInput = "#,
    google_inputs!(),
    r#";
  const isChallengePage = "#,
    google_challenge!(),
    r#";
  const isSuccessPage =
    (location.hostname === '127.0.0.1' || location.hostname === 'localhost') ||
    lowerBody.includes('authentication successful') ||
    lowerBody.includes('you can close this tab') ||
    lowerBody.includes('signed in successfully');
  const buttons = isChallengePage || hasPasswordOrEmailInput ? [] : Array.from(document.querySelectorAll('button, [role="button"]'))
    .filter(isVisible)
    .map((el) => ({
      text: normalize(el.innerText || el.textContent || el.getAttribute('aria-label') || ''),
      disabled: Boolean(el.disabled || el.getAttribute('aria-disabled') === 'true')
    }));
  return JSON.stringify({
    origin: location.origin || '',
    path,
    emails: Array.from(emails),
    hasPasswordOrEmailInput,
    isChallengePage,
    isSuccessPage,
    buttons
  });
})();"#
);

/// Clicks the single visible Google account tile matching `expected_email`.
#[must_use]
pub fn select_google_account_js(expected_email: &str) -> String {
    let verification = concat!(google_inputs!(), " || ", google_challenge!());
    let paths = serde_json::to_string(&[CHOOSERS[0], CHOOSERS[1], AUTH]).expect("paths");
    let email = serde_json::to_string(&expected_email.trim().to_ascii_lowercase()).expect("string");
    format!(
        r#"(() => {{
  if (location.origin !== '{GOOGLE_ACCOUNTS_ORIGIN}') return false;
  const path = (location.pathname || '').toLowerCase().replace(/\/+$/, '');
  if (!{paths}.some(p => path.endsWith(p))) return false;
  const expected = {email};
  const isVisible = (el) => {{
    const style = window.getComputedStyle(el);
    if (!style || style.display === 'none' || style.visibility === 'hidden' || style.opacity === '0') return false;
    const rect = el.getBoundingClientRect();
    return rect.width > 0 && rect.height > 0;
  }};
  if ({verification}) return false;
  const tiles = Array.from(document.querySelectorAll('[data-identifier], [data-email]'))
    .filter((el) => isVisible(el) && ((el.getAttribute('data-identifier') || el.getAttribute('data-email') || '').trim().toLowerCase() === expected));
  if (tiles.length !== 1) return false;
  tiles[0].click();
  return true;
}})();"#
    )
}

/// Clicks the single visible enabled `Continue` or `Allow` consent button when the page
/// displays `expected_email`.
#[must_use]
pub fn allow_google_consent_js(expected_email: &str) -> String {
    let verification = concat!(google_inputs!(), " || ", google_challenge!());
    let paths = serde_json::to_string(&CONSENT).expect("paths");
    let email = serde_json::to_string(&expected_email.trim().to_ascii_lowercase()).expect("string");
    let never = serde_json::to_string(&NEVER_CLICK).expect("strings");
    format!(
        r#"(() => {{
  if (location.origin !== '{GOOGLE_ACCOUNTS_ORIGIN}') return false;
  const path = (location.pathname || '').toLowerCase().replace(/\/+$/, '');
  if (!{paths}.some(p => path.endsWith(p))) return false;
  const normalize = (s) => (s || '').replace(/\s+/g, ' ').trim();
  const expected = {email};
  const body = normalize(document.body ? document.body.innerText : '');
  const emails = new Set();
  for (const el of document.querySelectorAll('[data-identifier], [data-email]')) {{
    const val = (el.getAttribute('data-identifier') || el.getAttribute('data-email') || '').trim().toLowerCase();
    if (val.includes('@')) emails.add(val);
  }}
  const re = /\b([A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{{2,}})\b/g;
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
    .filter((el) => isVisible(el) && ['continue', 'allow'].includes(label(el)));
  if (matches.length !== 1) return false;
  const el = matches[0];
  if ({never}.some((word) => label(el).includes(word))) return false;
  if (el.disabled || el.getAttribute('aria-disabled') === 'true') return false;
  el.click();
  return true;
}})();"#
    )
}

/// Running CLI login process abstraction for deterministic testing.
pub trait AgyLoginProcess {
    /// Returns `Some(true)` on clean exit or observed authenticated login,
    /// `Some(false)` on failure exit, and `None` while still in progress.
    fn try_wait(&mut self) -> Option<bool>;
}

/// Preflight check ensuring Vapor Browser is reachable and the target profile exists
/// for non-interactive switches.
pub fn preflight<T: BrowserTransport + ?Sized>(
    client: &T,
    target: &SlotSwitchTarget<'_>,
) -> Result<(), SwitchFailure> {
    let profiles = client
        .list_connected_profiles(client.now() + PAGE_TIMEOUT)
        .map_err(|_| SwitchFailure::new(NOT_RUNNING))?;
    if !target.interactive && !profiles.iter().any(|p| p == target.browser_profile) {
        return Err(SwitchFailure::sign_in(SIGNED_OUT_PROFILE));
    }
    Ok(())
}

/// Drives a Google OAuth URL in `target.browser_profile` until `process` completes.
pub fn drive_google_oauth<T: BrowserTransport + ?Sized, P: AgyLoginProcess + ?Sized>(
    client: &T,
    process: &mut P,
    url: &str,
    target: &SlotSwitchTarget<'_>,
    progress: &mut dyn FnMut(SwitchProgress),
) -> Result<(), SwitchFailure> {
    let start = client.now();
    let deadline = start + SWITCH_TIMEOUT;
    let tab = client
        .open_sign_in_tab(url, target.browser_profile, start + PAGE_TIMEOUT)
        .map_err(|_| SwitchFailure::new(NOT_OPENED))?;
    let mut window = SignInTab::new(client, &tab);

    let mut chose_account = false;
    let mut consented_at: Option<Instant> = None;
    let mut loading_since: Option<Instant> = None;

    loop {
        if let Some(success) = process.try_wait() {
            return if success {
                Ok(())
            } else {
                Err(SwitchFailure::new(
                    "Antigravity exited before Google sign-in finished.",
                ))
            };
        }
        if (target.cancelled)() {
            return Err(SwitchFailure::new(STOPPED));
        }
        let now = client.now();
        if now >= deadline {
            return Err(SwitchFailure::new(
                "The Google sign-in page closed after 10 minutes. Start again and request a new code.",
            ));
        }
        window
            .poll(target.interactive && (target.again)(), deadline)
            .map_err(SwitchFailure::new)?;
        if consented_at.is_some_and(|at| now.saturating_duration_since(at) >= AFTER_CLICK_TIMEOUT) {
            return Err(SwitchFailure::new(
                "Antigravity did not finish signing in after Google consent.",
            ));
        }

        let obs = client
            .eval_js(
                &tab.id,
                GOOGLE_PAGE_INSPECTION_JS,
                window.inspect_by(deadline),
            )
            .ok()
            .and_then(|v| serde_json::from_str::<GooglePageObservation>(v.as_str()?).ok());
        let state = obs.as_ref().map_or(GooglePageState::Loading, |p| {
            classify_google_page(p, target.email)
        });

        match state {
            _ if consented_at.is_some() && state != GooglePageState::SignInRequired => {}
            GooglePageState::Success => {
                loading_since = None;
            }
            GooglePageState::WrongEmail => {
                return Err(SwitchFailure::sign_in(WRONG_GOOGLE_SIGN_IN));
            }
            GooglePageState::Refused(reason) => {
                return Err(SwitchFailure::new(reason));
            }
            GooglePageState::SignInRequired => {
                loading_since = None;
                if let Some(at) = &mut consented_at {
                    *at = now;
                }
                if !target.interactive {
                    return Err(SwitchFailure::sign_in(SIGNED_OUT_PROFILE));
                }
                if !window.waiting() {
                    progress(
                        window
                            .show(sign_in_message(target.email), deadline)
                            .map_err(|_| SwitchFailure::new(NOT_SHOWN))?,
                    );
                }
            }
            GooglePageState::ChooseAccount => {
                loading_since = None;
                if !chose_account {
                    chose_account = window
                        .click(
                            &select_google_account_js(target.email),
                            deadline,
                            target.cancelled,
                        )
                        .map_err(SwitchFailure::new)?;
                }
            }
            GooglePageState::ConsentReady => {
                loading_since = None;
                if window
                    .click(
                        &allow_google_consent_js(target.email),
                        deadline,
                        target.cancelled,
                    )
                    .map_err(SwitchFailure::new)?
                {
                    consented_at = Some(now);
                }
            }
            GooglePageState::ConsentDisabled | GooglePageState::Loading => {
                let since = *loading_since.get_or_insert(now);
                if !window.waiting() && now.saturating_duration_since(since) >= PAGE_TIMEOUT {
                    return Err(SwitchFailure::new(
                        "The Google sign-in page did not become ready within 30 seconds.",
                    ));
                }
            }
        }

        client.sleep(PAGE_POLL);
    }
}

/// Validates that a captured authorization URL belongs to Google Accounts.
pub fn validate_google_oauth_url(raw: &str) -> Result<String, String> {
    let url = raw.trim();
    if url.starts_with("https://accounts.google.com/") {
        Ok(url.to_owned())
    } else {
        Err("Antigravity opened a sign-in URL outside accounts.google.com.".into())
    }
}

const LOGOUT_PY: &str = r#"
import errno, fcntl, os, pty, select, signal, struct, subprocess, sys, tempfile, termios, time
binary = sys.argv[1]
def stop_group(pid, sig):
    try:
        os.killpg(pid, sig)
    except (PermissionError, ProcessLookupError):
        pass
with tempfile.TemporaryDirectory(prefix="vapor-agy-logout-") as d:
    env = {k: os.environ[k] for k in ("HOME","PATH","USER","LOGNAME","SHELL","LANG","LC_ALL","TMPDIR","XDG_RUNTIME_DIR","DBUS_SESSION_BUS_ADDRESS","XDG_CONFIG_HOME","XDG_STATE_HOME","HTTP_PROXY","HTTPS_PROXY","ALL_PROXY","NO_PROXY","http_proxy","https_proxy","all_proxy","no_proxy") if k in os.environ}
    env.update(TERM="xterm-256color", AGY_CLI_DISABLE_AUTO_UPDATE="true")
    master, slave = pty.openpty()
    child = None
    try:
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 100, 0, 0))
        child = subprocess.Popen([binary], cwd=d, env=env, stdin=slave, stdout=slave, stderr=slave, start_new_session=True)
        os.close(slave); slave = None
        sent = False
        start = time.monotonic()
        buf = b""
        while time.monotonic() - start < 12 and child.poll() is None:
            if select.select([master], [], [], 0.1)[0]:
                try:
                    chunk = os.read(master, 65536)
                    if not chunk:
                        break
                    buf += chunk
                except OSError as e:
                    if e.errno != errno.EIO:
                        raise
                    break
            if not sent and (time.monotonic() - start >= 1.5 or b">" in buf or b"/" in buf):
                os.write(master, b"/logout\r")
                sent = True
            if sent and (b"logged out" in buf.lower() or b"signed out" in buf.lower() or b"sign in" in buf.lower()):
                time.sleep(0.3)
                break
        if child.poll() is None:
            stop_group(child.pid, signal.SIGTERM)
            try:
                child.wait(timeout=3)
            except subprocess.TimeoutExpired:
                stop_group(child.pid, signal.SIGKILL)
                child.wait(timeout=2)
    finally:
        if slave is not None:
            os.close(slave)
        os.close(master)
"#;

const LOGIN_PY: &str = r#"
import errno, fcntl, json, os, pty, re, select, shlex, signal, struct, subprocess, sys, tempfile, termios, time
binary, url_file, done_file, pid_file = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
os.umask(0o077)
def stop_group(pid, sig):
    try:
        os.killpg(pid, sig)
    except (PermissionError, ProcessLookupError):
        pass
CALLBACK = """
import json, os, re, sys, tempfile
try:
    frame = json.loads(sys.stdin.buffer.read(65537))
    email = frame.get('email')
    quota = frame.get('quota')
    if isinstance(quota, dict) and quota and isinstance(email, str) and '@' in email:
        target = sys.argv[1]
        with tempfile.NamedTemporaryFile(dir=os.path.dirname(target), delete=False, mode='w') as out:
            json.dump(dict(email=email.strip().lower()), out)
        os.replace(out.name, target)
except Exception:
    pass
"""
with tempfile.TemporaryDirectory(prefix="vapor-agy-login-") as d:
    cb = shlex.join([sys.executable, "-I", "-c", CALLBACK, done_file])
    settings = json.dumps({"statusLine": {"enabled": True, "type": "command", "command": cb}})
    env = {k: os.environ[k] for k in ("HOME","PATH","USER","LOGNAME","SHELL","LANG","LC_ALL","TMPDIR","BROWSER","XDG_RUNTIME_DIR","DBUS_SESSION_BUS_ADDRESS","XDG_CONFIG_HOME","XDG_STATE_HOME","HTTP_PROXY","HTTPS_PROXY","ALL_PROXY","NO_PROXY","http_proxy","https_proxy","all_proxy","no_proxy") if k in os.environ}
    env.update(TERM="xterm-256color", AGY_CLI_DISABLE_AUTO_UPDATE="true")
    master, slave = pty.openpty()
    child = None
    try:
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 100, 0, 0))
        child = subprocess.Popen([binary, "--settings", settings], cwd=d, env=env, stdin=slave, stdout=slave, stderr=slave, start_new_session=True)
        pid_tmp = pid_file + ".part"
        with open(pid_tmp, "w") as pf:
            pf.write(str(child.pid))
        os.replace(pid_tmp, pid_file)
        os.close(slave); slave = None
        buf = ""
        url_re = re.compile(r"https://accounts\.google\.com/[^\s\x1b\"'<>]+")
        start = time.monotonic()
        while time.monotonic() - start < 600 and child.poll() is None:
            if os.path.exists(done_file):
                time.sleep(0.3)
                break
            if select.select([master], [], [], 0.1)[0]:
                try:
                    chunk = os.read(master, 65536)
                    if not chunk:
                        break
                    buf += chunk.decode("utf-8", errors="ignore")
                    if not os.path.exists(url_file):
                        m = url_re.search(buf)
                        if m:
                            tmp = url_file + ".part"
                            fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
                            with os.fdopen(fd, "w") as f:
                                f.write(m.group(0))
                            os.replace(tmp, url_file)
                except OSError as e:
                    if e.errno != errno.EIO:
                        raise
                    break
        if child.poll() is None:
            stop_group(child.pid, signal.SIGTERM)
            try:
                child.wait(timeout=3)
            except subprocess.TimeoutExpired:
                stop_group(child.pid, signal.SIGKILL)
                child.wait(timeout=2)
        sys.exit(0 if os.path.exists(done_file) else 1)
    finally:
        if slave is not None:
            os.close(slave)
        os.close(master)
"#;

/// Live Antigravity CLI login process with captured `$BROWSER` and isolated private temp dir.
pub struct CliAgyLogin {
    child: Option<Child>,
    dir: PathBuf,
    done_file: PathBuf,
    pid_file: PathBuf,
    exited: Option<bool>,
}

impl CliAgyLogin {
    /// Starts an isolated `agy` PTY session with `$BROWSER` redirected to a private capture helper.
    pub fn start(bin: &str, home_dir: &Path) -> Result<Self, String> {
        let proxy = crate::proxy::client()?;
        // The browser helper below is a POSIX shell script. Refuse before creating
        // a folder where no shell can run it.
        let shell = vapor_os::process::posix_shell()
            .map_err(|e| format!("Vapor could not start the sign-in: {e}"))?;
        let dir = std::env::temp_dir().join(format!(
            "vapor-agy-login-{}-{}-{:016x}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed),
            rand::random::<u64>()
        ));
        vapor_os::private_file::create_dir(&dir, false)
            .map_err(|e| format!("Vapor could not create a private folder for sign-in: {e}"))?;
        let url_file = dir.join("url");
        let done_file = dir.join("done.json");
        let pid_file = dir.join("agy.pid");
        let mut login = Self {
            child: None,
            dir,
            done_file,
            pid_file,
            exited: None,
        };
        let helper = login_url::write_helper(shell, &login.dir)?;

        let mut command = Command::new("python3");
        command
            .args(["-I", "-c", LOGIN_PY, bin])
            .arg(&url_file)
            .arg(&login.done_file)
            .arg(&login.pid_file)
            .env("HOME", home_dir)
            .envs(proxy)
            .env("BROWSER", &helper)
            .current_dir(&login.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = vapor_os::process::own_group(&mut command)
            .spawn()
            .map_err(|e| format!("Vapor could not start Antigravity sign-in: {e}"))?;
        login.child = Some(child);
        Ok(login)
    }

    /// Waits for the Google OAuth URL captured via `$BROWSER` or PTY output and removes it.
    pub fn wait_for_url(&mut self) -> Result<String, String> {
        let file = self.dir.join("url");
        let raw =
            login_url::wait(&file, URL_TIMEOUT, || self.try_wait().is_some()).map_err(|error| {
                match error {
                    WaitError::Exited => {
                        "Antigravity exited before it opened a Google sign-in page."
                    }
                    WaitError::TimedOut => "Antigravity did not open a Google sign-in page.",
                }
            })?;
        validate_google_oauth_url(&raw)
    }
}

impl AgyLoginProcess for CliAgyLogin {
    fn try_wait(&mut self) -> Option<bool> {
        if self.exited.is_none() {
            if self.done_file.exists() {
                self.exited = Some(true);
            } else if let Some(child) = self.child.as_mut()
                && let Ok(Some(status)) = child.try_wait()
            {
                self.exited = Some(status.success());
            }
        }
        self.exited
    }
}

impl Drop for CliAgyLogin {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            if self.exited.is_none() && matches!(child.try_wait(), Ok(None)) {
                if let Ok(raw_pid) = fs::read_to_string(&self.pid_file)
                    && let Ok(agy_pid) = raw_pid.trim().parse::<u32>()
                {
                    let _ = vapor_os::process::kill_group(agy_pid);
                }
                let _ = vapor_os::process::kill_group(child.id());
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Live `SlotAuthDriver` implementation for Antigravity (`agy`).
pub struct AgySlotAuthDriver {
    pub binary: String,
}

impl AgySlotAuthDriver {
    #[must_use]
    pub fn new(binary: impl Into<String>) -> Self {
        Self {
            binary: binary.into(),
        }
    }
}

impl SlotAuthDriver for AgySlotAuthDriver {
    fn sign_out(&self, home_dir: &Path) -> Result<(), String> {
        let status = Command::new("python3")
            .args(["-I", "-c", LOGOUT_PY, &self.binary])
            .envs(crate::proxy::client()?)
            .env("HOME", home_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("Vapor could not run Antigravity logout: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err("Antigravity logout did not finish.".into())
        }
    }

    fn sign_in(
        &self,
        browser: &dyn BrowserTransport,
        home_dir: &Path,
        target: &SlotSwitchTarget<'_>,
        progress: &mut dyn FnMut(SwitchProgress),
    ) -> Result<(), SwitchFailure> {
        preflight(browser, target)?;
        let mut login = CliAgyLogin::start(&self.binary, home_dir).map_err(SwitchFailure::new)?;
        let url = login.wait_for_url().map_err(SwitchFailure::new)?;
        drive_google_oauth(browser, &mut login, &url, target, progress)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::cell::RefCell;

    #[test]
    fn a_sign_in_that_replaces_a_google_chooser_or_consent_blocks_the_click() {
        for expression in [
            GOOGLE_PAGE_INSPECTION_JS,
            &select_google_account_js("ana@example.com"),
            &allow_google_consent_js("ana@example.com"),
        ] {
            for guard in [google_inputs!(), google_challenge!()] {
                let before_click = expression.split(".click()").next().unwrap();
                assert!(before_click.contains(guard));
            }
            // Google can wrap a verification heading across lines or use a nonbreaking space.
            assert!(expression.contains(r"verify\s+it[’']s\s+you"));
            assert!(expression.contains(r"2-step\s+verification"));
            assert!(expression.contains(r"use\s+your\s+passkey"));
            assert!(!expression.contains(".value"));
            assert!(!expression.contains("location.search"));
        }
    }

    #[test]
    fn a_sign_in_with_an_unrecognized_continue_button_needs_the_person() {
        let page: GooglePageObservation = serde_json::from_value(json!({
            "origin": "https://accounts.google.com", "path": "/v3/signin/another-step",
            "emails": ["ana@example.com"], "hasPasswordOrEmailInput": false,
            "isChallengePage": false, "isSuccessPage": false,
            "buttons": [{"text": "Continue", "disabled": false}]
        }))
        .unwrap();
        assert_eq!(
            classify_google_page(&page, "ana@example.com"),
            GooglePageState::SignInRequired
        );
    }

    struct MockBrowser {
        lose_click_reply: bool,
        profiles: Vec<String>,
        steps: RefCell<Vec<Value>>,
        clicks: RefCell<Vec<String>>,
        shown: RefCell<Vec<(bool, Option<String>)>>,
    }

    impl BrowserTransport for MockBrowser {
        fn sleep(&self, _duration: Duration) {}

        fn list_connected_profiles(&self, _deadline: Instant) -> Result<Vec<String>, String> {
            Ok(self.profiles.clone())
        }

        fn open_tab(
            &self,
            _url: &str,
            _profile: &str,
            _deadline: Instant,
        ) -> Result<String, String> {
            Ok("tab-1".into())
        }

        fn eval_js(
            &self,
            _tab_id: &str,
            expression: &str,
            _deadline: Instant,
        ) -> Result<Value, String> {
            if expression == GOOGLE_PAGE_INSPECTION_JS {
                let mut steps = self.steps.borrow_mut();
                if steps.len() > 1 {
                    Ok(steps.remove(0))
                } else {
                    Ok(steps.first().cloned().unwrap_or(Value::Null))
                }
            } else {
                self.clicks.borrow_mut().push(expression.to_owned());
                if self.lose_click_reply {
                    return Err("Disconnected after sending the click".into());
                }
                Ok(Value::Bool(true))
            }
        }

        fn close_tab(&self, _tab_id: &str) {}

        fn show_window(
            &self,
            _tab_id: &str,
            visible: bool,
            message: Option<&str>,
            _deadline: Instant,
        ) -> Result<(), String> {
            self.shown
                .borrow_mut()
                .push((visible, message.map(str::to_owned)));
            Ok(())
        }
    }

    struct MockProcess {
        remaining_polls: usize,
        success: bool,
    }

    impl AgyLoginProcess for MockProcess {
        fn try_wait(&mut self) -> Option<bool> {
            if self.remaining_polls == 0 {
                Some(self.success)
            } else {
                self.remaining_polls -= 1;
                None
            }
        }
    }

    #[test]
    fn drives_chooser_then_consent_automatically_for_matching_email() {
        let chooser = json!({
            "origin": "https://accounts.google.com",
            "path": "/o/oauth2/v2/auth/oauthchooseaccount",
            "emails": ["two@example.com"],
            "hasPasswordOrEmailInput": false,
            "isChallengePage": false,
            "isSuccessPage": false,
            "buttons": []
        });
        let consent = json!({
            "origin": "https://accounts.google.com",
            "path": "/signin/oauth/consent",
            "emails": ["two@example.com"],
            "hasPasswordOrEmailInput": false,
            "isChallengePage": false,
            "isSuccessPage": false,
            "buttons": [
                {"text": "Cancel", "disabled": false},
                {"text": "Continue", "disabled": false}
            ]
        });
        let browser = MockBrowser {
            lose_click_reply: false,
            profiles: vec!["antigravity:two".into()],
            steps: RefCell::new(vec![
                Value::String(chooser.to_string()),
                Value::String(consent.to_string()),
            ]),
            clicks: RefCell::new(Vec::new()),
            shown: RefCell::new(Vec::new()),
        };
        let mut proc = MockProcess {
            remaining_polls: 3,
            success: true,
        };
        let target = SlotSwitchTarget {
            browser_profile: "antigravity:two",
            label: "Antigravity Two",
            email: "two@example.com",
            interactive: false,
            again: &|| false,
            cancelled: &|| false,
        };
        preflight(&browser, &target).expect("preflight");
        drive_google_oauth(
            &browser,
            &mut proc,
            "https://accounts.google.com/o/oauth2/v2/auth?client_id=test",
            &target,
            &mut |_| {},
        )
        .expect("automatic switch should succeed");
        assert_eq!(browser.clicks.borrow().len(), 2);
        assert!(browser.shown.borrow().is_empty());
    }

    #[test]
    fn refuses_wrong_email_without_clicking() {
        let chooser = json!({
            "origin": "https://accounts.google.com",
            "path": "/o/oauth2/v2/auth/oauthchooseaccount",
            "emails": ["other@example.com"],
            "hasPasswordOrEmailInput": false,
            "isChallengePage": false,
            "isSuccessPage": false,
            "buttons": []
        });
        let browser = MockBrowser {
            lose_click_reply: false,
            profiles: vec!["antigravity:two".into()],
            steps: RefCell::new(vec![Value::String(chooser.to_string())]),
            clicks: RefCell::new(Vec::new()),
            shown: RefCell::new(Vec::new()),
        };
        let mut proc = MockProcess {
            remaining_polls: 5,
            success: true,
        };
        let target = SlotSwitchTarget {
            browser_profile: "antigravity:two",
            label: "Antigravity Two",
            email: "two@example.com",
            interactive: false,
            again: &|| false,
            cancelled: &|| false,
        };
        let err = drive_google_oauth(
            &browser,
            &mut proc,
            "https://accounts.google.com/o/oauth2/v2/auth?client_id=test",
            &target,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(err.sign_in);
        assert_eq!(err.reason, WRONG_GOOGLE_SIGN_IN);
        assert!(browser.clicks.borrow().is_empty());
    }

    #[test]
    fn interactive_switch_shows_window_on_sign_in_and_hides_on_exit() {
        let signin = json!({
            "origin": "https://accounts.google.com",
            "path": "/v3/signin/identifier",
            "emails": [],
            "hasPasswordOrEmailInput": true,
            "isChallengePage": false,
            "isSuccessPage": false,
            "buttons": []
        });
        let browser = MockBrowser {
            lose_click_reply: false,
            profiles: vec![],
            steps: RefCell::new(vec![Value::String(signin.to_string()), Value::Null]),
            clicks: RefCell::new(Vec::new()),
            shown: RefCell::new(Vec::new()),
        };
        let mut proc = MockProcess {
            remaining_polls: 3,
            success: true,
        };
        let again = std::sync::atomic::AtomicBool::new(false);
        let target = SlotSwitchTarget {
            browser_profile: "antigravity:two",
            label: "Antigravity Two",
            email: "two@example.com",
            interactive: true,
            again: &|| again.swap(false, Ordering::Relaxed),
            cancelled: &|| false,
        };
        let mut saw_progress = false;
        drive_google_oauth(
            &browser,
            &mut proc,
            "https://accounts.google.com/o/oauth2/v2/auth?client_id=test",
            &target,
            &mut |p| {
                assert_eq!(p.message, sign_in_message(target.email));
                saw_progress = true;
                again.store(true, Ordering::Relaxed);
            },
        )
        .expect("interactive sign-in completes");
        assert!(saw_progress);
        let shown = browser.shown.borrow();
        assert_eq!(shown.len(), 3);
        assert!(shown[0].0);
        assert_eq!(shown[0], shown[1]);
        assert!(!shown[2].0);
    }

    // [queue.next]
    #[test]
    fn a_sign_in_after_google_consent_is_left_to_the_person() {
        let page = |challenge| {
            Value::String(
                json!({
                    "origin": "https://accounts.google.com", "path": "/signin/oauth/consent",
                    "emails": ["two@example.com"], "hasPasswordOrEmailInput": false,
                    "isChallengePage": challenge, "isSuccessPage": false,
                    "buttons": [{"text":"Continue","disabled":false}]
                })
                .to_string(),
            )
        };
        for (interactive, lose_click_reply) in [(true, false), (true, true), (false, false)] {
            let browser = MockBrowser {
                lose_click_reply,
                profiles: vec![],
                steps: RefCell::new(vec![page(false), page(true), page(false)]),
                clicks: RefCell::new(Vec::new()),
                shown: RefCell::new(Vec::new()),
            };
            let mut proc = MockProcess {
                remaining_polls: 4,
                success: true,
            };
            let target = SlotSwitchTarget {
                browser_profile: "antigravity:two",
                label: "Antigravity Two",
                email: "two@example.com",
                interactive,
                again: &|| false,
                cancelled: &|| false,
            };
            let mut steps = 0;
            let result = drive_google_oauth(
                &browser,
                &mut proc,
                "https://accounts.google.com/o/oauth2/v2/auth",
                &target,
                &mut |_| steps += 1,
            );
            if interactive {
                result.unwrap();
            } else {
                assert_eq!(result, Err(SwitchFailure::sign_in(SIGNED_OUT_PROFILE)));
                assert!(browser.shown.borrow().is_empty());
            }
            assert_eq!(steps, usize::from(interactive));
            assert_eq!(browser.clicks.borrow().len(), 1);
        }
    }

    // Launch both real PTY helpers with a disposable client. A successful
    // usage probe alone says nothing about the inner terminal's route.
    #[cfg(unix)]
    #[test]
    fn the_sign_in_and_sign_out_terminals_keep_only_the_expected_proxy_settings() {
        const CLIENT: &str = r#"#!/usr/bin/env python3
from pathlib import Path
import json, os, shlex, subprocess, sys
assert sys.stdin.isatty() and sys.stdout.isatty()
for k in ("HTTP_PROXY","HTTPS_PROXY","ALL_PROXY","NO_PROXY"):
    value = "127.0.0.1,localhost" if k == "NO_PROXY" else "http://proxy.invalid:3128"
    assert os.environ.get(k) == value and os.environ.get(k.lower()) == value
assert "UNRELATED" not in os.environ
assert not any("proxy.invalid" in word for word in sys.argv)
home = Path(os.environ["HOME"])
if sys.argv[1:]:
    assert sys.argv[1] == "--settings"
    status = json.loads(sys.argv[2])["statusLine"]
    frame = json.dumps({"quota":{"sample":1},"email":"reader@example.org"})
    subprocess.run(shlex.split(status["command"]), text=True, input=frame, check=True)
    (home/"entered").touch()
else:
    print(">", flush=True)
    assert input().strip() == "/logout"
    (home/"left").touch()
"#;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let binary = home.join("agy");
        vapor_test_support::write_executable(&binary, CLIENT, 0o700);
        for (script, marker) in [(LOGIN_PY, "entered"), (LOGOUT_PY, "left")] {
            let mut cmd = Command::new("python3");
            cmd.env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", home)
                .env("TMPDIR", home)
                .env("UNRELATED", "test")
                .args(["-I", "-c", script])
                .arg(&binary);
            if marker == "entered" {
                cmd.arg(home.join("url"))
                    .arg(home.join("result"))
                    .arg(home.join("pid"));
            }
            for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"] {
                let value = if key == "NO_PROXY" {
                    "127.0.0.1,localhost"
                } else {
                    "http://proxy.invalid:3128"
                };
                cmd.env(key, value).env(key.to_ascii_lowercase(), value);
            }
            let out = cmd.output().unwrap();
            assert!(
                out.status.success() && home.join(marker).is_file(),
                "{marker} {out:?}"
            );
            assert!(out.stdout.is_empty() && out.stderr.is_empty());
        }
    }

    #[test]
    fn a_completed_login_keeps_its_published_google_url() {
        let dir = tempfile::tempdir().unwrap().keep();
        let mut login = CliAgyLogin {
            child: None,
            done_file: dir.join("done.json"),
            pid_file: dir.join("agy.pid"),
            dir,
            exited: None,
        };
        let file = login.dir.join("url");
        let url = "https://accounts.google.com/o/oauth2/auth";
        fs::write(&file, url).unwrap();
        fs::write(&login.done_file, "{}").unwrap();
        assert_eq!(login.wait_for_url().unwrap(), url);
        assert!(!file.exists());
        assert_eq!(login.try_wait(), Some(true));
    }

    #[test]
    fn rejects_non_google_oauth_urls() {
        assert!(validate_google_oauth_url("https://accounts.google.com/o/oauth2/auth").is_ok());
        assert!(validate_google_oauth_url("https://example.com/phish").is_err());
        assert!(is_exact_loopback_origin("http://127.0.0.1:41234"));
        assert!(is_exact_loopback_origin("http://localhost:8080"));
        assert!(!is_exact_loopback_origin("http://localhost.evil.com"));
        assert!(!is_exact_loopback_origin("http://127.0.0.1.evil.com"));
    }
}
