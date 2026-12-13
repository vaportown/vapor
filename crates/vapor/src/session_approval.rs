// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The wrapper's commit boundary for automatic answers. A host acknowledgment is sent
//! only after the write lock has excluded every previously admitted PTY write.

use std::sync::{Arc, RwLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Policy {
    pub enabled: bool,
    // May change even if the master switch was turned off and on between two frames.
    pub revision: u64,
}

#[derive(Clone)]
pub struct SessionApproval {
    policy: Arc<RwLock<Policy>>,
    pub(crate) audit: Option<crate::launch_choice::Audit>,
    instance: Option<Arc<str>>,
}

impl SessionApproval {
    /// The previous behavior of a standalone wrapper without a local control channel.
    #[must_use]
    pub fn new(enabled: bool) -> Self {
        Self {
            policy: Arc::new(RwLock::new(Policy {
                enabled,
                revision: 0,
            })),
            audit: None,
            instance: None,
        }
    }

    pub(crate) fn watched(instance: &str) -> Self {
        Self {
            instance: Some(Arc::from(instance)),
            ..Self::new(false)
        }
    }

    pub(crate) fn instance(&self) -> Option<&str> {
        self.instance.as_deref()
    }

    /// Set by the single ordered host reader. Older results are discarded by that reader.
    /// Setting the same state twice cannot reopen a retired decision.
    pub fn set_enabled(&self, enabled: bool) {
        let mut policy = self
            .policy
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if policy.enabled != enabled {
            policy.enabled = enabled;
            policy.revision = policy.revision.saturating_add(1);
        }
    }

    pub(crate) fn current(&self) -> Policy {
        *self
            .policy
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Serialize the last permission check with the actual effect. In particular, a
    /// previously selected key cannot be written when the subscriber changes mid-frame.
    pub(crate) fn if_current<T>(&self, observed: Policy, action: impl FnOnce() -> T) -> Option<T> {
        let current = self
            .policy
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (current.enabled && *current == observed).then(action)
    }
}

const HELP: &str = "vapor sessions approve read|set --stdin
Read takes host_id, task_id, created_at_secs and session_id from the selected local session.
Set takes that subject, the returned wrapper instance and seen_revision, and enabled.
The response shows the desired setting and whether the current wrapper has applied it.";

enum Command {
    Read(vapor_proto::session_approval::Subject),
    Set(vapor_proto::session_approval::Change),
}

impl Command {
    fn parse(operation: &str, input: &[u8]) -> Result<Self, String> {
        use vapor_proto::session_approval::{Change, Subject, valid_instance};
        let request = match operation {
            "read" => serde_json::from_slice::<Subject>(input)
                .ok()
                .filter(Subject::valid)
                .map(Self::Read),
            "set" => serde_json::from_slice::<Change>(input)
                .ok()
                .filter(|change| {
                    change.subject.valid()
                        && valid_instance(&change.instance)
                        && change.seen_revision > 0
                })
                .map(Self::Set),
            _ => return Err(HELP.into()),
        };
        request.ok_or_else(|| "Invalid Vapor Approve request".into())
    }

    fn accepts(&self, response: &vapor_proto::session_approval::Status) -> bool {
        if !response.subject.valid()
            || !vapor_proto::session_approval::valid_instance(&response.instance)
            || response.revision == 0
        {
            return false;
        }
        match self {
            Self::Read(subject) => &response.subject == subject,
            Self::Set(change) => {
                response.subject == change.subject
                    && response.instance == change.instance
                    && response.enabled == change.enabled
                    && (response.revision == change.seen_revision
                        || change.seen_revision.checked_add(1) == Some(response.revision))
            }
        }
    }
}

pub(crate) async fn run(args: &[String]) -> Result<i32, String> {
    use std::io::Read;
    if args.is_empty() || matches!(args, [flag] if flag == "--help" || flag == "-h") {
        println!("{HELP}");
        return Ok(0);
    }
    let [operation, stdin] = args else {
        return Err(HELP.into());
    };
    if stdin != "--stdin" {
        return Err(HELP.into());
    }
    let mut input = Vec::new();
    std::io::stdin()
        .lock()
        .take(4097)
        .read_to_end(&mut input)
        .map_err(|_| "Cannot read the selected session")?;
    if input.len() > 4096 {
        return Err("Vapor Approve request exceeds 4096 bytes".into());
    }
    let request = Command::parse(operation, &input)?;
    let body = match &request {
        Command::Read(subject) => serde_json::to_value(subject),
        Command::Set(change) => serde_json::to_value(change),
    }
    .map_err(|_| "Invalid Vapor Approve request")?;
    let reply = crate::sessions_view::person_view_request(
        &format!("/v2/session-approval/{operation}"),
        &body,
    )
    .await?;
    if reply.len() > 4096 {
        return Err("Invalid Vapor Approve response".into());
    }
    let response: vapor_proto::session_approval::Status =
        serde_json::from_slice(&reply).map_err(|_| "Invalid Vapor Approve response")?;
    if !request.accepts(&response) {
        return Err("The host did not confirm this session setting".into());
    }
    println!(
        "{}",
        serde_json::to_string(&response).map_err(|_| "Invalid Vapor Approve response")?
    );
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn person_cli_requires_a_typed_request_and_the_exact_session_current_setting() {
        use vapor_proto::session_approval::{Limits, PermissionMode, Status, Subject};
        let subject = Subject {
            host_id: "desk".into(),
            task_id: "task.3".into(),
            session_id: "wrapper/1".into(),
            created_at_secs: 4,
        };
        let instance = "a".repeat(32);
        let change = serde_json::json!({"subject":subject,"instance":instance,"seen_revision":2,"enabled":false});
        let mut reply = Status {
            subject: subject.clone(),
            instance: instance.clone(),
            revision: 3,
            enabled: false,
            applied: false,
            limits: Limits {
                permissions: PermissionMode::Off,
                launch_questions: true,
                transient_retries: false,
            },
        };
        let request = Command::parse("set", &serde_json::to_vec(&change).unwrap()).unwrap();
        assert!(request.accepts(&reply));
        reply.revision = 4;
        assert!(!request.accepts(&reply));
        reply.revision = 3;
        reply.subject.session_id = "elsewhere".into();
        assert!(!request.accepts(&reply));
        let mut extra = change;
        extra["private_extra"] = true.into();
        assert_eq!(
            Command::parse("set", &serde_json::to_vec(&extra).unwrap())
                .err()
                .as_deref(),
            Some("Invalid Vapor Approve request")
        );
        let duplicate=br#"{"host_id":"desk","host_id":"desk","task_id":"t","created_at_secs":1,"session_id":"s"}"#;
        assert!(Command::parse("read", duplicate).is_err());
    }

    #[test]
    fn off_then_on_retires_an_old_key_even_if_the_frame_never_changed() {
        let gate = SessionApproval::new(true);
        let previous = gate.current();
        gate.set_enabled(false);
        assert_eq!(gate.if_current(previous, || 1), None);
        gate.set_enabled(true);
        assert_eq!(gate.if_current(previous, || 2), None);
        assert_eq!(gate.if_current(gate.current(), || 3), Some(3));
    }
}
