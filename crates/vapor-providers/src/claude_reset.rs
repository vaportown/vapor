// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Claude reset discovery and redemption through Vapor Browser.
//!
//! Talks to the local `vapor-browser` HTTP daemon (`VAPOR_BROWSER_URL`, default
//! `http://127.0.0.1:7846`) using each Claude account's isolated `WKWebsiteDataStore`
//! profile (`account_id`, e.g. `claude:work`).
//!
//! Safety guarantees:
//! - Read-only checks (`check_claude_reset_via_browser`) NEVER open a tab for profiles
//!   that are not already persisted in Vapor Browser. They can open the account
//!   menu to identify the signed-in account.
//! - Claims (`claim_claude_reset_via_browser`) acquire an exclusive lock, verify an
//!   unambiguous `"Reset for free"` control (excluding `"upgrade"`, `"buy"`, `"billing"`,
//!   and `"extra usage"`), persist a durable idempotency journal entry BEFORE clicking,
//!   and always close the opened tab on exit.

use crate::browser::{BrowserTransport, HttpBrowserClient, TabGuard};
use crate::reset_eligibility::{KEEP_RESET_REASON, ResetEligibility};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use vapor_os::private_file::{self, Create};
use vapor_proto::ClaimResetStatus;

/// Default URL of Claude's usage settings page where free weekly resets appear.
pub const DEFAULT_CLAUDE_USAGE_URL: &str = "https://claude.ai/settings/usage";

/// Default `vapor-browser` daemon URL when `VAPOR_BROWSER_URL` is unset.
pub const DEFAULT_BROWSER_URL: &str = "http://127.0.0.1:7846";

/// Environment variable overriding the `vapor-browser` daemon base URL.
pub const BROWSER_URL_ENV: &str = "VAPOR_BROWSER_URL";

/// Environment variable providing an optional Bearer token for `vapor-browser`.
pub const BROWSER_TOKEN_ENV: &str = "VAPOR_BROWSER_TOKEN";

/// Exact normalized label required on the reset button (case-insensitive).
pub const EXACT_OFFER_LABEL: &str = "reset for free";

/// Substrings that must NEVER be clicked under any circumstances.
pub const EXCLUDED_KEYWORDS: [&str; 4] = ["upgrade", "buy", "billing", "extra usage"];

const HOLIDAY_CARD: &str = "cedar-ember-card-use";
const HOLIDAY_DUPLICATE: &str = "ce2-use";
const HOLIDAY_RETRY_GUARD_SECS: u64 = 31 * 86_400;

const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(25);
const MAX_LOCK_WAIT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(400);
const SETTLED_GRACE: Duration = Duration::from_secs(3);
const CONFIRM_WAIT: Duration = Duration::from_secs(3);
const CONFIRM_POLL: Duration = Duration::from_millis(350);
const POST_CLICK_FLUSH: Duration = Duration::from_millis(1_500);

static UNIQUE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Resolves the `vapor-browser` daemon base URL from `VAPOR_BROWSER_URL` or the default.
pub fn resolve_browser_url() -> String {
    if let Ok(val) = std::env::var(BROWSER_URL_ENV) {
        let trimmed = val.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    DEFAULT_BROWSER_URL.to_string()
}

/// Resolves an optional Bearer token for `vapor-browser` from `VAPOR_BROWSER_TOKEN`.
pub fn resolve_browser_token() -> Option<String> {
    std::env::var(BROWSER_TOKEN_ENV)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// A visible button discovered on the Claude usage page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateControl {
    pub text: String,
    pub selector: String,
    #[serde(default)]
    pub test_id: Option<String>,
    #[serde(default = "default_tag_name")]
    pub tag_name: String,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default = "default_visible")]
    pub visible: bool,
}

fn default_tag_name() -> String {
    "button".to_string()
}

fn default_visible() -> bool {
    true
}

/// DOM snapshot of the provider’s Usage page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageObservation {
    pub url: String,
    #[serde(default)]
    pub hydrated: bool,
    #[serde(default)]
    pub usage_dialog: bool,
    #[serde(default)]
    pub confirmation_open: bool,
    #[serde(default)]
    pub signed_in_email: Option<String>,
    #[serde(default)]
    pub is_login_page: bool,
    #[serde(default)]
    pub is_challenge_page: bool,
    #[serde(default)]
    pub candidates: Vec<CandidateControl>,
}

/// Pure decision produced by [`decide_action`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InspectionDecision {
    Click { selector: String },
    Holiday { selector: String },
    NotOffered { reason: String },
    NotClaimed { reason: String },
}

/// Result of a read-only check against `https://claude.ai/settings/usage` via `vapor-browser`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaudeResetCheckOutcome {
    /// An unambiguous `"Reset for free"` control was observed on the hydrated page.
    OfferReady {
        selector: String,
    },
    HolidayOfferReady,
    /// Page hydrated while signed in, and no `"Reset for free"` control was present.
    NotOffered {
        reason: String,
    },
    /// The profile exists in `vapor-browser` but its `claude.ai` session needs sign-in.
    NeedsSignIn {
        reason: String,
    },
    /// The account does not yet have a persisted profile in `vapor-browser`.
    NotConnected,
    /// `vapor-browser` was unreachable or the page could not be verified safely.
    Unavailable {
        reason: String,
    },
}

impl ClaudeResetCheckOutcome {
    /// Returns `true` iff a real `"Reset for free"` offer was observed.
    pub fn is_offer_ready(&self) -> bool {
        matches!(self, Self::OfferReady { .. } | Self::HolidayOfferReady)
    }
}

/// Result of a Claude weekly reset claim attempt via `vapor-browser`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeResetClaimOutcome {
    pub status: ClaimResetStatus,
    pub reason: Option<String>,
    pub claim_url: Option<String>,
}

/// Normalizes visible control text (trim + collapse whitespace + ASCII lowercase).
pub fn normalize_text(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Returns `true` iff `candidate` is an eligible, non-excluded exact `"Reset for free"` target.
pub fn is_eligible_reset_control(candidate: &CandidateControl) -> bool {
    if !candidate.visible || candidate.disabled || candidate.tag_name != "button" {
        return false;
    }
    let normalized = normalize_text(&candidate.text);
    if normalized.is_empty() {
        return false;
    }
    for kw in EXCLUDED_KEYWORDS {
        if normalized.contains(kw) {
            return false;
        }
    }
    normalized == EXACT_OFFER_LABEL
}

/// Pure decision function mapping a [`PageObservation`] and optional expected email to an action.
pub fn decide_action(
    observation: &PageObservation,
    expected_email: Option<&str>,
) -> InspectionDecision {
    if observation.is_challenge_page {
        return InspectionDecision::NotClaimed {
            reason: "Claude requires browser verification in Vapor Browser".to_string(),
        };
    }

    if observation.is_login_page {
        return InspectionDecision::NotClaimed {
            reason: "Claude session requires sign-in".to_string(),
        };
    }

    let page = observation.url.split(['?', '#']).next().unwrap_or_default();
    if page.strip_suffix('/').unwrap_or(page) != DEFAULT_CLAUDE_USAGE_URL
        && !(page == "https://claude.ai/new" && observation.usage_dialog)
    {
        return InspectionDecision::NotClaimed {
            reason: "Claude redirected away from the supported usage page".into(),
        };
    }

    if let Some(expected) = expected_email.map(str::trim).filter(|s| !s.is_empty()) {
        let Some(actual) = observation
            .signed_in_email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return InspectionDecision::NotClaimed {
                reason: "Waiting for the signed-in account email".into(),
            };
        };
        if !expected.eq_ignore_ascii_case(actual) {
            return InspectionDecision::NotClaimed {
                reason: "Signed-in account does not match the expected account".into(),
            };
        }
    }

    if !observation.hydrated {
        return InspectionDecision::NotClaimed {
            reason: "Claude usage page did not finish loading".into(),
        };
    }

    let matches: Vec<&CandidateControl> = observation
        .candidates
        .iter()
        .filter(|c| is_eligible_reset_control(c) && c.test_id.as_deref() != Some(HOLIDAY_DUPLICATE))
        .collect();

    match matches.len() {
        0 => InspectionDecision::NotOffered {
            reason: "No 'Reset for free' offer found on usage page".into(),
        },
        1 if matches[0].test_id.as_deref() == Some(HOLIDAY_CARD) => InspectionDecision::Holiday {
            selector: matches[0].selector.clone(),
        },
        1 => InspectionDecision::Click {
            selector: matches[0].selector.clone(),
        },
        n => InspectionDecision::NotClaimed {
            reason: format!("Ambiguous page state: found {n} 'Reset for free' controls"),
        },
    }
}

/// Selects an unambiguous `"Reset for free"` confirmation button inside a modal dialog.
pub fn decide_confirm_action(candidates: &[CandidateControl]) -> Option<String> {
    let matches: Vec<&CandidateControl> = candidates
        .iter()
        .filter(|c| is_eligible_reset_control(c))
        .collect();
    if matches.len() == 1 {
        Some(matches[0].selector.clone())
    } else {
        None
    }
}

/// All reads and clicks use the same page, visibility, and account predicates.
const RESET_PAGE_JS: &str = include_str!("claude_reset.js");

fn reset_page_js(action: &str, selector: Option<&str>, expected_email: Option<&str>) -> String {
    reset_click_js(action, selector, expected_email, None, None)
}

fn reset_click_js(
    action: &str,
    selector: Option<&str>,
    expected_email: Option<&str>,
    expires: Option<u64>,
    expected_plan: Option<&str>,
) -> String {
    let args = serde_json::json!([action, selector, expected_email, expires, expected_plan]);
    format!("({RESET_PAGE_JS})(...{args})")
}

/// Checks whether a Claude account's `vapor-browser` profile currently shows an
/// unambiguous `"Reset for free"` offer on `https://claude.ai/settings/usage`.
///
/// Read-only: never clicks anything and never opens a tab if the profile is not
/// already persisted in `vapor-browser`.
pub fn check_claude_reset_via_browser(
    browser_url: &str,
    browser_token: Option<&str>,
    profile: &str,
    expected_email: Option<&str>,
    timeout: Duration,
) -> ClaudeResetCheckOutcome {
    let client = HttpBrowserClient::new(browser_url, browser_token);
    check_claude_reset_with_transport(&client, profile, expected_email, timeout)
}

fn check_claude_reset_with_transport<T: BrowserTransport>(
    client: &T,
    profile: &str,
    expected_email: Option<&str>,
    timeout: Duration,
) -> ClaudeResetCheckOutcome {
    let deadline = client.now() + timeout;

    let profiles = match client.list_connected_profiles(deadline) {
        Ok(p) => p,
        Err(reason) => return ClaudeResetCheckOutcome::Unavailable { reason },
    };

    if !profiles.iter().any(|p| p == profile) {
        return ClaudeResetCheckOutcome::NotConnected;
    }

    let tab_id = match client.open_tab(DEFAULT_CLAUDE_USAGE_URL, profile, deadline) {
        Ok(id) => id,
        Err(reason) => return ClaudeResetCheckOutcome::Unavailable { reason },
    };
    let _guard = TabGuard::new(client, tab_id.clone());

    match poll_for_decision(client, &tab_id, expected_email, deadline) {
        InspectionDecision::Click { selector } => ClaudeResetCheckOutcome::OfferReady { selector },
        InspectionDecision::Holiday { .. } => ClaudeResetCheckOutcome::HolidayOfferReady,
        InspectionDecision::NotOffered { reason } => ClaudeResetCheckOutcome::NotOffered { reason },
        InspectionDecision::NotClaimed { reason } => {
            if is_sign_in_reason(&reason) {
                ClaudeResetCheckOutcome::NeedsSignIn { reason }
            } else {
                ClaudeResetCheckOutcome::Unavailable { reason }
            }
        }
    }
}

/// Claims a Claude free weekly reset via `vapor-browser` using an exclusive lock
/// and durable pre-click idempotency journal.
#[allow(clippy::too_many_arguments)]
pub fn claim_claude_reset_via_browser(
    browser_url: &str,
    browser_token: Option<&str>,
    account_id: &str,
    expected_email: Option<&str>,
    window_key: &str,
    journal_path: &Path,
    observed_at_secs: u64,
    timeout: Duration,
    requester: crate::codex_rpc::ClaimRequester,
    eligibility: ResetEligibility,
    personal_plan: &str,
) -> ClaudeResetClaimOutcome {
    let client = HttpBrowserClient::new(browser_url, browser_token);
    claim_claude_reset_with_transport(
        &client,
        account_id,
        expected_email,
        window_key,
        journal_path,
        observed_at_secs,
        timeout,
        requester,
        eligibility,
        personal_plan,
    )
}

#[allow(clippy::too_many_arguments)]
fn claim_claude_reset_with_transport<T: BrowserTransport>(
    client: &T,
    account_id: &str,
    expected_email: Option<&str>,
    window_key: &str,
    journal_path: &Path,
    observed_at_secs: u64,
    timeout: Duration,
    requester: crate::codex_rpc::ClaimRequester,
    eligibility: ResetEligibility,
    personal_plan: &str,
) -> ClaudeResetClaimOutcome {
    let started = client.now();
    let deadline = started + timeout;
    let claim_url = Some(DEFAULT_CLAUDE_USAGE_URL.to_string());
    let keep = || ClaudeResetClaimOutcome {
        status: ClaimResetStatus::NotClaimed,
        reason: Some(KEEP_RESET_REASON.into()),
        claim_url: claim_url.clone(),
    };
    if eligibility.included_until() <= observed_at_secs {
        return keep();
    }

    let _lock = match lock_journal(journal_path, deadline) {
        Ok(lock) => lock,
        Err(err) => {
            return ClaudeResetClaimOutcome {
                status: ClaimResetStatus::Unavailable,
                reason: Some(err),
                claim_url,
            };
        }
    };

    let mut journal = match ClaudeResetJournal::load(journal_path) {
        Ok(j) => j,
        Err(err) => {
            return ClaudeResetClaimOutcome {
                status: ClaimResetStatus::Unavailable,
                reason: Some(err),
                claim_url,
            };
        }
    };

    let profiles = match client.list_connected_profiles(deadline) {
        Ok(p) => p,
        Err(err) => {
            return ClaudeResetClaimOutcome {
                status: ClaimResetStatus::Unavailable,
                reason: Some(format!(
                    "Vapor Browser is unavailable ({err}). Open Vapor Browser and try again."
                )),
                claim_url,
            };
        }
    };

    if !profiles.iter().any(|p| p == account_id) {
        return ClaudeResetClaimOutcome {
            status: ClaimResetStatus::NotClaimed,
            reason: Some("Claude session requires sign-in in Vapor Browser".to_string()),
            claim_url,
        };
    }

    let tab_id = match client.open_tab(DEFAULT_CLAUDE_USAGE_URL, account_id, deadline) {
        Ok(id) => id,
        Err(err) => {
            return ClaudeResetClaimOutcome {
                status: ClaimResetStatus::NotClaimed,
                reason: Some(format!("Failed to open Claude usage page: {err}")),
                claim_url,
            };
        }
    };
    let _guard = TabGuard::new(client, tab_id.clone());

    let (selector, holiday) = match poll_for_decision(client, &tab_id, expected_email, deadline) {
        InspectionDecision::Click { selector } => (selector, false),
        InspectionDecision::Holiday { selector } => (selector, true),
        InspectionDecision::NotOffered { reason } => {
            return ClaudeResetClaimOutcome {
                status: ClaimResetStatus::NotOffered,
                reason: Some(reason),
                claim_url,
            };
        }
        InspectionDecision::NotClaimed { reason } => {
            return ClaudeResetClaimOutcome {
                status: ClaimResetStatus::NotClaimed,
                reason: Some(reason),
                claim_url,
            };
        }
    };

    if holiday && requester != crate::codex_rpc::ClaimRequester::Person {
        return ClaudeResetClaimOutcome {
            status: ClaimResetStatus::NotClaimed,
            reason: Some(
                "Redeem the holiday reset with `vapor harness claim-reset` in your own terminal."
                    .into(),
            ),
            claim_url,
        };
    }
    let eligible_until = if holiday {
        eligibility.included_until()
    } else {
        eligibility.both_base_windows_until()
    };
    let still_exhausted = || {
        observed_at_secs.saturating_add(client.now().saturating_duration_since(started).as_secs())
            < eligible_until
    };
    if !still_exhausted() {
        return keep();
    }
    let idempotency_key = if holiday {
        format!("{account_id}:holiday:{observed_at_secs}")
    } else {
        format!("{account_id}:{window_key}")
    };
    if journal.contains(&idempotency_key)
        || journal.entries.iter().any(|entry| {
            entry.account_id == account_id && entry.recorded_at_secs >= eligibility.observed_at()
        })
        || (holiday
            && journal.entries.iter().any(|entry| {
                entry.account_id == account_id
                    && entry.status == "holiday_submitted"
                    && observed_at_secs.saturating_sub(entry.recorded_at_secs)
                        < HOLIDAY_RETRY_GUARD_SECS
            }))
    {
        return ClaudeResetClaimOutcome {
            status: ClaimResetStatus::NotClaimed,
            reason: Some(
                "A reset was already submitted. Check Claude Usage for the result.".into(),
            ),
            claim_url,
        };
    }

    // Record the attempt before a click that might reach Claude even if the reply is lost.
    journal.record(
        &idempotency_key,
        account_id,
        DEFAULT_CLAUDE_USAGE_URL,
        if holiday {
            "holiday_submitted"
        } else {
            "submitted"
        },
        observed_at_secs.saturating_add(client.now().saturating_duration_since(started).as_secs()),
    );
    if let Err(err) = journal.save_atomic(journal_path) {
        return ClaudeResetClaimOutcome {
            status: ClaimResetStatus::Unavailable,
            reason: Some(format!(
                "Failed to persist Claude reset journal before click: {err}"
            )),
            claim_url,
        };
    }

    let action = if holiday { "openHoliday" } else { "openReset" };
    let click_expr = reset_click_js(
        action,
        Some(&selector),
        expected_email,
        Some(eligible_until),
        Some(personal_plan),
    );
    let quota_expired = !still_exhausted();
    let denied = quota_expired
        || client
            .eval_js(&tab_id, &click_expr, deadline)
            .is_ok_and(|val| val.as_bool() == Some(false));
    if denied {
        // The browser rejected the exact click. A retry can inspect the page again.
        journal
            .entries
            .retain(|entry| entry.idempotency_key != idempotency_key);
        let _ = journal.save_atomic(journal_path);
        if quota_expired {
            return keep();
        }
        return ClaudeResetClaimOutcome {
            status: ClaimResetStatus::NotClaimed,
            reason: Some("Failed to click 'Reset for free' button".to_string()),
            claim_url,
        };
    }

    // Claude can redeem directly or show a separate confirmation.
    let confirm_deadline = deadline.min(client.now() + CONFIRM_WAIT);
    let mut confirmed = false;
    while client.now() < confirm_deadline {
        let remaining = confirm_deadline.saturating_duration_since(client.now());
        client.sleep(CONFIRM_POLL.min(remaining));
        if let Ok(val) = client.eval_js(
            &tab_id,
            &reset_page_js("inspectConfirm", None, None),
            confirm_deadline,
        ) && let Some(raw) = val.as_str()
            && let Ok(candidates) = serde_json::from_str::<Vec<CandidateControl>>(raw)
            && let Some(confirm_selector) = decide_confirm_action(&candidates)
        {
            if !still_exhausted() {
                return keep();
            }
            let result = client.eval_js(
                &tab_id,
                &reset_click_js(
                    "confirm",
                    Some(&confirm_selector),
                    expected_email,
                    Some(eligible_until),
                    Some(personal_plan),
                ),
                deadline,
            );
            if result.is_ok_and(|val| val.as_bool() == Some(false)) {
                return ClaudeResetClaimOutcome {
                    status: ClaimResetStatus::NotClaimed,
                    reason: Some(
                        "Claude reset confirmation changed. Review it in Claude Usage.".into(),
                    ),
                    claim_url,
                };
            }
            confirmed = true;
            break;
        }
    }

    let mut reason = "Clicked 'Reset for free' on Claude Usage";
    if holiday && !confirmed {
        let observation = client
            .eval_js(&tab_id, &reset_page_js("inspect", None, None), deadline)
            .ok()
            .and_then(|val| serde_json::from_str::<PageObservation>(val.as_str()?).ok());
        let offer_gone = observation.is_some_and(|obs| {
            matches!(
                decide_action(&obs, expected_email),
                InspectionDecision::NotOffered { .. }
            ) && !obs.confirmation_open
        });
        if !offer_gone {
            reason = "Claude reset outcome is uncertain. Check Usage before trying again.";
        }
    }

    let flush_wait = POST_CLICK_FLUSH.min(deadline.saturating_duration_since(client.now()));
    if !flush_wait.is_zero() {
        client.sleep(flush_wait);
    }

    ClaudeResetClaimOutcome {
        status: ClaimResetStatus::Submitted,
        reason: Some(reason.into()),
        claim_url,
    }
}

fn is_sign_in_reason(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    lower.contains("sign-in")
        || lower.contains("sign in")
        || lower.contains("login")
        || lower.contains("verification")
}

fn poll_for_decision<T: BrowserTransport>(
    client: &T,
    tab_id: &str,
    expected_email: Option<&str>,
    deadline: Instant,
) -> InspectionDecision {
    let mut first_hydrated_at: Option<Instant> = None;
    let mut opened_account_menu = false;
    let inspect = reset_page_js("inspect", None, None);
    let mut last_decision = InspectionDecision::NotClaimed {
        reason: "Timed out waiting for Claude usage page".to_string(),
    };

    while client.now() < deadline {
        if let Ok(val) = client.eval_js(tab_id, &inspect, deadline)
            && let Some(raw) = val.as_str()
            && let Ok(obs) = serde_json::from_str::<PageObservation>(raw)
        {
            let decision = decide_action(&obs, expected_email);
            last_decision = decision.clone();

            match decision {
                InspectionDecision::Click { .. } | InspectionDecision::Holiday { .. } => {
                    return decision;
                }
                InspectionDecision::NotClaimed { ref reason } => {
                    if obs.is_login_page || obs.is_challenge_page {
                        return decision;
                    }
                    if obs.hydrated && obs.signed_in_email.is_none() && !opened_account_menu {
                        let open = reset_page_js("openAccountMenu", None, None);
                        opened_account_menu = client
                            .eval_js(tab_id, &open, deadline)
                            .is_ok_and(|val| val.as_bool() == Some(true));
                    }
                    if reason.starts_with("Signed-in account")
                        || reason.starts_with("Ambiguous page state")
                    {
                        return decision;
                    }
                }
                InspectionDecision::NotOffered { .. } => {
                    if obs.hydrated {
                        let start = *first_hydrated_at.get_or_insert_with(|| client.now());
                        if client.now().saturating_duration_since(start) >= SETTLED_GRACE {
                            return decision;
                        }
                    }
                }
            }
        }

        let remaining = deadline.saturating_duration_since(client.now());
        if remaining.is_zero() {
            break;
        }
        client.sleep(POLL_INTERVAL.min(remaining));
    }

    last_decision
}

fn lock_journal(journal_path: &Path, deadline: Instant) -> Result<File, String> {
    if let Some(parent) = journal_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let mut lock_path = journal_path.as_os_str().to_os_string();
    lock_path.push(".lock");
    let file = private_file::open(Path::new(&lock_path), Create::OpenOrCreate)
        .map_err(|err| err.to_string())?;
    let wait_until = deadline.min(Instant::now() + MAX_LOCK_WAIT);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::Error(err)) => return Err(err.to_string()),
            Err(std::fs::TryLockError::WouldBlock) => {
                let remaining = wait_until.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(
                        "Another Claude reset is in progress. Check Usage before trying again."
                            .into(),
                    );
                }
                thread::sleep(LOCK_RETRY_INTERVAL.min(remaining));
            }
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ClaudeResetJournal {
    #[serde(default)]
    entries: Vec<ClaudeResetJournalEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ClaudeResetJournalEntry {
    idempotency_key: String,
    account_id: String,
    claim_url: String,
    status: String,
    recorded_at_secs: u64,
}

impl ClaudeResetJournal {
    fn load(path: &Path) -> Result<Self, String> {
        match fs::read_to_string(path) {
            Ok(raw) => {
                if raw.trim().is_empty() {
                    return Ok(Self::default());
                }
                serde_json::from_str(&raw).map_err(|err| {
                    format!(
                        "failed to parse claude reset journal `{}`: {err}",
                        path.display()
                    )
                })
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(format!(
                "failed to read claude reset journal `{}`: {err}",
                path.display()
            )),
        }
    }

    fn contains(&self, idempotency_key: &str) -> bool {
        self.entries
            .iter()
            .any(|e| e.idempotency_key == idempotency_key)
    }

    fn record(
        &mut self,
        idempotency_key: &str,
        account_id: &str,
        claim_url: &str,
        status: &str,
        recorded_at_secs: u64,
    ) {
        if self.contains(idempotency_key) {
            return;
        }
        self.entries.push(ClaudeResetJournalEntry {
            idempotency_key: idempotency_key.to_string(),
            account_id: account_id.to_string(),
            claim_url: claim_url.to_string(),
            status: status.to_string(),
            recorded_at_secs,
        });
    }

    fn save_atomic(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|err| {
                format!(
                    "failed to create journal directory `{}`: {err}",
                    parent.display()
                )
            })?;
        }
        let encoded = serde_json::to_vec_pretty(self)
            .map_err(|err| format!("failed to encode claude reset journal: {err}"))?;
        let seq = UNIQUE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = path.with_extension(format!("json.tmp.{}.{seq}", std::process::id()));
        {
            let mut f = private_file::open(&tmp_path, Create::New).map_err(|err| {
                format!(
                    "failed to create temp journal `{}`: {err}",
                    tmp_path.display()
                )
            })?;
            f.write_all(&encoded)
                .and_then(|()| f.sync_all())
                .map_err(|err| {
                    format!(
                        "failed to write temp journal `{}`: {err}",
                        tmp_path.display()
                    )
                })?;
        }
        fs::rename(&tmp_path, path).map_err(|err| {
            let _ = fs::remove_file(&tmp_path);
            format!(
                "failed to replace claude reset journal `{}`: {err}",
                path.display()
            )
        })?;
        private_file::sync_dir(
            path.parent()
                .filter(|dir| !dir.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )
        .map_err(|err| format!("failed to sync Claude reset journal directory: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::sync::Mutex;
    use std::time::Instant;

    fn exhausted_at(now: u64) -> ResetEligibility {
        ResetEligibility::from_native(
            &vapor_proto::UsageSnapshot {
                observed_at_secs: now,
                five_hour: Some(vapor_proto::QuotaWindow {
                    used: vapor_proto::BasisPoints::FULL,
                    resets_at_secs: Some(now + 3600),
                    window_secs: 18_000,
                }),
                weekly: Some(vapor_proto::QuotaWindow {
                    used: vapor_proto::BasisPoints::FULL,
                    resets_at_secs: Some(now + 3600),
                    window_secs: 604_800,
                }),
                ..Default::default()
            },
            now,
        )
    }

    struct MockBrowser {
        observation: Value,
        now: Mutex<Instant>,
        closed: Mutex<usize>,
        clicks: Mutex<usize>,
        opened: Mutex<usize>,
        profiles: Vec<String>,
        confirm_holiday: bool,
        confirmation_delay: Duration,
    }

    impl MockBrowser {
        fn new(profiles: Vec<&str>, observation: Value) -> Self {
            Self {
                now: Mutex::new(Instant::now()),
                profiles: profiles.into_iter().map(str::to_string).collect(),
                confirm_holiday: false,
                confirmation_delay: Duration::ZERO,
                observation,
                opened: Mutex::new(0),
                closed: Mutex::new(0),
                clicks: Mutex::new(0),
            }
        }
    }

    impl BrowserTransport for MockBrowser {
        fn now(&self) -> Instant {
            *self.now.lock().unwrap()
        }
        fn sleep(&self, duration: Duration) {
            *self.now.lock().unwrap() += duration;
        }

        fn list_connected_profiles(&self, _deadline: Instant) -> Result<Vec<String>, String> {
            Ok(self.profiles.clone())
        }

        fn open_tab(
            &self,
            _url: &str,
            _profile: &str,
            _deadline: Instant,
        ) -> Result<String, String> {
            *self.opened.lock().unwrap() += 1;
            Ok("tab_mock".to_string())
        }

        fn eval_js(
            &self,
            _tab_id: &str,
            expression: &str,
            _deadline: Instant,
        ) -> Result<Value, String> {
            if ["openReset", "openHoliday", "confirm"]
                .iter()
                .any(|action| expression.contains(&format!("(...[\"{action}\",")))
            {
                *self.clicks.lock().unwrap() += 1;
                return Ok(Value::Bool(true));
            }
            if expression.contains("(...[\"inspectConfirm\",") {
                self.sleep(self.confirmation_delay);
                let controls = if self.confirm_holiday {
                    json!([{"text":"Reset for free", "selector":"0"}])
                } else {
                    json!([])
                };
                return Ok(Value::String(controls.to_string()));
            }
            let mut observation = self.observation.clone();
            if observation["usageDialog"] == true && *self.clicks.lock().unwrap() != 0 {
                observation["candidates"] = json!([]);
            }
            Ok(Value::String(observation.to_string()))
        }

        fn close_tab(&self, _tab_id: &str) {
            *self.closed.lock().unwrap() += 1;
        }

        fn show_window(
            &self,
            _tab_id: &str,
            _visible: bool,
            _message: Option<&str>,
            _deadline: Instant,
        ) -> Result<(), String> {
            panic!("the reset claimer never shows a window");
        }
    }

    #[test]
    fn decide_action_enforces_exact_reset_for_free_and_excludes_paid_buttons() {
        let obs = PageObservation {
            url: DEFAULT_CLAUDE_USAGE_URL.to_string(),
            hydrated: true,
            usage_dialog: false,
            confirmation_open: false,
            signed_in_email: Some("alice@example.com".to_string()),
            is_login_page: false,
            is_challenge_page: false,
            candidates: vec![
                CandidateControl {
                    text: "Upgrade plan".to_string(),
                    selector: "[data-vapor-reset-id=\"vapor-reset-0\"]".to_string(),
                    test_id: None,
                    tag_name: "button".to_string(),
                    disabled: false,
                    visible: true,
                },
                CandidateControl {
                    text: "Buy extra usage".to_string(),
                    selector: "[data-vapor-reset-id=\"vapor-reset-1\"]".to_string(),
                    test_id: None,
                    tag_name: "button".to_string(),
                    disabled: false,
                    visible: true,
                },
            ],
        };
        assert!(matches!(
            decide_action(&obs, Some("alice@example.com")),
            InspectionDecision::NotOffered { .. }
        ));

        let mut offer_obs = obs.clone();
        offer_obs.candidates.push(CandidateControl {
            text: "  Reset   for  Free ".to_string(),
            selector: "[data-vapor-reset-id=\"vapor-reset-2\"]".to_string(),
            test_id: None,
            tag_name: "button".to_string(),
            disabled: false,
            visible: true,
        });
        assert_eq!(
            decide_action(&offer_obs, Some("alice@example.com")),
            InspectionDecision::Click {
                selector: "[data-vapor-reset-id=\"vapor-reset-2\"]".to_string(),
            }
        );

        // Wrong email must refuse to click even when offer is present.
        assert!(matches!(
            decide_action(&offer_obs, Some("bob@example.com")),
            InspectionDecision::NotClaimed { .. }
        ));
        for redirected in [
            "https://claude.ai/login",
            "https://other.example/settings/usage",
            "http://claude.ai/settings/usage",
        ] {
            let mut other_page = offer_obs.clone();
            other_page.url = redirected.into();
            assert!(matches!(
                decide_action(&other_page, Some("alice@example.com")),
                InspectionDecision::NotClaimed { .. }
            ));
        }

        // Cloudflare / anti-bot challenge must never be misclassified as NotOffered.
        let mut challenge_obs = obs.clone();
        challenge_obs.is_challenge_page = true;
        assert!(matches!(
            decide_action(&challenge_obs, None),
            InspectionDecision::NotClaimed { ref reason } if reason.contains("verification")
        ));

        // Unexpected redirect away from /settings/usage must not be misclassified as NotOffered.
        let mut redirect_obs = obs.clone();
        redirect_obs.url = "https://claude.ai/onboarding".to_string();
        assert!(matches!(
            decide_action(&redirect_obs, None),
            InspectionDecision::NotClaimed { ref reason } if reason.contains("redirected away")
        ));
    }

    // spec[verify harness.identity.not-fungible]
    #[test]
    fn holiday_usage_dialog_on_chat_has_two_reset_buttons() {
        let mut obs: PageObservation = serde_json::from_value(json!({
            "url": "https://claude.ai/new",
            "signedInEmail": "seat@example.org",
            "hydrated": true,
            "usageDialog": true,
            "candidates": [
                {"text":"Reset for free", "selector":"#holiday", "testId":"cedar-ember-card-use"},
                {"text":"Reset for free", "selector":"#also-holiday", "testId":"ce2-use"},
                {"text":"Buy usage credits", "selector":"#purchase"}
            ]
        }))
        .unwrap();
        let target = InspectionDecision::Holiday {
            selector: "#holiday".into(),
        };
        assert_eq!(decide_action(&obs, Some("seat@example.org")), target);
        assert!(matches!(
            decide_action(&obs, Some("other@example.org")),
            InspectionDecision::NotClaimed { .. }
        ));
        obs.hydrated = false;
        assert!(matches!(
            decide_action(&obs, Some("seat@example.org")),
            InspectionDecision::NotClaimed { .. }
        ));
    }

    #[test]
    fn the_holiday_offer_can_redeem_directly_or_with_confirmation_once() {
        use crate::codex_rpc::ClaimRequester;

        let page = json!({
            "url":"https://claude.ai/new", "usageDialog":true, "hydrated":true,
            "signedInEmail":"seat@example.org",
            "candidates":[{"text":"Reset for free","selector":"0","testId":HOLIDAY_CARD}]
        });
        for confirm in [false, true] {
            let dir = crate::claude_usage::test_dir();
            let journal = dir.join("claude-resets.json");
            let mut first = MockBrowser::new(vec!["claude:fixture"], page.clone());
            first.confirm_holiday = confirm;
            let claim = |browser: &MockBrowser, key, now, requester| {
                claim_claude_reset_with_transport(
                    browser,
                    "claude:fixture",
                    Some("seat@example.org"),
                    key,
                    &journal,
                    now,
                    Duration::from_secs(10),
                    requester,
                    exhausted_at(now),
                    "max",
                )
            };
            let now = 1_798_000_000;
            let too_early = claim_claude_reset_with_transport(
                &first,
                "claude:fixture",
                Some("seat@example.org"),
                "window-a",
                &journal,
                now,
                Duration::from_secs(10),
                ClaimRequester::Person,
                ResetEligibility::default(),
                "max",
            );
            assert_eq!(too_early.status, ClaimResetStatus::NotClaimed);
            assert_eq!(*first.opened.lock().unwrap(), 0);
            assert_eq!(
                claim(&first, "window-a", now, ClaimRequester::Unattended).status,
                ClaimResetStatus::NotClaimed
            );
            assert_eq!(*first.clicks.lock().unwrap(), 0);
            assert_eq!(
                claim(&first, "window-a", now, ClaimRequester::Person).status,
                ClaimResetStatus::Submitted
            );
            assert_eq!(*first.clicks.lock().unwrap(), 1 + usize::from(confirm));

            let retry = MockBrowser::new(vec!["claude:fixture"], page.clone());
            assert_eq!(
                claim(&retry, "window-b", now + 86_400, ClaimRequester::Person).status,
                ClaimResetStatus::NotClaimed
            );
            assert_eq!(*retry.clicks.lock().unwrap(), 0);
        }
    }

    #[test]
    fn a_natural_refresh_while_the_confirmation_opens_preserves_the_credit() {
        let mut browser = MockBrowser::new(
            vec!["claude:fixture"],
            json!({
                "url":"https://claude.ai/new", "usageDialog":true, "hydrated":true,
                "signedInEmail":"seat@example.org",
                "candidates":[{"text":"Reset for free","selector":"0","testId":HOLIDAY_CARD}]
            }),
        );
        browser.confirm_holiday = true;
        browser.confirmation_delay = Duration::from_secs(1);
        let now = 1_798_000_000;
        let eligibility = ResetEligibility::from_native(
            &vapor_proto::UsageSnapshot {
                observed_at_secs: now,
                weekly: Some(vapor_proto::QuotaWindow {
                    used: vapor_proto::BasisPoints::FULL,
                    resets_at_secs: Some(now + 1),
                    window_secs: 604_800,
                }),
                ..Default::default()
            },
            now,
        );
        let dir = crate::claude_usage::test_dir();
        let response = claim_claude_reset_with_transport(
            &browser,
            "claude:fixture",
            Some("seat@example.org"),
            "current",
            &dir.join("claude.json"),
            now,
            Duration::from_secs(5),
            crate::codex_rpc::ClaimRequester::Person,
            eligibility,
            "max",
        );
        assert_eq!(response.status, ClaimResetStatus::NotClaimed);
        assert_eq!(*browser.clicks.lock().unwrap(), 1);
    }

    #[test]
    fn check_returns_not_connected_without_opening_tab() {
        let mock = MockBrowser::new(vec!["default"], json!({}));
        let outcome =
            check_claude_reset_with_transport(&mock, "claude:work", None, Duration::from_secs(3));
        assert_eq!(outcome, ClaudeResetCheckOutcome::NotConnected);
        assert_eq!(*mock.opened.lock().unwrap(), 0);
    }

    #[test]
    fn check_verifies_offer_and_closes_tab() {
        let obs = json!({
            "url": DEFAULT_CLAUDE_USAGE_URL,
            "readyState": "complete",
            "hydrated": true,
            "signedInEmail": "seat@example.org",
            "isLoginPage": false,
            "candidates": [
                {
                    "text": "Reset for free",
                    "selector": "[data-vapor-reset-id=\"vapor-reset-0\"]",
                    "tagName": "button",
                    "disabled": false,
                    "visible": true
                }
            ]
        });
        let mut missing_email = obs.clone();
        missing_email["signedInEmail"] = Value::Null;
        let unverified = MockBrowser::new(vec!["claude:fixture"], missing_email);
        let outcome = check_claude_reset_with_transport(
            &unverified,
            "claude:fixture",
            Some("seat@example.org"),
            Duration::from_secs(5),
        );
        assert!(
            !outcome.is_offer_ready(),
            "a control alone cannot establish its payer"
        );
        assert_eq!(*unverified.closed.lock().unwrap(), 1);
        let mock = MockBrowser::new(vec!["claude:fixture"], obs);
        let outcome = check_claude_reset_with_transport(
            &mock,
            "claude:fixture",
            Some("seat@example.org"),
            Duration::from_secs(5),
        );
        assert!(outcome.is_offer_ready());
        assert_eq!(*mock.opened.lock().unwrap(), 1);
        assert_eq!(*mock.closed.lock().unwrap(), 1);
    }

    #[test]
    fn claim_persists_journal_before_click_and_blocks_duplicate_window() {
        let obs = json!({
            "url": DEFAULT_CLAUDE_USAGE_URL,
            "readyState": "complete",
            "hydrated": true,
            "signedInEmail": "seat@example.org",
            "isLoginPage": false,
            "candidates": [
                {
                    "text": "Reset for free",
                    "selector": "[data-vapor-reset-id=\"vapor-reset-0\"]",
                    "tagName": "button",
                    "disabled": false,
                    "visible": true
                }
            ]
        });

        let dir = crate::claude_usage::test_dir();
        let journal = dir.join("claude-resets.json");

        for (url, email) in [
            (DEFAULT_CLAUDE_USAGE_URL, None),
            (DEFAULT_CLAUDE_USAGE_URL, Some("another@example.org")),
            (
                "https://other.example/settings/usage",
                Some("seat@example.org"),
            ),
        ] {
            let mut observation = obs.clone();
            observation["url"] = url.into();
            observation["signedInEmail"] = json!(email);
            let browser = MockBrowser::new(vec!["claude:fixture"], observation);
            let result = claim_claude_reset_with_transport(
                &browser,
                "claude:fixture",
                Some("seat@example.org"),
                "1796698740",
                &journal,
                1_796_538_905,
                Duration::from_secs(10),
                crate::codex_rpc::ClaimRequester::Person,
                exhausted_at(1_796_538_905),
                "max",
            );
            assert_eq!(result.status, ClaimResetStatus::NotClaimed);
            assert_eq!(*browser.clicks.lock().unwrap(), 0);
            assert_eq!(*browser.closed.lock().unwrap(), 1);
            assert!(!journal.exists());
        }

        let mock = MockBrowser::new(vec!["claude:fixture"], obs);
        let started = mock.now();
        let first = claim_claude_reset_with_transport(
            &mock,
            "claude:fixture",
            Some("seat@example.org"),
            "1796698740",
            &journal,
            1_796_538_905,
            Duration::from_secs(10),
            crate::codex_rpc::ClaimRequester::Person,
            exhausted_at(1_796_538_910),
            "max",
        );
        assert_eq!(first.status, ClaimResetStatus::Submitted);
        assert_eq!(
            mock.now().duration_since(started),
            CONFIRM_WAIT + POST_CLICK_FLUSH
        );
        assert_eq!(*mock.clicks.lock().unwrap(), 1);
        assert_eq!(*mock.closed.lock().unwrap(), 1);

        // Second attempt in the same weekly window must be blocked by the journal without clicking.
        let second = claim_claude_reset_with_transport(
            &mock,
            "claude:fixture",
            Some("seat@example.org"),
            "1796698740",
            &journal,
            1_796_538_910,
            Duration::from_secs(10),
            crate::codex_rpc::ClaimRequester::Person,
            exhausted_at(1_796_538_910),
            "max",
        );
        assert_eq!(second.status, ClaimResetStatus::NotClaimed);
        assert_eq!(*mock.clicks.lock().unwrap(), 1);
    }
}
