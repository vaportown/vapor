// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Wire types for session monitors managed by `vapord` across harness switches.

use serde::{Deserialize, Serialize};

/// The kind of condition or schedule a session monitor watches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonitorKind {
    Timer,
    GithubRun,
    GithubAttempt,
}

impl MonitorKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Timer => "timer",
            Self::GithubRun => "github_run",
            Self::GithubAttempt => "github_attempt",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "timer" => Some(Self::Timer),
            "github_run" | "github-run" => Some(Self::GithubRun),
            "github_attempt" | "github-attempt" => Some(Self::GithubAttempt),
            _ => None,
        }
    }
}

/// Lifecycle phase of a session monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonitorPhase {
    Active,
    Completed,
    Cancelled,
    Expired,
    SessionClosed,
}

impl MonitorPhase {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
            Self::SessionClosed => "session_closed",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "active" => Some(Self::Active),
            "completed" => Some(Self::Completed),
            "cancelled" => Some(Self::Cancelled),
            "expired" => Some(Self::Expired),
            "session_closed" => Some(Self::SessionClosed),
            _ => None,
        }
    }

    #[must_use]
    pub const fn is_terminal(self) -> bool {
        !matches!(self, Self::Active)
    }
}

/// What a session monitor watches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MonitorTarget {
    Timer,
    GithubRun {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        host: String,
        repo: String,
        run_id: u64,
        url: String,
    },
    /// Older services must reject this request instead of dropping an attempt field.
    GithubAttempt {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        host: String,
        repo: String,
        run_id: u64,
        attempt: u32,
        url: String,
    },
}

impl MonitorTarget {
    #[must_use]
    pub const fn kind(&self) -> MonitorKind {
        match self {
            Self::Timer => MonitorKind::Timer,
            Self::GithubRun { .. } => MonitorKind::GithubRun,
            Self::GithubAttempt { .. } => MonitorKind::GithubAttempt,
        }
    }

    pub const fn attempt(&self) -> Option<u32> {
        match self {
            Self::GithubAttempt { attempt, .. } => Some(*attempt),
            _ => None,
        }
    }

    pub fn github_label(&self) -> Option<String> {
        match self {
            Self::Timer => None,
            Self::GithubRun { repo, run_id, .. } => Some(format!("{repo}#{run_id}")),
            Self::GithubAttempt {
                repo,
                run_id,
                attempt,
                ..
            } => Some(format!("{repo}#{run_id}@{attempt}")),
        }
    }
}

/// Request payload for `POST /v1/monitors`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateMonitorRequest {
    pub target: MonitorTarget,
    /// Wake or poll interval in seconds.
    pub interval_secs: u64,
    /// Maximum check wakes for a timer monitor (`1` for a one-shot timer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_checks: Option<u32>,
    /// Lifetime in seconds before the monitor expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
    /// Short label identifying what is watched.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// Concise instruction delivered to the owning session when the monitor fires.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prompt: String,
    /// Optional caller key scoped to the owning session for idempotent registration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Target wrapper session ID (defaults to caller's session; person may specify any live session).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// Request payload for `POST /v1/monitors/{id}/done`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompleteMonitorRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Persisted record of a session monitor returned by `vapord`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorRecord {
    pub id: String,
    pub session_id: String,
    pub target: MonitorTarget,
    pub phase: MonitorPhase,
    pub label: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub interval_secs: u64,
    pub checks_fired: u32,
    pub max_checks: u32,
    pub created_at_secs: u64,
    pub updated_at_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check_at_secs: Option<u64>,
    pub expires_at_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checked_at_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_conclusion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub consecutive_errors: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Canonical registration fields for an active key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorRegistration {
    pub target: MonitorTarget,
    pub interval_secs: u64,
    pub max_checks: u32,
    pub ttl_secs: u64,
    pub label: String,
    pub prompt: String,
    pub key: Option<String>,
}

impl MonitorRecord {
    /// Compare effective settings without generated IDs, absolute times, or progress.
    #[must_use]
    pub fn registration(&self) -> MonitorRegistration {
        MonitorRegistration {
            target: self.target.clone(),
            interval_secs: self.interval_secs,
            max_checks: self.max_checks,
            ttl_secs: self.expires_at_secs.saturating_sub(self.created_at_secs),
            label: self.label.clone(),
            prompt: self.prompt.clone(),
            key: self.key.clone(),
        }
    }

    #[must_use]
    pub const fn kind(&self) -> MonitorKind {
        self.target.kind()
    }
}
