// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Four-way stream timeout taxonomy with retryability, structured log
//! formatting, and builder-to-builder recovery messages.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Classifies why a model or provider response stream timed out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamTimeoutKind {
    /// Total request execution exceeded the overall deadline budget.
    Deadline,
    /// No initial response part arrived before the first-part budget expired.
    FirstPart,
    /// No bytes or events arrived after output began before the idle budget expired.
    Idle,
    /// The connection stayed open with keepalives only and no content progress.
    Stalled,
}

impl StreamTimeoutKind {
    /// Stable snake_case identifier for logs and serialized payloads.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Deadline => "deadline",
            Self::FirstPart => "first_part",
            Self::Idle => "idle",
            Self::Stalled => "stalled",
        }
    }

    /// Returns `true` when retrying or failing over to another harness is safe.
    ///
    /// Overall [`Self::Deadline`] timeouts are not retryable because the caller's
    /// total time budget is already exhausted.
    #[must_use]
    pub const fn is_retryable(self) -> bool {
        match self {
            Self::Deadline => false,
            Self::FirstPart | Self::Idle | Self::Stalled => true,
        }
    }
}

impl fmt::Display for StreamTimeoutKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Structured timeout error emitted when a response stream violates a time budget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamTimeoutError {
    /// Specific timeout class that tripped.
    pub kind: StreamTimeoutKind,
    /// Configured budget in milliseconds that was exceeded.
    pub budget_ms: u64,
    /// Optional underlying transport or provider detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
}

impl StreamTimeoutError {
    /// Creates a new stream timeout error without an underlying cause.
    #[must_use]
    pub const fn new(kind: StreamTimeoutKind, budget_ms: u64) -> Self {
        Self {
            kind,
            budget_ms,
            cause: None,
        }
    }

    /// Attaches an underlying cause string, ignoring blank values.
    #[must_use]
    pub fn with_cause(mut self, cause: impl Into<String>) -> Self {
        let trimmed = cause.into().trim().to_owned();
        if trimmed.is_empty() {
            self.cause = None;
        } else {
            self.cause = Some(trimmed);
        }
        self
    }

    /// Returns the timeout category.
    #[must_use]
    pub const fn kind(&self) -> StreamTimeoutKind {
        self.kind
    }

    /// Returns the exceeded budget in milliseconds.
    #[must_use]
    pub const fn budget_ms(&self) -> u64 {
        self.budget_ms
    }

    /// Returns the optional underlying cause detail.
    #[must_use]
    pub fn cause(&self) -> Option<&str> {
        self.cause.as_deref()
    }

    /// Returns `true` when the failure is eligible for automatic retry or failover.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        self.kind.is_retryable()
    }

    /// Formats a single-line key=value record suitable for structured logs.
    #[must_use]
    pub fn format_log_line(&self) -> String {
        let base = format!(
            "event=stream_timeout kind={} budget_ms={} retryable={}",
            self.kind.as_str(),
            self.budget_ms,
            self.is_retryable(),
        );
        match self.cause.as_deref() {
            Some(cause) => {
                let escaped = serde_json::to_string(cause).unwrap_or_else(|_| format!("{cause:?}"));
                format!("{base} cause={escaped}")
            }
            None => base,
        }
    }

    /// Returns a concise user-facing recovery message describing the failure and next step.
    #[must_use]
    pub fn recovery_message(&self) -> String {
        match self.kind {
            StreamTimeoutKind::Deadline => format!(
                "Request exceeded the {}ms total deadline. Narrow the prompt scope or raise the request deadline before retrying.",
                self.budget_ms
            ),
            StreamTimeoutKind::FirstPart => format!(
                "Provider sent no initial response within {}ms. Retry the request or switch to another harness.",
                self.budget_ms
            ),
            StreamTimeoutKind::Idle => format!(
                "Response stream went silent for {}ms after output started. Retry the request to resume from the last checkpoint.",
                self.budget_ms
            ),
            StreamTimeoutKind::Stalled => format!(
                "Connection stayed open with keepalives only and no content for {}ms. Retry the request or switch to another harness.",
                self.budget_ms
            ),
        }
    }
}

impl fmt::Display for StreamTimeoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "stream timeout ({}) after {}ms",
            self.kind.as_str(),
            self.budget_ms
        )?;
        if let Some(cause) = self.cause.as_deref() {
            write!(f, ": {cause}")?;
        }
        Ok(())
    }
}

impl std::error::Error for StreamTimeoutError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retryability_matches_four_way_taxonomy() {
        assert!(!StreamTimeoutKind::Deadline.is_retryable());
        assert!(StreamTimeoutKind::FirstPart.is_retryable());
        assert!(StreamTimeoutKind::Idle.is_retryable());
        assert!(StreamTimeoutKind::Stalled.is_retryable());

        assert!(!StreamTimeoutError::new(StreamTimeoutKind::Deadline, 120_000).is_retryable());
        assert!(StreamTimeoutError::new(StreamTimeoutKind::FirstPart, 30_000).is_retryable());
        assert!(StreamTimeoutError::new(StreamTimeoutKind::Idle, 15_000).is_retryable());
        assert!(StreamTimeoutError::new(StreamTimeoutKind::Stalled, 45_000).is_retryable());
    }

    #[test]
    fn display_and_error_formatting_for_all_variants() {
        let cases = [
            (
                StreamTimeoutKind::Deadline,
                120_000,
                None,
                "stream timeout (deadline) after 120000ms",
            ),
            (
                StreamTimeoutKind::FirstPart,
                30_000,
                Some("upstream queue wait"),
                "stream timeout (first_part) after 30000ms: upstream queue wait",
            ),
            (
                StreamTimeoutKind::Idle,
                15_000,
                None,
                "stream timeout (idle) after 15000ms",
            ),
            (
                StreamTimeoutKind::Stalled,
                45_000,
                Some("sse comment heartbeat only"),
                "stream timeout (stalled) after 45000ms: sse comment heartbeat only",
            ),
        ];

        for (kind, budget_ms, cause, expected) in cases {
            let mut err = StreamTimeoutError::new(kind, budget_ms);
            if let Some(detail) = cause {
                err = err.with_cause(detail);
            }
            assert_eq!(err.to_string(), expected);
            assert_eq!(err.kind(), kind);
            assert_eq!(err.budget_ms(), budget_ms);
            assert_eq!(err.cause(), cause);

            // Confirm std::error::Error trait object works cleanly.
            let dyn_err: &dyn std::error::Error = &err;
            assert_eq!(dyn_err.to_string(), expected);
        }
    }

    #[test]
    fn blank_cause_is_normalized_to_none() {
        let err = StreamTimeoutError::new(StreamTimeoutKind::Idle, 10_000).with_cause("   \t\n ");
        assert_eq!(err.cause(), None);
        assert_eq!(err.to_string(), "stream timeout (idle) after 10000ms");
    }

    #[test]
    fn structured_log_line_formats_fields_and_escapes_cause() {
        let plain = StreamTimeoutError::new(StreamTimeoutKind::Deadline, 90_000);
        assert_eq!(
            plain.format_log_line(),
            "event=stream_timeout kind=deadline budget_ms=90000 retryable=false"
        );

        let with_cause = StreamTimeoutError::new(StreamTimeoutKind::Stalled, 45_000)
            .with_cause("proxy \"keep-alive\"\nno delta");
        assert_eq!(
            with_cause.format_log_line(),
            "event=stream_timeout kind=stalled budget_ms=45000 retryable=true cause=\"proxy \\\"keep-alive\\\"\\nno delta\""
        );
    }

    #[test]
    fn recovery_messages_are_concrete_and_follow_style_rules() {
        let variants = [
            (StreamTimeoutKind::Deadline, 120_000, "deadline"),
            (StreamTimeoutKind::FirstPart, 30_000, "initial response"),
            (StreamTimeoutKind::Idle, 15_000, "silent"),
            (StreamTimeoutKind::Stalled, 45_000, "keepalives"),
        ];

        for (kind, budget_ms, keyword) in variants {
            let msg = StreamTimeoutError::new(kind, budget_ms).recovery_message();
            assert!(
                msg.contains(&format!("{budget_ms}ms")),
                "message must include budget: {msg}"
            );
            assert!(
                msg.contains(keyword),
                "message must mention {keyword}: {msg}"
            );
            assert!(!msg.contains('\u{2014}'), "no em dashes allowed: {msg}");
            assert!(!msg.contains('!'), "no exclamation marks allowed: {msg}");
        }
    }

    #[test]
    fn serde_round_trip_preserves_fields() {
        let err = StreamTimeoutError::new(StreamTimeoutKind::FirstPart, 20_000)
            .with_cause("connect stalled");
        let encoded = serde_json::to_string(&err).expect("serialize");
        assert!(encoded.contains("\"first_part\""));
        let decoded: StreamTimeoutError = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, err);
    }
}
