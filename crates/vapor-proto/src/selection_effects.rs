// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A local person's single, revision-bound disclosure to one existing model session.
use crate::ProviderKind;
use serde::{Deserialize, Serialize};

/// References only. Retaining a passage or reading a view does not authorize its disclosure.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SelectionSource {
    FieldForumQuote {
        quote_id: String,
        revision: String,
    },
    ReviewedFuelMark {
        grant_id: String,
        mark_id: String,
        revision: String,
    },
}

impl SelectionSource {
    pub fn valid(&self) -> bool {
        use crate::session_views::opaque_id;
        match self {
            Self::FieldForumQuote { quote_id, revision } => {
                request_id(quote_id) && request_id(revision)
            }
            Self::ReviewedFuelMark {
                grant_id,
                mark_id,
                revision,
            } => opaque_id(grant_id, "f-") && opaque_id(mark_id, "m-") && opaque_id(revision, "v-"),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionRecipient {
    #[serde(alias = "session_id")]
    pub task_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrepareSelection {
    pub host_id: String,
    pub project: String,
    pub request_id: String,
    pub source: SelectionSource,
    pub recipient: SelectionRecipient,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionOperation {
    DiscloseToExistingModel,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmSelection {
    pub host_id: String,
    pub request_id: String,
    pub receipt: String,
    pub operation: SelectionOperation,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionKey {
    pub host_id: String,
    pub request_id: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionPhase {
    Prepared,
    Queued,
    OutcomeUnknown,
    Delivered,
    Refused,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionStatus {
    pub request_id: String,
    pub phase: SelectionPhase,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionDestination {
    pub task_id: String,
    pub provider: ProviderKind,
    pub model: Option<String>,
    pub payer: String,
}

/// The person sees the exact line before issuing the separate, expiring consent.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionPreview {
    pub request_id: String,
    pub receipt: String,
    pub expires_at: u64,
    pub destination: SelectionDestination,
    pub line: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionPresence {
    pub session_id: String,
    pub binding: SelectionBinding,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionBinding {
    pub pid: u32,
    pub child_pid: u32,
    pub provider: ProviderKind,
    pub payer: String,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimedSelection {
    pub request_id: String,
    pub binding: SelectionBinding,
    pub passage: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WrapperObservation {
    Submitted,
    Untyped,
    Uncertain,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettleSelection {
    pub request_id: String,
    pub observation: WrapperObservation,
}

pub fn identity_text(text: &str, max_bytes: usize) -> bool {
    !text.trim().is_empty()
        && text.len() <= max_bytes
        && !text
            .chars()
            .any(|c| c.is_control() || is_format_char(c) || matches!(c, '\u{2028}' | '\u{2029}'))
}

impl SelectionPreview {
    pub fn matches(&self, request: &PrepareSelection) -> bool {
        self.request_id == request.request_id
            && crate::session_views::opaque_id(&self.receipt, "p-")
            && self.destination.task_id == request.recipient.task_id
            && identity_text(&self.destination.task_id, 256)
            && identity_text(&self.destination.payer, 256)
            && self
                .destination
                .model
                .as_ref()
                .is_none_or(|s| identity_text(s, 256))
            && self.expires_at > 0
            && self.expires_at < (1u64 << 53)
            && self.line.strip_prefix(PREFIX).is_some_and(|part| {
                !part.is_empty() && inbox_line_with_limit(part, MAX_TYPED - PREFIX.len()) == part
            })
    }
}

pub const FEATURE: &str = "selection-disclosure-v1";
pub const FUEL_FEATURE: &str = "selection-fuel-mark-disclosure-v1";
pub const PREFIX: &str = "Vapor: ";
pub const MAX_TYPED: usize = 500;
pub const INBOX_REF: &str = "selection/";
pub fn request_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Whether `ch` is a Unicode format character (category Cf): invisible, and able to
/// reorder or hide the text around it.
fn is_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

pub fn inbox_line_with_limit(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0;
    let mut gap = false;
    for ch in text.chars() {
        if ch.is_whitespace() || ch.is_control() {
            gap = true;
            continue;
        }
        if ch == '@' || is_format_char(ch) {
            continue;
        }
        if count + usize::from(gap && count > 0) >= max_chars {
            break;
        }
        if gap && count > 0 {
            out.push(' ');
            count += 1;
        }
        gap = false;
        out.push(ch);
        count += 1;
    }
    out
}

/// Sanitizes `text` into one inbox line without truncating. Returns `Ok(line)` when the
/// sanitized line fits within `max_chars` characters, or `Err(actual_chars)` with the
/// full sanitized character count when it exceeds `max_chars`.
pub fn inbox_line_exact(text: &str, max_chars: usize) -> Result<String, usize> {
    let mut out = String::new();
    let mut count = 0;
    let mut gap = false;
    for ch in text.chars() {
        if ch.is_whitespace() || ch.is_control() {
            gap = true;
            continue;
        }
        if ch == '@' || is_format_char(ch) {
            continue;
        }
        if gap && count > 0 {
            if count < max_chars {
                out.push(' ');
            }
            count += 1;
        }
        gap = false;
        if count < max_chars {
            out.push(ch);
        }
        count += 1;
    }
    if count <= max_chars {
        Ok(out)
    } else {
        Err(count)
    }
}
