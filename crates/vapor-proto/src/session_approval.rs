// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local, per-session control over the wrapper's automatic answers.

use serde::{Deserialize, Serialize};

pub const CHECKPOINT_FEATURE: &str = "local-session-mission-checkpoint-reminder-v1";
pub const FEATURE: &str = "local-session-vapor-approve-v1";
pub const ENROLL_FEATURE: &str = "local-report-enrollment-v1";

/// The two credentials returned for a local lifecycle report. Checking the
/// wire format never authenticates a request. Only the issuing host can do that.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ReportRole {
    Wrapper,
    Session,
}

impl ReportRole {
    pub const ID_LEN: usize = 16;
    pub const SECRET_LEN: usize = 64;

    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Wrapper => "vapor-wrapper-",
            Self::Session => "vapor-session-",
        }
    }

    pub fn parts(self, value: &str) -> Option<(&str, &str)> {
        let (id, secret) = value.strip_prefix(self.prefix())?.split_once('.')?;
        (id.len() == Self::ID_LEN
            && secret.len() == Self::SECRET_LEN
            && id
                .bytes()
                .chain(secret.bytes())
                .all(|b| b.is_ascii_hexdigit()))
        .then_some((id, secret))
    }
}

/// Recover the roles issued with a lifecycle report without repeating its event.
/// The host also checks the authenticated caller and the connected process.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportEnrollment {
    pub host_id: String,
    pub session_id: String,
    pub report_id: String,
    pub instance: String,
    pub birth: String,
}

/// First reviewer process attempted for this request. Local Health only.
/// A successful spawn says nothing about when the client became responsive.
// spec[impl health.measurement.content]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ReviewerStartup {
    Standby,
    Starting,
    Failed {
        spawn_ms: u64,
    },
    Started {
        spawn_ms: u64,
        first_output_ms: Option<u64>,
    },
}

/// A host-local record and the exact wrapper session currently attached to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subject {
    pub host_id: String,
    pub task_id: String,
    pub created_at_secs: u64,
    pub session_id: String,
}

impl Subject {
    pub fn valid(&self) -> bool {
        [&self.host_id, &self.task_id, &self.session_id]
            .into_iter()
            .all(|id| !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control))
            && self.created_at_secs <= i64::MAX as u64
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    Auto,
    Review,
    Off,
}

/// The wrapper's existing launch restrictions. Turning the master on preserves them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub permissions: PermissionMode,
    pub launch_questions: bool,
    pub transient_retries: bool,
}

/// Only the enrolled wrapper sends this, with the credential reserved for its process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Synchronize {
    pub sequence: u64,
    pub session_id: String,
    pub instance: String,
    pub limits: Limits,
    pub applied_revision: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub subject: Subject,
    pub instance: String,
    pub seen_revision: u32,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub subject: Subject,
    pub instance: String,
    pub revision: u32,
    pub enabled: bool,
    pub applied: bool,
    pub limits: Limits,
}

pub fn valid_instance(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

/// One launch question, without its folders, account, labels, or terminal text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchChoiceKind {
    FolderTrust,
    CopyConversation,
    ConfirmCopy,
}

/// The wrapper reports what it actually observed at the PTY boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchChoicePhase {
    Presented,
    WaitingForPerson,
    InputWritten,
    ClientAdvanced,
    Withdrawn,
    OutcomeUnknown,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchChoiceReceipt {
    pub session_id: String,
    pub instance: String,
    pub ordinal: u32,
    pub kind: LaunchChoiceKind,
    pub phase: LaunchChoicePhase,
}

pub const MAX_LAUNCH_CHOICES: u32 = 4096;

/// A live Mission wrapper may check only the checkpoint owed by its own current pass.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckpointReminder {
    pub run: String,
    pub instance: String,
    pub after_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub witness: Option<String>,
}

pub fn valid_checkpoint_witness(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
