// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Turns that a provider dropped, and when to ask again.
//!
//! A turn that dies on a provider failure stays stopped until somebody asks again: the CLI
//! shows its error above an empty prompt and waits. This module reads the provider's own
//! record of the failure, never the screen, and decides whether typing [`CONTINUE_PROMPT`]
//! is the right answer.
//!
//! Only failures that asking again can get past count as [`FailureKind::is_transient`]: a lost
//! or timed-out connection, a failing or overloaded server, a server that held requests back
//! for a moment, a computer that slept. Usage limits, account holds, and expired sign-ins go to the
//! wrapper to find another login. Only [`session_failure`] also reports unfamiliar
//! errors for the person to review.
//! A failure also stops being reported the moment anything follows it in the conversation,
//! so an interrupt, a typed message or a queued one always wins.
//!
//! # Wiring
//!
//! The parsers are pure functions over the end of a transcript. The caller:
//!
//! 1. locates the transcript that belongs to the terminal's own conversation and reads its
//!    end with [`read_tail`] ([`DEFAULT_TAIL_BYTES`] is enough);
//! 2. passes the text to [`claude_turn_failure`], [`codex_turn_failure`] or
//!    [`antigravity_turn_failure`];
//! 3. asks [`ContinuationPolicy::decide`] what to do with a reported failure;
//! 4. on [`ContinuationDecision::Continue`], reads the transcript once more, confirms the
//!    failure's [`TurnFailure::id`] is unchanged and the prompt is idle and empty, types
//!    [`CONTINUE_PROMPT`] with its submit key, and appends the time to the session's list of
//!    automatic continuations.
//!
//! That list is how one failure gets one answer: a continuation typed at or after a failure
//! was recorded settles it, and `decide` leaves it to the person from then on. A caller that
//! could not type anything simply records nothing and is asked again on its next read.
//!
//! Unfamiliar errors are redacted before shortening them for the queue.

use crate::antigravity::{QUOTA_ERROR_PATTERNS, parse_rfc3339_to_unix_secs};
use crate::stage::HandoffHistory;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use vapor_proto::PublicTurn;

/// The sentence typed to continue a turn that the provider dropped.
pub const CONTINUE_PROMPT: &str = "Continue the interrupted turn from the last confirmed result. Check completed work before repeating any action.";

/// How much of a transcript's end [`read_tail`] needs for the parsers here.
pub const DEFAULT_TAIL_BYTES: usize = 512 * 1024;

/// The first retry waits this long after the failure. Each further failure of the
/// conversation within the window doubles the wait, up to the longest.
const FIRST_WAIT_MS: u64 = 15_000;
const LONGEST_WAIT_MS: u64 = 30 * 60_000;
/// Failures count toward the wait for this long, and an older failure is left to the person.
pub(crate) const WINDOW_MS: u64 = 6 * 3_600_000;
/// The most failures a window holds before another retry.
const MOST_FAILURES: u32 = 12;

/// What kind of failure ended the latest turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// Asking again can get past it.
    Transient,
    /// A failed workspace lookup needs a fresh connection before retrying.
    CodexRouting,
    /// The account is out of usage. Asking again before it renews only fails again.
    UsageLimit,
    /// This login cannot continue until the person signs in again.
    SignInExpired,
    /// The provider stopped serving this account. Signing in again cannot fix it.
    AccountHeld,
    /// The service can't read what the answers of another login left encrypted in this
    /// conversation. Every request in it fails. In a new one this login works.
    ConversationRefused,
    /// The client reported an error that only the person can assess.
    Unrecognized,
}

impl FailureKind {
    pub fn is_transient(self) -> bool {
        matches!(self, Self::Transient | Self::CodexRouting)
    }

    /// Whether the wrapper can carry on with this turn in another client.
    pub fn can_move(self) -> bool {
        matches!(self, Self::UsageLimit | Self::ConversationRefused) || self.login_blocked()
    }

    /// Neither a quota reset nor a different model can restore this login.
    pub fn login_blocked(self) -> bool {
        matches!(self, Self::SignInExpired | Self::AccountHeld)
    }
}

/// The wrapper and daemon use this reason to keep sign-ins out of quota history.
pub const CLAUDE_SIGN_IN_EXPIRED: &str = "Claude sign-in expired";
pub const CODEX_SIGN_IN_EXPIRED: &str = "Codex sign-in expired";
pub const ANTIGRAVITY_SIGN_IN_EXPIRED: &str = "Antigravity sign-in expired";

/// Claude Code's notice, without the optional private reference number.
pub const CLAUDE_ACCOUNT_HELD: &str = "Your account is on hold and can't use Claude Code. View details or appeal: https://claude.ai/restricted";
/// Claude Code has one error for all of these. The login is signed in, so a sign-in doesn't help.
pub const CLAUDE_NO_ACCESS: &str = "This login can't use Claude Code: the plan ended or isn't paid, the seat is gone, or the organization doesn't allow it";

const CODEX_CONVERSATION_REFUSED: &str = "Codex can't read an encrypted part of this conversation";

const CODEX_WORKSPACE_ACCESS: &str =
    "This account is not currently authorized to use Codex in this workspace.";
const CODEX_HOLDS: &[&str] = &[
    CODEX_WORKSPACE_ACCESS,
    "Your account has been deactivated.",
    "Your OpenAI account has been deactivated.",
    "Your account has been suspended.",
    "Your account has been disabled.",
    "Your account has been closed.",
    "Your workspace has been deactivated.",
    "You do not have an account because it has been deleted or deactivated.",
];
const CODEX_HOLD_CODES: &[&str] = &[
    "account_deactivated",
    "account_suspended",
    "account_disabled",
    "organization_deactivated",
    "workspace_deactivated",
];

// Only carry a public help link the service supplied. Never forward
// request IDs, sign-in links, or arbitrary text from an HTTP response.
fn codex_help_link(word: &str) -> bool {
    matches!(
        word,
        "help.openai.com"
            | "https://help.openai.com"
            | "https://help.openai.com/"
            | "https://openai.com/form/appeal/"
            | "https://openai.com/form/appeal"
    )
}

const AGY_BLOCKED: &str = "Your account is blocked due to a Terms of Service violation.";
const AGY_APPEAL: &str = "Submit an appeal";

fn agy_appeal_link(link: &str) -> bool {
    // Never copy a query, fragment, or sign-in URL from a service error.
    if link.len() + AGY_APPEAL.len() + 1 > 120 {
        return false;
    }
    let Some((host, path)) = link
        .strip_prefix("https://")
        .and_then(|url| url.split_once('/'))
    else {
        return false;
    };
    let public = match host {
        "forms.gle" | "goo.gle" => !path.contains('/'),
        "docs.google.com" => path.starts_with("forms/") && path.ends_with("/viewform"),
        "support.google.com" | "antigravity.google" => true,
        _ => false,
    };
    public
        && !path.is_empty()
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'/'))
}

pub fn provider_hold(provider: vapor_proto::ProviderKind, reason: &str) -> bool {
    match provider {
        vapor_proto::ProviderKind::Claude => {
            matches!(reason, CLAUDE_ACCOUNT_HELD | CLAUDE_NO_ACCESS)
        }
        vapor_proto::ProviderKind::Codex => {
            let notice = reason
                .rsplit_once(' ')
                .filter(|(_, link)| codex_help_link(link))
                .map_or(reason, |(text, _)| text);
            CODEX_HOLDS.contains(&notice) || CODEX_HOLD_CODES.contains(&notice)
        }
        vapor_proto::ProviderKind::Grok => crate::grok::access_issue(reason).is_some(),
        vapor_proto::ProviderKind::Antigravity => {
            reason == AGY_BLOCKED
                || reason.rsplit_once(' ').is_some_and(|(text, link)| {
                    matches!(text, AGY_BLOCKED | AGY_APPEAL) && agy_appeal_link(link)
                })
        }
    }
}

/// A confirmed access problem is distinct from an exhausted allowance.
/// Only reasons the client adapter recognizes can appear here. [usage.login]
pub fn hold_reason(
    provider: vapor_proto::ProviderKind,
    readiness: &vapor_proto::AccountReadiness,
) -> Option<&str> {
    match readiness {
        vapor_proto::AccountReadiness::Limited {
            resets_at_secs: None,
            reason,
        } if provider_hold(provider, reason) => Some(reason),
        _ => None,
    }
}

/// A provider refusal has no deadline and can sit under a temporary operator hold.
pub fn account_held(account: &vapor_proto::AccountRecord) -> bool {
    hold_reason(
        account.provider,
        &vapor_core::lease::provider_readiness(account),
    )
    .is_some()
}

/// The failure a conversation's latest turn ended on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnFailure {
    /// Stable identity of this failure record (same record → same id across re-reads).
    pub id: String,
    pub kind: FailureKind,
    /// When the failure was recorded, epoch milliseconds (0 if the record has no timestamp).
    pub at_ms: u64,
    /// Short human-readable cause for UI and logs, e.g. "API overloaded (529)".
    /// Unrecognized errors carry one redacted line of at most 120 characters.
    pub summary: String,
    /// The transient failures the transcript text holds in the six hours up to this one,
    /// this one included. Always 1 for a Claude or Codex usage limit.
    pub recent: u32,
}

/// Include errors that belong only in the session's queue item. Readers for
/// automatic actions continue to return only failures they understand.
pub fn session_failure(
    provider: vapor_proto::ProviderKind,
    tail: &str,
    claude_session: Option<&str>,
) -> Option<TurnFailure> {
    use vapor_proto::ProviderKind;
    match provider {
        ProviderKind::Claude => claude_failure(tail, Some(claude_session?)),
        ProviderKind::Codex => codex_failure(tail),
        ProviderKind::Antigravity => agy_failure(tail),
        ProviderKind::Grok => None,
    }
}

fn unrecognized(words: &str) -> Option<String> {
    if matches!(words.trim(), "Canceled by user" | "Cancelled by user") {
        return None;
    }
    let clean = vapor_core::secrets::redact_secrets(words);
    let line = clean.replace(char::is_control, " ");
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    (!line.is_empty()).then(|| line.chars().take(120).collect())
}

/// A record's time in epoch milliseconds, from its RFC 3339 timestamp.
pub(crate) fn record_ms(timestamp: &Value) -> Option<u64> {
    Some(record_interval(timestamp)?.start)
}

/// Latest possible millisecond for a record with limited precision.
/// Use only to prevent a replay. Authorizing work requires the lower bound.
pub(crate) fn record_latest_ms(timestamp: &Value) -> Option<u64> {
    record_interval(timestamp)?.next_back()
}

/// The milliseconds consistent with the precision of a recorded timestamp.
/// A whole second can contain both a refusal and work that follows it.
fn record_interval(timestamp: &Value) -> Option<std::ops::Range<u64>> {
    let timestamp = timestamp.as_str().filter(|stamp| stamp.is_ascii())?;
    let secs = parse_rfc3339_to_unix_secs(timestamp)?;
    let mut ms = 0;
    let mut width = 1000;
    if let Some(fraction) = timestamp.as_bytes()[19..].strip_prefix(b".") {
        let digits = fraction.iter().take_while(|b| b.is_ascii_digit()).take(3);
        for (digit, scale) in digits.zip([100, 10, 1]) {
            ms += u64::from(digit - b'0') * scale;
            width = scale;
        }
    }
    let start = secs.checked_mul(1000)?.checked_add(ms)?;
    Some(start..start.checked_add(width)?)
}

/// A failure's identity: its record's timestamp as written, with whatever else tells two
/// records of one instant apart. A record without a timestamp is identified by its line.
fn failure_id(provider: &str, timestamp: &Value, extra: &[u8], line: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(provider.as_bytes());
    match timestamp.as_str() {
        Some(timestamp) => {
            digest.update(b"\0at\0");
            digest.update(timestamp.as_bytes());
            digest.update(b"\0");
            digest.update(extra);
        }
        None => {
            digest.update(b"\0line\0");
            digest.update(line.trim().as_bytes());
        }
    }
    let mut id = String::with_capacity(64);
    for byte in digest.finalize() {
        use std::fmt::Write as _;
        let _ = write!(&mut id, "{byte:02x}");
    }
    id
}

/// A cause with the server's status, when the record has one.
fn with_status(cause: &str, status: &Value) -> String {
    match status.as_u64() {
        Some(code) => format!("{cause} ({code})"),
        None => cause.to_owned(),
    }
}

/// A server status that asking again can get past: none, or a server error.
fn server_status(status: &Value) -> bool {
    status.is_null() || status.as_u64().is_some_and(|code| code >= 500)
}

/// The kinds Claude gives a failed request that asking again can get past: the connection was
/// lost or never made, the request timed out, the response stopped or never came, the
/// computer slept, or the answer arrived empty or in a form the client could not read.
fn claude_transient_kind(kind: &Value) -> bool {
    matches!(
        kind.as_str(),
        Some(
            "connection_failed"
                | "no_response"
                | "request_timeout"
                | "stream_idle_timeout"
                | "computer_slept"
                | "empty_completion"
                | "unexpected_response"
        )
    )
}

/// The words of Claude's record of a failed request. The notice that the server sheds a
/// model's load has no kind of its own, and a limit's reset time is only in the words.
fn claude_error_words(row: &Value) -> impl Iterator<Item = &str> {
    let content = &row["message"]["content"];
    let blocks = content.as_array().into_iter().flatten();
    (content.as_str().into_iter()).chain(blocks.filter_map(|block| block["text"].as_str()))
}

/// Whether the words of a failed request name a limit: how much is left, or when it resets.
fn claude_limit_words(row: &Value) -> bool {
    claude_error_words(row)
        .any(|words| words.contains("limit reached") || words.contains("resets "))
}

fn claude_high_load(row: &Value) -> bool {
    claude_error_words(row).any(|words| words.contains(" is experiencing high load"))
}

pub(crate) fn claude_failed(row: &Value) -> bool {
    row["type"] == "assistant" && row["isApiErrorMessage"] == true
}

/// Whether Claude's record of a failed request names a failure that asking again can get
/// past: the server failed, was overloaded or never answered, the connection was lost, or the
/// server held requests back for a moment.
pub(crate) fn claude_transient(row: &Value) -> bool {
    if !claude_failed(row) {
        return false;
    }
    // An error code names a cause of the server's own, such as a spend limit or a refused
    // policy, that asking again doesn't get past.
    if !row["apiErrorCode"].is_null() {
        return false;
    }
    let (kind, status) = (&row["apiError"], &row["apiErrorStatus"]);
    match row["error"].as_str() {
        Some("server_error" | "overloaded") => {
            (kind.is_null() || claude_transient_kind(kind)) && server_status(status)
        }
        // A stream that went quiet or a response the client couldn't read can end without a
        // server's answer to classify it. Its kind still says what happened.
        Some("unknown") => claude_transient_kind(kind) && server_status(status),
        // A 429 that the client calls a moment's hold, or the server shedding a model's
        // load. The client can mark a 429 it can't place as transient, a spend limit among
        // them, and a usage limit can come without its kind.
        Some("rate_limit") => {
            kind.is_null()
                && !claude_usage_limit(row)
                && (row["apiErrorIsTransient"] == true && (status.is_null() || status == 429)
                    || claude_high_load(row))
        }
        _ => false,
    }
}

fn claude_synthetic_usage_limit_notice(words: &str) -> bool {
    let words = words.replace('\u{2019}', "'");
    let words = words.trim().trim_start_matches('⚠').trim_start();
    // What is paid for beyond a plan can be used up too, and gives no reset time.
    [
        "Usage limit reached",
        "You're out of usage credits",
        "You're out of extra usage",
        "Your organization is out of usage credits",
        "The organization you're using is out of usage credits",
    ]
    .iter()
    .any(|start| words.starts_with(start))
        || words.strip_prefix("You've hit your ").is_some_and(|rest| {
            rest.contains("limit")
                && [
                    "resets",
                    "monthly",
                    "/upgrade",
                    "/usage-credits",
                    "/extra-usage",
                ]
                .iter()
                .any(|part| rest.contains(part))
        })
}

/// Whether Claude's record of a failed request says the account is out of usage: the limit's
/// own kind, its quota figures, its reset time, or an inline `<synthetic>` usage-limit notice.
pub(crate) fn claude_usage_limit(row: &Value) -> bool {
    if claude_failed(row)
        && row["error"] == "rate_limit"
        && (row["apiError"] == "usage_limit_reached"
            || !row["quotaLimits"].is_null()
            || claude_limit_words(row))
    {
        return true;
    }
    if row["type"] != "assistant" || !row["apiErrorCode"].is_null() {
        return false;
    }
    let synthetic_or_api_error =
        row["message"]["model"] == "<synthetic>" || row["isApiErrorMessage"] == true;
    let compatible_error = matches!(
        row["error"].as_str(),
        None | Some("rate_limit" | "billing_error" | "unknown")
    );
    synthetic_or_api_error
        && compatible_error
        && claude_error_words(row).any(claude_synthetic_usage_limit_notice)
}

fn claude_error_text(row: &Value) -> Option<&str> {
    let content = &row["message"]["content"];
    match content.as_array().map(Vec::as_slice) {
        Some([block]) if block["type"] == "text" => block["text"].as_str(),
        _ => content.as_str(),
    }
}

/// Why this login can't go on, although it is signed in.
fn claude_hold(row: &Value) -> Option<&'static str> {
    if !claude_failed(row) {
        return None;
    }
    if row["error"] == "oauth_org_not_allowed" {
        return Some(CLAUDE_NO_ACCESS);
    }
    let text = claude_error_text(row)?.trim();
    let notice = text
        .split_once(" (Reference: ")
        .map_or(text, |(notice, _)| notice);
    matches!(
        notice,
        CLAUDE_ACCOUNT_HELD | "Your account is on hold and can't use Claude Code."
    )
    .then_some(CLAUDE_ACCOUNT_HELD)
}

fn claude_sign_in_expired(row: &Value) -> bool {
    claude_failed(row)
        && row["error"] == "authentication_failed"
        && (row["apiErrorStatus"].is_null() || row["apiErrorStatus"] == 401)
}

/// Whether this row says that the login itself can't go on. It shows no progress, so the
/// work before it must still be told from a request that nobody began.
pub(crate) fn claude_refused(row: &Value) -> bool {
    claude_usage_limit(row) || claude_sign_in_expired(row) || claude_hold(row).is_some()
}

fn claude_summary(row: &Value, kind: FailureKind) -> String {
    if let Some(reason) = claude_hold(row).filter(|_| kind == FailureKind::AccountHeld) {
        return reason.to_owned();
    }
    if kind == FailureKind::SignInExpired {
        return CLAUDE_SIGN_IN_EXPIRED.to_owned();
    }
    if kind == FailureKind::UsageLimit {
        return "Claude usage limit reached".to_owned();
    }
    let cause = match (row["error"].as_str(), row["apiError"].as_str()) {
        (Some("rate_limit"), _) if claude_high_load(row) => "Model under high load",
        (Some("rate_limit"), _) => "API temporarily limiting requests",
        (_, Some("connection_failed")) => "Connection to the API failed",
        (_, Some("no_response")) => "No response from the API",
        (_, Some("request_timeout")) => "API request timed out",
        (_, Some("stream_idle_timeout")) => "API stream went idle",
        (_, Some("computer_slept")) => "Computer slept during the request",
        (_, Some("empty_completion")) => "API returned an empty response",
        (_, Some("unexpected_response")) => "Unexpected API response",
        (Some("overloaded"), _) => "API overloaded",
        _ => "API server error",
    };
    with_status(cause, &row["apiErrorStatus"])
}

/// Latest unresolved failure at the end of a Claude transcript, if the turn ended on one.
///
/// `transcript_tail` is the end of the conversation's JSONL file. It may begin mid-file, and
/// a last line that is still being written (no line feed yet) means nothing is reported until
/// it is complete.
///
/// The failure is the latest `assistant` row with `isApiErrorMessage`. Rows of helper agents
/// (`isSidechain`, `agentId`), the client's own notes on the ended turn, the commands it ran
/// without the agent, and its bookkeeping may follow it. A message that waits in the client,
/// or a result that it added without asking the model, leaves a usage limit as it is. After a
/// server error the client goes on with it by itself. Any other `user`, `assistant`,
/// `attachment`, `system` or `queue-operation` row answers the failure, and nothing is
/// reported.
///
/// Rows are not matched against a session id, so the caller must pass the transcript of the
/// terminal's own conversation, and [`ContinuationPolicy::decide`] must be told when that
/// terminal's client started: a failure copied in from a resumed conversation is not this
/// client's to answer.
pub fn claude_turn_failure(transcript_tail: &str) -> Option<TurnFailure> {
    claude_failure(transcript_tail, None)
}

/// As for [`claude_turn_failure`], with the session id required on a login or usage
/// refusal. A fork may include another conversation's error.
pub fn claude_session_failure(transcript_tail: &str, session: &str) -> Option<TurnFailure> {
    claude_failure(transcript_tail, Some(session)).filter(|f| f.kind != FailureKind::Unrecognized)
}

fn claude_failure(transcript_tail: &str, session: Option<&str>) -> Option<TurnFailure> {
    let rows = crate::completed_turn::compact_claude(transcript_tail)?;
    let mut latest: Option<TurnFailure> = None;
    let mut waiting = false;
    for line in rows.lines().rev() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            break;
        };
        if let Some(latest) = &mut latest {
            if claude_transient(&row)
                && let Some(at_ms) = record_ms(&row["timestamp"])
            {
                if latest.at_ms.saturating_sub(at_ms) >= WINDOW_MS {
                    break;
                }
                latest.recent = latest.recent.saturating_add(1);
            }
            continue;
        }
        match row["type"].as_str() {
            Some("assistant") if claude_failed(&row) || claude_usage_limit(&row) => {
                let held = claude_hold(&row).is_some();
                let kind = if !held && claude_transient(&row) {
                    FailureKind::Transient
                } else if session.is_some_and(|id| row["sessionId"] != id) {
                    return None;
                } else if held {
                    FailureKind::AccountHeld
                } else if claude_sign_in_expired(&row) {
                    FailureKind::SignInExpired
                } else if claude_usage_limit(&row) {
                    FailureKind::UsageLimit
                } else if session.is_some() {
                    FailureKind::Unrecognized
                } else {
                    return None;
                };
                // A rewritten row at the same instant cannot turn a quota report
                // into a sign-out, or the other way around, during a switch.
                let cause: &[u8] = match kind {
                    FailureKind::AccountHeld => b"held",
                    FailureKind::SignInExpired => b"auth",
                    _ => &[],
                };
                let failure = TurnFailure {
                    id: failure_id("claude", &row["timestamp"], cause, line),
                    kind,
                    at_ms: record_ms(&row["timestamp"]).unwrap_or(0),
                    summary: if kind == FailureKind::Unrecognized {
                        unrecognized(claude_error_text(&row)?)?
                    } else {
                        claude_summary(&row, kind)
                    },
                    recent: 1,
                };
                if kind != FailureKind::Transient {
                    return Some(failure);
                }
                if waiting || crate::claude::question_pending(&rows) {
                    return None;
                }
                latest = Some(failure);
            }
            Some("queue-operation") if row["operation"] == "enqueue" => waiting = true,
            // Anything else in the conversation answers the failure: a typed message, a
            // command, an attachment, a reply, a compaction.
            Some("user" | "assistant" | "attachment" | "system" | "queue-operation") => {
                return None;
            }
            _ => {}
        }
    }
    latest
}

/// Only one of Codex's connection errors can supply a response status.
fn codex_http_status(info: &Value) -> Option<&Value> {
    let kinds = info.as_object().filter(|kinds| kinds.len() == 1)?;
    let (kind, detail) = kinds.iter().next()?;
    matches!(
        kind.as_str(),
        "http_connection_failed"
            | "response_stream_connection_failed"
            | "response_stream_disconnected"
            | "response_too_many_failed_attempts"
    )
    .then(|| &detail["http_status_code"])
}

/// Why a turn failed. When Codex couldn't shorten a long conversation before the turn, it says
/// that first.
fn codex_words(error: &Value) -> &str {
    let words = error["message"].as_str().unwrap_or_default().trim();
    words
        .strip_prefix("Error running remote compact task: ")
        .unwrap_or(words)
}

/// Whether a Codex turn's error names a failure that asking again can get past: the
/// connection or its stream was lost, the server failed or was overloaded, or Codex used up
/// its own retries on such a failure.
fn codex_transient(error: &Value) -> bool {
    match &error["codex_error_info"] {
        Value::String(kind) => match kind.as_str() {
            "server_overloaded"
            | "internal_server_error"
            | "rate_limit_exceeded"
            | "policy_capacity_unavailable" => true,
            // Current Codex names a dropped stream only in its message.
            "other" => codex_words(error).starts_with("stream disconnected before completion"),
            _ => false,
        },
        info => codex_http_status(info).is_some_and(server_status),
    }
}

// Codex reports this as "other". Only its own unanswered completion can
// request a network check. A stream warning or a quoted message cannot.
fn codex_routing_failed(event: &Value) -> bool {
    matches!(
        event["type"].as_str(),
        Some("task_complete" | "turn_complete")
    ) && event.get("last_agent_message") == Some(&Value::Null)
        && event["error"]["codex_error_info"] == "other"
        && codex_words(&event["error"]) == "workspace routing discovery failed"
}

fn codex_usage_limit(error: &Value) -> bool {
    match &error["codex_error_info"] {
        Value::String(kind) => matches!(
            kind.as_str(),
            "usage_limit_exceeded"
                | "api_key_spend_limit_exceeded"
                | "project_spend_limit_exceeded"
                | "organization_spend_limit_exceeded"
                | "gateway_spend_limit_exceeded"
        ),
        Value::Object(kinds) => {
            kinds.len() == 1
                && kinds
                    .get("usage_limit_exceeded")
                    .is_some_and(Value::is_object)
        }
        _ => false,
    }
}

/// Codex appends connection details after the JSON response body.
fn response_body(message: &str) -> Option<Value> {
    let mut values = serde_json::Deserializer::from_str(message).into_iter();
    values.next()?.ok()
}

fn codex_hold(error: &Value) -> Option<String> {
    let info = &error["codex_error_info"];
    let code = info.as_str().filter(|code| CODEX_HOLD_CODES.contains(code));
    if code.is_none()
        && !info.is_null()
        && info != "other"
        && info != "unauthorized"
        && !codex_http_status(info).is_some_and(|status| status == 401 || status == 403)
    {
        return None;
    }
    let message = codex_words(error);
    let message = message
        .strip_prefix("stream disconnected before completion: ")
        .unwrap_or(message);
    let message = message
        .strip_prefix("unexpected status 401 Unauthorized: ")
        .or_else(|| message.strip_prefix("unexpected status 403 Forbidden: "))
        .unwrap_or(message);
    let response = if message.starts_with('{') {
        response_body(message)
    } else {
        None
    };
    let (body, words) = match &response {
        Some(value) => {
            let body = value
                .get("error")
                .or_else(|| value.get("detail"))
                .unwrap_or(value);
            (body, body["message"].as_str().unwrap_or_default())
        }
        None => (error, message),
    };
    let sentence = CODEX_HOLDS.iter().copied().find(|sentence| {
        words
            .strip_prefix(*sentence)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    });
    let notice = sentence.or(code).or_else(|| {
        ["code", "type"]
            .into_iter()
            .filter_map(|field| body[field].as_str())
            .find(|value| CODEX_HOLD_CODES.contains(value))
    })?;
    let link = words
        .split_whitespace()
        .map(|s| s.trim_end_matches('.'))
        .find(|s| codex_help_link(s));
    Some(match link {
        Some(link) => format!("{notice} {link}"),
        None => notice.to_owned(),
    })
}

/// A failed refresh can arrive as "other". Only the client's complete
/// instruction to sign back in counts, and only on a terminal error.
fn codex_refusal(error: &Value) -> Option<(FailureKind, String)> {
    if codex_usage_limit(error) {
        return Some((
            FailureKind::UsageLimit,
            "Codex usage limit reached".to_owned(),
        ));
    }
    if let Some(notice) = codex_hold(error) {
        return Some((FailureKind::AccountHeld, notice));
    }
    // Codex passes on the answer of the service as it is.
    let answer = response_body(codex_words(error));
    if answer.is_some_and(|body| body["error"]["code"] == "invalid_encrypted_content") {
        return Some((
            FailureKind::ConversationRefused,
            CODEX_CONVERSATION_REFUSED.to_owned(),
        ));
    }
    let expired = || (FailureKind::SignInExpired, CODEX_SIGN_IN_EXPIRED.to_owned());
    let info = &error["codex_error_info"];
    if info == "unauthorized" || codex_http_status(info).is_some_and(|status| status == 401) {
        return Some(expired());
    }
    if !info.is_null() && info != "other" {
        return None;
    }
    let rest = codex_words(error).strip_prefix("Your access token could not be refreshed")?;
    if rest
        == " because you have since logged out or signed in to another account. Please sign in again."
    {
        return Some(expired());
    }
    let why = rest.strip_suffix(". Please log out and sign in again.")?;
    matches!(
        why,
        "" | " because your refresh token has expired"
            | " because your refresh token was already used"
            | " because your refresh token was revoked"
    )
    .then(expired)
}

fn codex_transient_summary(error: &Value) -> String {
    match &error["codex_error_info"] {
        Value::String(kind) => match kind.as_str() {
            "server_overloaded" => "Codex server overloaded",
            "internal_server_error" => "Codex internal server error",
            "rate_limit_exceeded" => "Codex rate limit reached",
            "policy_capacity_unavailable" => "Codex policy capacity unavailable",
            _ => "Codex stream disconnected before completion",
        }
        .to_owned(),
        Value::Object(kinds) => match kinds.iter().next() {
            Some((kind, detail)) => {
                let cause = match kind.as_str() {
                    "http_connection_failed" => "Codex connection failed",
                    "response_stream_connection_failed" => {
                        "Codex response stream failed to connect"
                    }
                    "response_stream_disconnected" => "Codex response stream disconnected",
                    _ => "Codex gave up after repeated failed attempts",
                };
                with_status(cause, &detail["http_status_code"])
            }
            None => "Codex turn failed".to_owned(),
        },
        _ => "Codex turn failed".to_owned(),
    }
}

/// The client also reports user-message echoes as items. Those are
/// handled separately when checking which request reached a replacement.
fn codex_work_item(event: &Value) -> bool {
    matches!(
        event["type"].as_str(),
        Some("item_started" | "item_completed")
    ) && matches!(
        event["item"]["type"].as_str(),
        Some(
            "AgentMessage"
                | "CommandExecution"
                | "FileChange"
                | "McpToolCall"
                | "DynamicToolCall"
                | "CollabAgentToolCall"
                | "SubAgentActivity"
                | "WebSearch"
                | "ImageView"
                | "ImageGeneration"
                | "Reasoning"
                | "Plan"
                | "ContextCompaction"
                | "RequestUserInput"
                | "Extension"
        )
    )
}

fn codex_response_work(item: &Value) -> bool {
    matches!(
        item["type"].as_str(),
        Some(
            "reasoning"
                | "agent_message"
                | "function_call"
                | "function_call_output"
                | "custom_tool_call"
                | "custom_tool_call_output"
                | "web_search_call"
        )
    )
}

/// Activity that invalidates an earlier failure, on the screen or in the log.
pub(crate) fn codex_turn_activity(row: &Value) -> bool {
    let item = &row["payload"];
    match (row["type"].as_str(), item["type"].as_str()) {
        (Some("event_msg"), _) if codex_work_item(item) => true,
        (Some("event_msg"), Some("item_started" | "item_completed"))
            if item["item"]["type"] == "UserMessage" =>
        {
            true
        }
        (Some("event_msg"), Some("request_user_input")) => true,
        (
            Some("event_msg"),
            Some(
                "task_started" | "turn_started" | "turn_aborted" | "task_aborted" | "user_message"
                | "agent_message" | "exec_command_begin" | "exec_command_end",
            ),
        ) => true,
        (Some("response_item"), Some("message")) => {
            matches!(item["role"].as_str(), Some("user" | "assistant"))
        }
        (Some("response_item"), _) => codex_response_work(item),
        _ => false,
    }
}

/// Latest unresolved failure at the end of a Codex rollout, if the turn ended on one.
///
/// The failure is the `error` of the
/// latest `task_complete`, or a bare `error` event that an empty `task_complete` follows (an
/// older Codex records it that way). A later turn, abort, message, tool
/// activity, or completion that replied answers it. A `stream_error` is
/// Codex reconnecting, not a failed turn.
///
/// A usage limit, account hold, or expired sign-in also counts when its bare `error` event
/// is the last word so far. The tail may begin mid-file. An incomplete
/// last line postpones the decision.
pub fn codex_turn_failure(rollout_tail: &str) -> Option<TurnFailure> {
    codex_failure(rollout_tail).filter(|f| f.kind != FailureKind::Unrecognized)
}

fn codex_failure(rollout_tail: &str) -> Option<TurnFailure> {
    let raw = scan_codex_failure(rollout_tail, false);
    if raw.is_none()
        && !(rollout_tail.contains("\"turn_id\"") && codex_failure_candidate(rollout_tail))
    {
        return None;
    }
    let (status, _, _, replayed) = crate::codex::turn_context(rollout_tail);
    if status.disputed_completion || status.aborted {
        return None;
    }
    if !replayed {
        return raw;
    }
    let records = crate::codex::decision_records(rollout_tail, true)?;
    scan_codex_failure(&records, false)
}

/// A tagged request or abort *might* be an old echo. Scan past it
/// only to decide whether a clipped log needs validation. This hint
/// never supplies a failure or authorizes a switch.
pub(crate) fn codex_failure_candidate(tail: &str) -> bool {
    scan_codex_failure(tail, true).is_some()
}

/// [limit.switch] A queued message can hit the same limit before the
/// previous commands exit. Trace each owner back through consecutive
/// refused turns. The start of each later turn must separate the two ends.
fn verify_earlier_codex_refusals(
    before: &str,
    latest: &str,
    mut at: u64,
    mut starts: HashMap<String, u64>,
) -> Option<()> {
    let mut turn = latest.to_owned();
    let mut opened = None;
    for line in before.lines().rev() {
        let row: Value = serde_json::from_str(line).ok()?;
        let event = &row["payload"];
        match (row["type"].as_str(), event["type"].as_str()) {
            (Some("event_msg"), Some("task_started" | "turn_started")) => {
                let start = record_interval(&row["timestamp"])?;
                if opened.is_some() || event["turn_id"] != turn || start.end - 1 > at {
                    return None;
                }
                opened = Some(start);
            }
            (Some("event_msg"), Some("task_complete" | "turn_complete")) => {
                let id = event["turn_id"].as_str()?;
                let end = record_interval(&row["timestamp"])?;
                let next = opened.take()?;
                // Log order breaks a tie between precise markers. Overlapping
                // ranges from lower-precision clocks cannot establish the order.
                let tied = end == next && end.end - end.start == 1;
                if id.trim().is_empty()
                    || id == turn
                    || (end.end > next.start && !tied)
                    || event.get("last_agent_message") != Some(&Value::Null)
                    || !codex_usage_limit(&event["error"])
                    || event["error"]
                        .get("turn_id")
                        .is_some_and(|owner| owner != id)
                    || starts.remove(id).is_some_and(|start| start >= end.start)
                {
                    return None;
                }
                if starts.is_empty() {
                    return Some(());
                }
                at = end.start;
                turn = id.to_owned();
            }
            (Some("event_msg"), Some("turn_aborted" | "task_aborted" | "error")) => return None,
            _ if opened.is_some() && codex_turn_activity(&row) => return None,
            _ => {}
        }
    }
    None
}

/// Ignore late command exits after a refusal or failed lookup on the same turn.
/// Cross turn boundaries only for consecutive usage limits. Keep the latest
/// failure for the retry and the original records for activity checks.
fn before_late_codex_exits(tail: &str) -> Option<&str> {
    let mut starts = HashMap::<String, u64>::new();
    let mut earliest_exit = u64::MAX;
    let mut earliest_completed = u64::MAX;
    let mut prefix = tail;
    for line in tail.split_inclusive('\n').rev() {
        if starts.is_empty() && !line.contains("item_completed") {
            return None;
        }
        let row: Value = serde_json::from_str(line.strip_suffix('\n')?).ok()?;
        let event = &row["payload"];
        let id = event["turn_id"].as_str()?;
        let stamp = record_interval(&row["timestamp"])?;
        let at = stamp.start;
        if row["type"] != "event_msg"
            || id.trim().is_empty()
            || stamp.end - at != 1
            || at > earliest_exit
        {
            return None;
        }
        if matches!(
            event["type"].as_str(),
            Some("task_complete" | "turn_complete")
        ) {
            if starts.is_empty()
                || at >= earliest_completed
                || event.get("last_agent_message") != Some(&Value::Null)
                || (codex_refusal(&event["error"]).is_none() && !codex_routing_failed(event))
                || starts.remove(id).is_some_and(|start| start >= at)
            {
                return None;
            }
            if !starts.is_empty() {
                if !codex_usage_limit(&event["error"]) {
                    return None;
                }
                verify_earlier_codex_refusals(prefix.strip_suffix(line)?, id, at, starts)?;
            }
            return Some(prefix);
        }
        let item = &event["item"];
        let start = event["started_at_ms"].as_u64()?;
        let completed = event["completed_at_ms"].as_u64()?;
        if event["type"] != "item_completed"
            || item["type"] != "CommandExecution"
            || !matches!(item["status"].as_str(), Some("completed" | "failed"))
            || item["source"] != "unified_exec_startup"
            || item["id"].as_str()?.trim().is_empty()
            || item["process_id"].as_str()?.trim().is_empty()
            || start == 0
            || completed < start
            || completed > at
        {
            return None;
        }
        let latest = starts.entry(id.to_owned()).or_default();
        *latest = (*latest).max(start);
        earliest_exit = at;
        earliest_completed = earliest_completed.min(completed);
        prefix = &prefix[..prefix.len() - line.len()];
    }
    None
}

fn scan_codex_failure(rollout_tail: &str, look_past_echoes: bool) -> Option<TurnFailure> {
    let rollout_tail = before_late_codex_exits(rollout_tail).unwrap_or(rollout_tail);
    let mut latest: Option<TurnFailure> = None;
    // An older Codex records the error first and then completes the turn without one.
    let mut bare_completion = false;
    // An error that no completion followed came after whatever is found before it.
    let mut loose_error = false;
    let lines = rollout_tail.strip_suffix('\n')?.rsplit('\n');
    for line in lines.filter(|line| !line.trim().is_empty()) {
        // The first record of a tail can be cut short. Nothing before it is read.
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            break;
        };
        if codex_turn_activity(&row) {
            let item = &row["payload"];
            if look_past_echoes
                && item["turn_id"]
                    .as_str()
                    .is_some_and(|id| !id.trim().is_empty())
                && (matches!(
                    item["type"].as_str(),
                    Some("turn_aborted" | "task_aborted" | "user_message")
                ) || (item["type"] == "message" && item["role"] == "user"))
            {
                continue;
            }
            latest.as_ref()?;
            bare_completion = false;
            continue;
        }
        if row["type"] != "event_msg" {
            continue;
        }
        let event = &row["payload"];
        let error = match event["type"].as_str() {
            Some("task_complete" | "turn_complete") => {
                if latest.is_none() && bare_completion {
                    return None;
                }
                if event["error"].is_null() {
                    let replied = event["last_agent_message"]
                        .as_str()
                        .is_some_and(|reply| !reply.is_empty());
                    if latest.is_none() && replied {
                        return None;
                    }
                    bare_completion = !replied;
                    continue;
                }
                &event["error"]
            }
            Some("error") if bare_completion => event,
            Some("error") if latest.is_none() && !loose_error && codex_refusal(event).is_some() => {
                event
            }
            Some("error") => {
                loose_error = true;
                continue;
            }
            _ => continue,
        };
        bare_completion = false;
        let at_ms = record_ms(&row["timestamp"]);
        let Some(latest) = &mut latest else {
            let (kind, summary) = if let Some(refusal) = codex_refusal(error) {
                if loose_error {
                    return None;
                }
                refusal
            } else if !loose_error && codex_routing_failed(event) {
                (
                    FailureKind::CodexRouting,
                    "Codex workspace routing failed".to_owned(),
                )
            } else if codex_transient(error) {
                (FailureKind::Transient, codex_transient_summary(error))
            } else if !loose_error {
                let message = error["message"]
                    .as_str()
                    .or_else(|| error.as_str())
                    .or_else(|| error["codex_error_info"].as_str())?;
                (FailureKind::Unrecognized, unrecognized(message)?)
            } else {
                return None;
            };
            let cause: &[u8] = match kind {
                FailureKind::AccountHeld => summary.as_bytes(),
                FailureKind::SignInExpired => b"auth",
                FailureKind::CodexRouting => line.as_bytes(),
                _ => &[],
            };
            let failure = TurnFailure {
                id: failure_id("codex", &row["timestamp"], cause, line),
                kind,
                at_ms: at_ms.unwrap_or(0),
                summary,
                recent: 1,
            };
            if !kind.is_transient() {
                return Some(failure);
            }
            latest = Some(failure);
            continue;
        };
        if let Some(at_ms) = at_ms {
            if latest.at_ms.saturating_sub(at_ms) >= WINDOW_MS {
                break;
            }
            if codex_transient(error) || codex_routing_failed(event) {
                latest.recent = latest.recent.saturating_add(1);
            }
        }
    }
    latest
}

/// Some older clients end a refused turn with just the error message.
/// This can corroborate a native usage notice on a failed client's final
/// screen. Never use a message alone for transcript-only detection.
pub fn codex_exit_matches_notice(tail: &str, started_ms: u64) -> bool {
    let (status, _, _, replayed) = crate::codex::turn_context(tail);
    if status.aborted || status.disputed_completion || !tail.ends_with('\n') {
        return false;
    }
    let Some(tail) = crate::codex::decision_records(tail, replayed) else {
        return false;
    };
    let Some(line) = tail
        .strip_suffix('\n')
        .and_then(|text| text.lines().next_back())
    else {
        return false;
    };
    let Ok(row) = serde_json::from_str::<Value>(line) else {
        return false;
    };
    let event = &row["payload"];
    let error = &event["error"];
    row["type"] == "event_msg"
        && record_ms(&row["timestamp"]).is_some_and(|at| at > started_ms)
        && matches!(
            event["type"].as_str(),
            Some("turn_complete" | "task_complete")
        )
        && event["last_agent_message"].is_null()
        && error.as_object().is_some_and(|fields| fields.len() == 1)
        && matches!(
            error["message"].as_str(),
            Some(
                "You've hit your usage limit."
                    | "You’ve hit your usage limit."
                    | "You hit your usage limit."
            )
        )
}

/// May an independently recognized Codex limit still describe the current turn?
/// A writer that reopens can reveal more recent work under a stale screen.
/// A picker can recap a verified completion written after it appeared.
/// Check record order as well as time. The next turn can start in the
/// same millisecond as that completion. This check never infers a limit from text.
pub fn codex_limit_still_current(tail: &str, seen_ms: u64, recap_ms: Option<u64>) -> bool {
    let (status, _, _, replayed) = crate::codex::turn_context(tail);
    if (!tail.is_empty() && !tail.ends_with('\n')) || status.aborted {
        return false;
    }
    // Keep the original evidence for a disputed answer. It may be
    // recapped, but it cannot authorize resuming a request.
    let Some(tail) = crate::codex::decision_records(tail, replayed && !status.disputed_completion)
    else {
        return false;
    };
    let tail = before_late_codex_exits(&tail).unwrap_or(&tail);
    let mut undated_request = false;
    for line in tail.lines().rev().filter(|s| !s.trim().is_empty()) {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            return false;
        };
        let item = &row["payload"];
        match (row["type"].as_str(), item["type"].as_str()) {
            // A disputed answer can still be recapped at a visible limit.
            // A disputed error cannot authorize moving this request.
            (Some("event_msg"), Some("error")) if status.disputed_completion => return false,
            // A newer, unrelated error cannot undo a new turn. Only a
            // structured usage error can confirm the block on that turn.
            (Some("event_msg"), Some("error")) if codex_usage_limit(item) => {
                return !undated_request;
            }
            (Some("event_msg"), Some("task_complete" | "turn_complete")) => {
                if !item["error"].is_null() {
                    if status.disputed_completion || codex_routing_failed(item) {
                        return false;
                    }
                    if codex_usage_limit(&item["error"]) {
                        return !undated_request;
                    }
                    continue;
                }
                if recap_ms.is_some() && record_ms(&row["timestamp"]) == recap_ms {
                    return !undated_request;
                }
                // An older client follows an error with an empty completion.
                if item["last_agent_message"]
                    .as_str()
                    .is_none_or(str::is_empty)
                {
                    continue;
                }
            }
            _ if !codex_turn_activity(&row) => continue,
            _ => {}
        }
        if let Some(at) = record_ms(&row["timestamp"]) {
            return at <= seen_ms;
        }
        // Some clients only log the submitted request, without a time.
        // The request alone cannot prove work resumed. Its position
        // after a recorded refusal can.
        if crate::codex::response_request(&row).is_none() {
            return false;
        }
        undated_request = true;
    }
    true
}

/// A log discovered during admission can contain work that happened after
/// the refusal first appeared. Neither a checkpoint nor the quota message
/// cancels that evidence. An incomplete record cannot establish idleness.
/// The client writes whole seconds, so the last step and the refusal can share
/// one. A client that goes on writes a later step.
#[must_use]
pub fn antigravity_limit_still_current(tail: &str, seen_ms: u64) -> bool {
    if !tail.ends_with('\n') {
        return false;
    }
    for line in tail.lines().rev().filter(|s| !s.trim().is_empty()) {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            return false;
        };
        if agy_checkpoint(&row)
            || agy_cut_off(&row)
            || agy_cause(&row).is_some_and(|(kind, _)| kind == FailureKind::UsageLimit)
        {
            continue;
        }
        return record_interval(&row["created_at"]).is_some_and(|time| time.start <= seen_ms);
    }
    false
}

/// A replacement can reach another limit while writing a recap. Keep the
/// original review only for a dated, exact request followed by commentary
/// alone. This cannot authorize replay of an interrupted task. Unknown rows,
/// tool calls, new turns, questions and even an unphased reply close the path.
#[must_use]
pub fn codex_interrupted_recap(tail: &str, prompt: &str, started_ms: u64) -> bool {
    if !crate::stage::is_recap_prompt(prompt)
        || !codex_turn_failure(tail).is_some_and(|f| !f.kind.is_transient() && f.at_ms > started_ms)
        || crate::codex::turn_status(tail).waiting()
    {
        return false;
    }
    let mut latest = u64::MAX;
    let mut ended = false;
    let mut commentary = false;
    let mut through = tail.len();
    for line in tail.split_inclusive('\n').rev() {
        let prefix = &tail[..through];
        through -= line.len();
        if line.trim().is_empty() {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            return false;
        };
        let Some(at) = record_ms(&row["timestamp"]) else {
            return false;
        };
        if at < started_ms || at > latest {
            return false;
        }
        latest = at;
        let item = &row["payload"];
        match (row["type"].as_str(), item["type"].as_str()) {
            (Some("event_msg"), Some("token_count")) => {}
            (Some("event_msg"), Some("error")) if !commentary && codex_refusal(item).is_some() => {}
            (Some("event_msg"), Some("task_complete" | "turn_complete"))
                if !commentary && !ended && item["last_agent_message"].is_null() =>
            {
                ended = true;
            }
            (Some("event_msg"), Some("agent_message"))
                if item["phase"] == "commentary" && item["message"].is_string() =>
            {
                commentary = true;
            }
            (Some("response_item"), Some("message"))
                if item["role"] == "assistant"
                    && item["phase"] == "commentary"
                    && item["content"].as_array().is_some_and(|parts| {
                        !parts.is_empty()
                            && parts
                                .iter()
                                .all(|p| p["type"] == "output_text" && p["text"].is_string())
                    }) =>
            {
                commentary = true;
            }
            (Some("event_msg"), Some("user_message")) => {
                return commentary
                    && item["message"] == prompt
                    && handoff_progress(
                        vapor_proto::ProviderKind::Codex,
                        prefix,
                        prompt,
                        started_ms,
                    ) == HandoffProgress::PromptOnly;
            }
            (Some("response_item"), Some("message")) if item["role"] == "user" => {
                return commentary
                    && item["content"].as_array().is_some_and(|parts| {
                        parts.len() == 1
                            && parts[0]["type"] == "input_text"
                            && parts[0]["text"] == prompt
                    })
                    && handoff_progress(
                        vapor_proto::ProviderKind::Codex,
                        prefix,
                        prompt,
                        started_ms,
                    ) == HandoffProgress::PromptOnly;
            }
            _ => return false,
        }
    }
    false
}

/// First timestamp of an actual reply in the active writer: its words, or a tool that it
/// calls, because a long turn can work for an hour before it says anything. Exclude copied
/// history, the wrapper's own prompt, and synthetic refusals.
pub fn first_answer_ms(
    provider: vapor_proto::ProviderKind,
    tail: &str,
    since_ms: u64,
) -> Option<u64> {
    use vapor_proto::ProviderKind;
    let words = |value: &Value| value.as_str().is_some_and(|s| !s.trim().is_empty());
    tail.split_terminator('\n').find_map(|line| {
        let row = serde_json::from_str::<Value>(line).ok()?;
        let at = record_ms(match provider {
            ProviderKind::Antigravity => &row["created_at"],
            _ => &row["timestamp"],
        })?;
        if at < since_ms {
            return None;
        }
        let message = &row["message"];
        let item = &row["payload"];
        let answered = match provider {
            ProviderKind::Grok => {
                row["role"] == "assistant" && row["complete"] == true && words(&row["text"])
            }
            ProviderKind::Claude => {
                row["type"] == "assistant"
                    && row["isSidechain"] != true
                    && !claude_failed(&row)
                    && message["model"] != "<synthetic>"
                    && message["content"].as_array().is_some_and(|parts| {
                        parts.iter().any(|p| {
                            p["type"] == "tool_use" || p["type"] == "text" && words(&p["text"])
                        })
                    })
            }
            ProviderKind::Codex => match row["type"].as_str() {
                Some("response_item") => match item["type"].as_str() {
                    Some("message") => {
                        item["role"] == "assistant"
                            && item["content"].as_array().is_some_and(|parts| {
                                parts
                                    .iter()
                                    .any(|p| p["type"] == "output_text" && words(&p["text"]))
                            })
                    }
                    // Only the call. A tool of the turn that was cut off can report later.
                    Some("function_call" | "custom_tool_call" | "web_search_call") => true,
                    _ => false,
                },
                Some("event_msg") => item["type"] == "agent_message" && words(&item["message"]),
                _ => false,
            },
            ProviderKind::Antigravity => {
                row["type"] == "PLANNER_RESPONSE"
                    && matches!(
                        agy_handoff_step(&row),
                        Some(AgyStep::Tool | AgyStep::Answer)
                    )
            }
        };
        answered.then_some(at)
    })
}

/// What a replacement recorded after a handoff. A log header or a
/// working indicator alone cannot establish that the request ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffProgress {
    Unknown,
    PromptOnly,
    Advanced,
}

/// Whether the client put `prompt` into its own queue since `started_ms`. Claude does that with
/// a message that comes while it is busy, and sends it itself later.
#[must_use]
pub fn handoff_queued(row: &Value, prompt: &str, started_ms: u64) -> bool {
    row["type"] == "queue-operation"
        && row["operation"] == "enqueue"
        && row["content"].as_str().map(str::trim) == Some(prompt.trim())
        && record_ms(&row["timestamp"]).is_some_and(|at| at >= started_ms)
}

/// Inspect only the verified client's own transcript. An exact prompt
/// with no reply is eligible for replay only with a separate, fresh refusal.
pub fn handoff_progress(
    provider: vapor_proto::ProviderKind,
    tail: &str,
    prompt: &str,
    started_ms: u64,
) -> HandoffProgress {
    use HandoffProgress::{Advanced, PromptOnly, Unknown};
    use vapor_proto::ProviderKind;
    if !tail.ends_with('\n') {
        return Unknown;
    }
    let rows = match provider {
        ProviderKind::Claude => crate::completed_turn::compact_claude(tail),
        _ => None,
    };
    let tail = rows.as_deref().unwrap_or(tail);
    // Both representations of one request may arrive on opposite sides
    // of real work. Only its first copy can establish prompt-only delivery.
    let mut submitted = false;
    // After a long turn the handoff can be too far back to be in `tail`. The work shows that
    // the client got it, whatever the last row says.
    let mut worked = false;
    let mut last = Unknown;
    for line in tail.lines().filter(|s| !s.trim().is_empty()) {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            last = Unknown;
            continue;
        };
        // Antigravity writes whole seconds. That of the start holds what came right after it.
        let at = record_latest_ms(match provider {
            ProviderKind::Antigravity => &row["created_at"],
            _ => &row["timestamp"],
        });
        if at.is_some_and(|at| at < started_ms) {
            last = Unknown;
            continue;
        }
        let progress = if at.is_some() { Advanced } else { Unknown };
        let request = |text: &str| if text == prompt { PromptOnly } else { progress };
        let item = &row["payload"];
        let observed = match provider {
            ProviderKind::Codex if row["type"] == "response_item" => match item["type"].as_str() {
                Some("message") if item["role"] == "developer" => continue,
                Some("message") if item["role"] == "assistant" => progress,
                Some("message") => crate::codex::response_request(&row)
                    .as_deref()
                    .map_or(Unknown, request),
                _ if codex_response_work(item) => progress,
                _ => Unknown,
            },
            ProviderKind::Codex if row["type"] != "event_msg" => continue,
            ProviderKind::Codex => match item["type"].as_str() {
                Some("user_message") => item["message"].as_str().map_or(Unknown, request),
                // Codex can echo the user message before writing the
                // client's context. Require the original request too.
                Some("item_completed") if item["item"]["type"] == "UserMessage" => {
                    let content = &item["item"]["content"];
                    if content.as_array().is_some_and(|parts| {
                        parts.len() == 1 && parts[0]["type"] == "text" && parts[0]["text"] == prompt
                    }) {
                        continue;
                    }
                    Unknown
                }
                Some("agent_message" | "exec_command_begin" | "exec_command_end") => progress,
                _ if codex_work_item(item) => progress,
                Some("task_complete" | "turn_complete")
                    if item["last_agent_message"]
                        .as_str()
                        .is_none_or(str::is_empty) =>
                {
                    continue;
                }
                Some("error" | "token_count" | "stream_error") => continue,
                _ => Unknown,
            },
            ProviderKind::Claude => match row["type"].as_str() {
                Some("user")
                    if row["message"]["content"].as_array().is_some_and(|content| {
                        content.iter().any(|part| part["type"] == "tool_result")
                    }) =>
                {
                    progress
                }
                // Behind a prompt the client tells the agent about the folder, the date, and
                // its tools. Only a message that waited in the queue is somebody's words.
                Some("attachment") if row["attachment"]["type"] != "queued_command" => continue,
                Some("user" | "attachment") => crate::claude::request_text(&row)
                    .as_deref()
                    .map_or(Unknown, request),
                Some("assistant") if claude_refused(&row) => continue,
                Some("assistant") => progress,
                Some("queue-operation") if row["operation"] == "enqueue" => continue,
                Some("queue-operation") => Unknown,
                _ => continue,
            },
            ProviderKind::Grok => match row["role"].as_str() {
                Some("user") => row["text"].as_str().map_or(Unknown, request),
                Some("assistant") => progress,
                _ => Unknown,
            },
            ProviderKind::Antigravity => match agy_handoff_step(&row) {
                Some(AgyStep::Ignore) => continue,
                Some(AgyStep::Request(text)) => request(text),
                Some(AgyStep::Tool | AgyStep::Answer) => Advanced,
                None => Unknown,
            },
        };
        match observed {
            PromptOnly if submitted => continue,
            PromptOnly => submitted = true,
            Advanced if submitted => return Advanced,
            Advanced => worked = true,
            Unknown => {}
        }
        last = observed;
    }
    if worked && !submitted { Advanced } else { last }
}

/// A fresh handoff needs a saved turn before it can replace the last
/// conversation. Check bounded windows on the same open file.
/// A large history snapshot can put the request past the first window.
pub fn has_saved_turn(provider: vapor_proto::ProviderKind, file: fs::File, id: &str) -> bool {
    use std::io::{BufRead, BufReader};
    use vapor_proto::ProviderKind;
    const WINDOW: u32 = 256 * 1024;
    let mut reader = BufReader::new(file);
    if provider == ProviderKind::Codex {
        let mut line = Vec::new();
        if reader
            .by_ref()
            .take(512 * 1024)
            .read_until(b'\n', &mut line)
            .is_err()
            || !line.ends_with(b"\n")
            || !serde_json::from_slice::<Value>(&line).is_ok_and(|row| {
                crate::conversation::is_primary_codex_record(&row) && row["payload"]["id"] == id
            })
        {
            return false;
        }
    }
    let is_turn = |row: &Value| match provider {
        // Grok requires the root and the database together. See grok::saved_turn.
        ProviderKind::Grok => false,
        ProviderKind::Claude => {
            matches!(row["type"].as_str(), Some("user" | "assistant"))
                && row["sessionId"]
                    .as_str()
                    .is_none_or(|session| session == id)
                && crate::claude::parse_claude_turn(row).is_some()
        }
        ProviderKind::Codex => {
            matches!(row["type"].as_str(), Some("event_msg" | "response_item"))
                && crate::codex::parse_codex_turn(row).is_some()
        }
        ProviderKind::Antigravity => matches!(
            agy_handoff_step(row),
            Some(AgyStep::Request(_) | AgyStep::Answer)
        ),
    };
    let has_turn = |reader: &mut BufReader<fs::File>, cut: bool| {
        let mut rows = reader.take(u64::from(WINDOW));
        if cut && rows.skip_until(b'\n').is_err() {
            return false;
        }
        let mut bytes = Vec::new();
        loop {
            bytes.clear();
            if !matches!(rows.read_until(b'\n', &mut bytes), Ok(n) if n > 0)
                || !bytes.ends_with(b"\n")
            {
                return false;
            }
            if let Ok(row) = serde_json::from_slice::<Value>(&bytes)
                && is_turn(&row)
            {
                return true;
            }
        }
    };
    has_turn(&mut reader, false)
        || (reader
            .get_ref()
            .metadata()
            .is_ok_and(|m| m.len() > u64::from(WINDOW))
            && reader.seek(SeekFrom::End(-i64::from(WINDOW))).is_ok()
            && has_turn(&mut reader, true))
}

enum AgyStep<'a> {
    Ignore,
    Request(&'a str),
    Tool,
    Answer,
}

fn agy_handoff_step(row: &Value) -> Option<AgyStep<'_>> {
    use crate::completed_turn::{agy_has_tool_calls, agy_step_text};
    if agy_checkpoint(row) || agy_cut_off(row) || agy_refusal(row) {
        return Some(AgyStep::Ignore);
    }
    record_ms(&row["created_at"])?;
    if row["status"] != "DONE" || !row["error"].is_null() {
        return None;
    }
    match (row["type"].as_str()?, row["source"].as_str()?) {
        // A handoff is too short to be shortened, so a shortened request is another one.
        ("USER_INPUT", "USER_EXPLICIT" | "USER") => Some(AgyStep::Request(agy_step_text(row)?)),
        ("PLANNER_RESPONSE", "MODEL") if agy_has_tool_calls(row) => Some(AgyStep::Tool),
        ("GENERIC", "MODEL") if agy_step_text(row).is_some() => Some(AgyStep::Tool),
        ("PLANNER_RESPONSE", "MODEL") if agy_step_text(row).is_some() => Some(AgyStep::Answer),
        _ => None,
    }
}

/// What the agent was asked, and what of it is finished. The words of an answer stay with their
/// client, so only its place counts. It is an end when no work followed it, and so is a step
/// that the person stopped. The news of a background job and Vapor's word to go on after a
/// server error are part of the work.
pub(crate) fn agy_asked(steps: &[Value], most: usize) -> HandoffHistory {
    let mut history = HandoffHistory::new(most);
    let mut ended = false;
    for step in steps {
        match agy_handoff_step(step) {
            Some(AgyStep::Request(text)) => {
                if ended && !text.starts_with(CONTINUE_PROMPT) {
                    history.close();
                }
                ended = false;
                let (role, text) = ("user".into(), text.into());
                history.push(PublicTurn { role, text }, false);
            }
            Some(AgyStep::Tool) => {
                ended = false;
                history.ran_tool();
            }
            Some(AgyStep::Answer) => ended = true,
            None if crate::completed_turn::agy_news(step).is_some() => ended = false,
            None if step["status"] == "CANCELED" => ended = true,
            Some(AgyStep::Ignore) | None => {}
        }
    }
    if ended {
        history.close();
    }
    history
}

/// Antigravity says a dropped stream at the start of its error. Its other causes can come
/// anywhere in it.
const AGY_STREAM_INTERRUPTED: &str = "the stream was interrupted.";
const AGY_TRANSIENT_CAUSES: &[(&str, &str)] = &[
    (
        "unavailable (code 503)",
        "Antigravity service unavailable (503)",
    ),
    ("internal (code 500)", "Antigravity internal error (500)"),
    ("deadline exceeded", "Antigravity deadline exceeded"),
    ("connection reset by peer", "Antigravity connection reset"),
    ("stream idle timeout", "Antigravity stream went idle"),
];

/// The service may checkpoint after a turn. A checkpoint says nothing about it.
pub(crate) fn agy_checkpoint(step: &Value) -> bool {
    step["type"] == "CHECKPOINT"
        && step["source"] == "SYSTEM"
        && step["status"] == "DONE"
        && step["error"].is_null()
        && !crate::completed_turn::agy_has_tool_calls(step)
}

/// The model's answer that an error cut off. The error has a step of its own behind it.
fn agy_cut_off(step: &Value) -> bool {
    step["type"] == "PLANNER_RESPONSE" && step["status"] == "ERROR"
}

pub(crate) fn agy_refusal(step: &Value) -> bool {
    agy_cause(step).is_some_and(|(kind, _)| kind != FailureKind::Transient)
}

fn agy_block_code(value: &str) -> bool {
    matches!(
        value,
        "TOS_VIOLATION"
            | "TOS_VIOLATION_CONTACT_SUPPORT"
            | "WORKSPACE_TOS_VIOLATION_CONTACT_SUPPORT"
    )
}

fn agy_appeal(item: &Value) -> Option<&str> {
    ["appeal_url", "appealUrl"]
        .into_iter()
        .find_map(|key| item[key].as_str().filter(|link| agy_appeal_link(link)))
}

/// A billing or verification request can also be a 403 with an action link.
/// Only an explicit account block authorizes a switch.
fn agy_hold(step: &Value) -> Option<String> {
    let error = &step["error"];
    let raw = error.as_str().unwrap_or_default().trim();
    let raw = raw
        .strip_prefix("Service error: ")
        .or_else(|| raw.strip_prefix("Model error: "))
        .unwrap_or(raw);
    let raw = raw
        .strip_prefix("PERMISSION_DENIED (code 403): ")
        .unwrap_or(raw);
    let decoded = if raw.starts_with('{') {
        serde_json::from_str::<Value>(raw).ok()
    } else {
        None
    };
    let body = decoded.as_ref().unwrap_or(error);
    let body = body.get("error").unwrap_or(body);
    let words = body["message"].as_str().unwrap_or(raw);
    let details = body["details"].as_array().into_iter().flatten();
    let blocked = std::iter::once(body).chain(details).find(|item| {
        ["reason", "code"]
            .iter()
            .any(|field| item[*field].as_str().is_some_and(agy_block_code))
    });
    let code = words.split_once(": ").map_or(words, |(code, _)| code);
    if blocked.is_none()
        && !agy_block_code(code)
        && !words
            .strip_prefix(AGY_BLOCKED)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    {
        return None;
    }
    let link = blocked
        .and_then(|detail| agy_appeal(&detail["metadata"]).or_else(|| agy_appeal(detail)))
        .or_else(|| agy_appeal(body))
        .or_else(|| agy_appeal(step))
        .or_else(|| words.split_whitespace().find(|word| agy_appeal_link(word)));
    let Some(link) = link else {
        return Some(AGY_BLOCKED.to_owned());
    };
    let text = if AGY_BLOCKED.len() + 1 + link.len() <= 120 {
        AGY_BLOCKED
    } else {
        AGY_APPEAL
    };
    Some(format!("{text} {link}"))
}

fn agy_error(step: &Value) -> bool {
    step["type"] == "ERROR_MESSAGE" && step["source"] == "SYSTEM" && step["status"] == "DONE"
}

/// What an Antigravity step says went wrong, when it is the service's own finished error.
fn agy_cause(step: &Value) -> Option<(FailureKind, String)> {
    if !agy_error(step) {
        return None;
    }
    // The error field belongs to the provider. Planner, tool and command output and echoed
    // prompts may contain any of the same words and never take part.
    if let Some(notice) = agy_hold(step) {
        return Some((FailureKind::AccountHeld, notice));
    }
    let message = step["error"].as_str()?.to_ascii_lowercase();
    let cause = message
        .strip_prefix("service error: ")
        .or_else(|| message.strip_prefix("model error: "))
        .unwrap_or(&message);
    if matches!(
        cause,
        "authentication expired; please sign in again"
            | "saved credentials are expired or revoked"
            | "stored cli credentials are expired or revoked; run `agy login` to sign in again"
            | "unauthenticated (code 401)"
    ) || cause.starts_with("unauthenticated (code 401): ")
        || cause.starts_with("stored credentials are expired or revoked: ")
    {
        return Some((
            FailureKind::SignInExpired,
            ANTIGRAVITY_SIGN_IN_EXPIRED.to_owned(),
        ));
    }
    if QUOTA_ERROR_PATTERNS.iter().any(|s| message.contains(s)) {
        return Some((
            FailureKind::UsageLimit,
            "Antigravity usage limit reached".to_owned(),
        ));
    }
    if message.starts_with(AGY_STREAM_INTERRUPTED) {
        return Some((
            FailureKind::Transient,
            "Antigravity stream interrupted".to_owned(),
        ));
    }
    AGY_TRANSIENT_CAUSES
        .iter()
        .find(|(words, _)| message.contains(words))
        .map(|(_, summary)| (FailureKind::Transient, (*summary).to_owned()))
}

/// Latest unresolved failure at the end of an Antigravity steps file, if the turn ended on
/// one.
///
/// The failure is the last step, checkpoints aside, when it is the service's own finished
/// error (`type` `ERROR_MESSAGE`, `source` `SYSTEM`, `status` `DONE`) and its `error` names
/// a cause: a dropped stream, an unavailable or failing service, a deadline or an idle
/// stream is [`FailureKind::Transient`], a used-up quota is [`FailureKind::UsageLimit`],
/// expired credentials are [`FailureKind::SignInExpired`], and a provider block is
/// [`FailureKind::AccountHeld`]. Any other error or later step, including an
/// unrecognized one, means nothing is reported.
///
/// `steps_text` is the end of the conversation's `transcript.jsonl`. Its timestamps can have
/// only second resolution, so the step's index is part of the failure's identity.
pub fn antigravity_turn_failure(steps_text: &str) -> Option<TurnFailure> {
    agy_failure(steps_text).filter(|f| f.kind != FailureKind::Unrecognized)
}

fn agy_failure(steps_text: &str) -> Option<TurnFailure> {
    let mut lines = steps_text
        .lines()
        .rev()
        .filter(|line| !line.trim().is_empty());
    let mut failure = loop {
        let line = lines.next()?;
        let step: Value = serde_json::from_str(line).ok()?;
        if !step.is_object() {
            return None;
        }
        if agy_checkpoint(&step) {
            continue;
        }
        let (kind, summary) = if let Some(cause) = agy_cause(&step) {
            cause
        } else if agy_error(&step) && steps_text.ends_with('\n') {
            let error = &step["error"];
            let words = error.as_str().or_else(|| error["message"].as_str())?;
            (FailureKind::Unrecognized, unrecognized(words)?)
        } else {
            return None;
        };
        let index = step["step_index"].as_u64().map(u64::to_be_bytes);
        let index = index.as_ref().map_or(&[][..], |index| &index[..]);
        let identity = match kind {
            FailureKind::SignInExpired => "antigravity-auth",
            FailureKind::AccountHeld => "antigravity-held",
            _ => "antigravity",
        };
        break TurnFailure {
            id: failure_id(identity, &step["created_at"], index, line),
            kind,
            at_ms: record_ms(&step["created_at"]).unwrap_or(0),
            summary,
            recent: 1,
        };
    };
    for line in lines {
        let Ok(step) = serde_json::from_str::<Value>(line) else {
            break;
        };
        let Some(at_ms) = record_ms(&step["created_at"]) else {
            break;
        };
        if at_ms > failure.at_ms || failure.at_ms - at_ms >= WINDOW_MS {
            break;
        }
        if agy_cause(&step).is_some_and(|(kind, _)| kind == failure.kind) {
            failure.recent = failure.recent.saturating_add(1);
        }
    }
    Some(failure)
}

/// Reads at most `max_bytes` from the end of `path`, dropping a leading partial line.
///
/// A tail that begins mid-file starts at the first line that begins inside it, so its first
/// line is always whole. Its last line is returned as written, complete or not: the parsers
/// treat an unfinished one as "not yet". Only a regular file is read, and a link is not
/// followed. Bytes that are not UTF-8 are replaced rather than refused.
pub fn read_tail(path: &Path, max_bytes: usize) -> io::Result<String> {
    read_tail_window(path, max_bytes).map(|(text, _)| text)
}

/// Report whether the read reached the beginning of the same open file.
/// A later metadata query could instead see a shorter replacement.
pub(crate) fn read_tail_window(path: &Path, max_bytes: usize) -> io::Result<(String, bool)> {
    if !fs::symlink_metadata(path)?.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "transcript is not a regular file",
        ));
    }
    let mut file = fs::File::open(path)?;
    let max_bytes = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let start = file.metadata()?.len().saturating_sub(max_bytes);
    let mut bytes = Vec::new();
    if start == 0 {
        file.take(max_bytes).read_to_end(&mut bytes)?;
        return Ok((String::from_utf8_lossy(&bytes).into_owned(), true));
    }
    // One byte earlier, so a tail that begins exactly at a line's start keeps that line.
    file.seek(SeekFrom::Start(start - 1))?;
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    let whole = match bytes.iter().position(|byte| *byte == b'\n') {
        Some(end) => &bytes[end + 1..],
        None => &[],
    };
    Ok((String::from_utf8_lossy(whole).into_owned(), false))
}

/// When a dropped turn is asked again, and when it is left alone.
///
/// The default waits 15 seconds after a conversation's first failure and doubles the wait
/// with each further failure in six hours, up to 30 minutes. A conversation with more than
/// 12 failures in six hours, and a failure older than six hours, is left to the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContinuationPolicy {
    /// How long the first retry waits after the failure.
    pub first_wait_ms: u64,
    /// The longest any retry waits.
    pub longest_wait_ms: u64,
    /// How long a failure counts toward the wait. An older failure is left to the person.
    pub window_ms: u64,
    /// The most failures a window holds before another retry.
    pub most_failures: u32,
}

impl Default for ContinuationPolicy {
    fn default() -> Self {
        Self {
            first_wait_ms: FIRST_WAIT_MS,
            longest_wait_ms: LONGEST_WAIT_MS,
            window_ms: WINDOW_MS,
            most_failures: MOST_FAILURES,
        }
    }
}

/// What to do about a failure now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContinuationDecision {
    /// Too soon. Ask again at this time, epoch milliseconds.
    WaitUntil(u64),
    /// Check the subscription host, then verify the same failure again.
    CheckNetwork,
    /// Type [`CONTINUE_PROMPT`] now.
    Continue,
    /// Do not type anything for this failure. The reason is for logs and UI.
    LeaveToPerson(&'static str),
}

const SIGN_IN_EXPIRED: &str = "the turn stopped because the sign-in expired";
const USAGE_LIMIT: &str = "the turn stopped at a usage limit";
const NO_TIMESTAMP: &str = "the failure has no readable time";
const NOT_THIS_SESSION: &str = "the failure is from before this session started";
const AHEAD_OF_CLOCK: &str = "the failure is stamped ahead of the clock";
const TYPED_SINCE: &str = "somebody typed after the failure";
const ALREADY_CONTINUED: &str = "the failure was already continued once";
const TOO_OLD: &str = "the failure is older than the retry window";
/// The [`ContinuationDecision::LeaveToPerson`] reason given once a conversation has failed
/// more often than the policy retries: the point at which a person should be told.
pub const TOO_MANY: &str = "the conversation failed too many times in the retry window";

impl ContinuationPolicy {
    /// What to do now about `failure`, the latest failure a parser reported.
    ///
    /// - `session_started_at_ms`: when this terminal's client started. A failure recorded at
    ///   or before it came with a resumed or copied conversation and is left alone. Pass 0
    ///   only when the transcript cannot hold another client's records.
    /// - `attempted_at_ms`: when automatic continuations were typed in this session, in any
    ///   order. One typed at or after the failure settles it, so each failure is continued
    ///   at most once. The ones inside the window also count as failures of the
    ///   conversation, in case the transcript text no longer holds them all.
    /// - `last_typed_at_ms`: when the person last typed in this terminal. Typing at or after
    ///   the failure makes it theirs for good.
    /// - `now_ms`: the current time.
    ///
    /// The decision is a pure function of its inputs. A `WaitUntil` or a "too many failures"
    /// answer can change on a later call, as time passes and old failures leave the window.
    pub fn decide(
        &self,
        failure: &TurnFailure,
        session_started_at_ms: u64,
        attempted_at_ms: &[u64],
        last_typed_at_ms: Option<u64>,
        now_ms: u64,
    ) -> ContinuationDecision {
        use ContinuationDecision::{Continue, LeaveToPerson, WaitUntil};
        let at_ms = failure.at_ms;
        match failure.kind {
            FailureKind::Unrecognized => return LeaveToPerson("Unrecognized client error"),
            FailureKind::AccountHeld => {
                return LeaveToPerson("The provider put this account on hold.");
            }
            FailureKind::ConversationRefused => return LeaveToPerson(CODEX_CONVERSATION_REFUSED),
            FailureKind::SignInExpired => return LeaveToPerson(SIGN_IN_EXPIRED),
            FailureKind::UsageLimit => return LeaveToPerson(USAGE_LIMIT),
            FailureKind::Transient | FailureKind::CodexRouting => {}
        }
        if at_ms == 0 {
            return LeaveToPerson(NO_TIMESTAMP);
        }
        if at_ms <= session_started_at_ms {
            return LeaveToPerson(NOT_THIS_SESSION);
        }
        if at_ms > now_ms {
            return LeaveToPerson(AHEAD_OF_CLOCK);
        }
        if last_typed_at_ms.is_some_and(|typed| typed >= at_ms) {
            return LeaveToPerson(TYPED_SINCE);
        }
        if attempted_at_ms.iter().any(|attempt| *attempt >= at_ms) {
            return LeaveToPerson(ALREADY_CONTINUED);
        }
        if now_ms - at_ms >= self.window_ms {
            return LeaveToPerson(TOO_OLD);
        }
        let answered = attempted_at_ms
            .iter()
            .filter(|attempt| now_ms.saturating_sub(**attempt) < self.window_ms)
            .count();
        let answered = u32::try_from(answered).unwrap_or(u32::MAX);
        let recent = failure.recent.max(answered.saturating_add(1));
        if recent > self.most_failures {
            return LeaveToPerson(TOO_MANY);
        }
        let doublings = recent.saturating_sub(1).min(16);
        let wait = self
            .first_wait_ms
            .saturating_mul(1 << doublings)
            .min(self.longest_wait_ms);
        let due = at_ms.saturating_add(wait);
        if now_ms < due {
            WaitUntil(due)
        } else if failure.kind == FailureKind::CodexRouting {
            ContinuationDecision::CheckNetwork
        } else {
            Continue
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod synthetic_limit_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claude_turn_failure_recognizes_synthetic_inline_usage_limits_without_false_positives() {
        let synthetic_weekly = json!({
            "type": "assistant",
            "timestamp": "2026-12-14T15:00:00.000Z",
            "message": {
                "model": "<synthetic>",
                "role": "assistant",
                "content": [{
                    "type": "text",
                    "text": "You've hit your weekly limit \u{b7} resets Dec 18 at 3pm (America/New_York)"
                }]
            }
        });
        let failure = claude_turn_failure(&format!("{synthetic_weekly}\n"))
            .expect("synthetic weekly limit should classify as UsageLimit");
        assert_eq!(failure.kind, FailureKind::UsageLimit);
        assert_eq!(failure.summary, "Claude usage limit reached");
        let mut copied = synthetic_weekly;
        copied["sessionId"] = json!("original");
        let tail = format!("{copied}\n");
        assert!(claude_session_failure(&tail, "fork").is_none());
        assert_eq!(claude_session_failure(&tail, "original"), Some(failure));

        let api_error_without_rate_limit_tag = json!({
            "type": "assistant",
            "isApiErrorMessage": true,
            "error": "unknown",
            "timestamp": "2026-12-14T15:01:00.000Z",
            "message": {
                "model": "<synthetic>",
                "role": "assistant",
                "content": [{
                    "type": "text",
                    "text": "You\u{2019}ve hit your limit \u{b7} /upgrade or /usage-credits to continue"
                }]
            }
        });
        assert_eq!(
            claude_turn_failure(&format!("{api_error_without_rate_limit_tag}\n")).map(|f| f.kind),
            Some(FailureKind::UsageLimit)
        );

        // Normal model output quoting the exact text is conversation, never a limit.
        let normal_reply = json!({
            "type": "assistant",
            "timestamp": "2026-12-14T15:02:00.000Z",
            "message": {
                "model": "claude-opus-4-6",
                "role": "assistant",
                "content": [{
                    "type": "text",
                    "text": "You've hit your weekly limit \u{b7} resets Dec 18 at 3pm (America/New_York)"
                }]
            }
        });
        assert_eq!(claude_turn_failure(&format!("{normal_reply}\n")), None);
    }
}
