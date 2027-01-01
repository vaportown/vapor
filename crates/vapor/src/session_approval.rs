// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The wrapper's commit boundary for automatic answers. A host acknowledgment is sent
//! only after the write lock has excluded every previously admitted PTY write.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use tokio::sync::watch;

/// Permission prompts have one owner for the lifetime of each client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReviewRoute {
    Terminal,
    Native,
    Person,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Policy {
    pub enabled: bool,
    /// A missing reply disables writes but leaves new menus eligible for review.
    pub known: bool,
    // May change even if the master switch was turned off and on between two frames.
    pub revision: u64,
}

impl Policy {
    pub(crate) fn setting(self) -> Option<bool> {
        self.known.then_some(self.enabled)
    }

    /// Whether the person changed the setting after `earlier`. They can turn it off and on
    /// again between two looks. A service that is away for a moment is no choice of theirs.
    pub(crate) fn changed_by_person(self, earlier: Self) -> bool {
        let twice = self.revision > earlier.revision.saturating_add(1);
        self.known && (!self.enabled || earlier.enabled || twice)
    }
}

#[derive(Clone)]
pub struct SessionApproval {
    policy: Arc<RwLock<Policy>>,
    /// The registration confirmed by a service predating Rex recovery.
    pub(crate) earlier_terminal: Arc<OnceLock<vapor_proto::session_approval::Subject>>,
    pub(crate) audit: Option<crate::launch_choice::Audit>,
    /// The question transport is independent of automatic permission review.
    pub(crate) questions: crate::client::question::Link,
    /// The person's answers to permission menus, from outside the terminal.
    pub(crate) answers: crate::approvals::answers::Answers,
    /// What the session asks through Vapor, in rows below its client.
    pub(crate) below: crate::below::Rows,
    // Hook support belongs to one connection. The person's setting is separate.
    generation: Arc<AtomicU64>,
    hook: watch::Sender<(u64, ReviewRoute)>,
    instance: Option<Arc<str>>,
}

impl SessionApproval {
    /// The previous behavior of a standalone wrapper without a local control channel.
    #[must_use]
    pub fn new(enabled: bool) -> Self {
        Self::with_route(Some(enabled), ReviewRoute::Native, Arc::default())
    }

    pub(crate) fn unavailable(enabled: bool) -> Self {
        Self::with_route(Some(enabled), ReviewRoute::Person, Arc::default())
    }

    fn with_route(enabled: Option<bool>, route: ReviewRoute, generation: Arc<AtomicU64>) -> Self {
        Self {
            policy: Arc::new(RwLock::new(Policy {
                enabled: enabled.unwrap_or(false),
                known: enabled.is_some(),
                revision: 0,
            })),
            earlier_terminal: Arc::default(),
            audit: None,
            questions: Default::default(),
            answers: Default::default(),
            below: Default::default(),
            hook: watch::Sender::new((0, route)),
            generation,
            instance: None,
        }
    }

    pub(crate) fn watched(instance: &str, generation: Arc<AtomicU64>) -> Self {
        Self {
            instance: Some(Arc::from(instance)),
            ..Self::with_route(None, ReviewRoute::Terminal, generation)
        }
    }

    pub(crate) fn hook_offers(&self) -> watch::Receiver<(u64, ReviewRoute)> {
        self.hook.subscribe()
    }

    pub(crate) fn offer_hook(&self, generation: u64, supported: bool) {
        let route = if supported {
            ReviewRoute::Native
        } else {
            ReviewRoute::Terminal
        };
        self.hook.send_replace((generation, route));
    }

    pub(crate) fn hook_route(&self) -> ReviewRoute {
        let &(generation, route) = &*self.hook.borrow();
        if generation == self.generation.load(Ordering::Acquire) {
            route
        } else {
            ReviewRoute::Terminal
        }
    }

    pub(crate) fn instance(&self) -> Option<&str> {
        self.instance.as_deref()
    }

    /// Set by the single ordered host reader. Older results are discarded by that reader.
    /// Setting the same state twice cannot reopen a retired decision.
    pub fn set_enabled(&self, enabled: bool) {
        self.update(Some(enabled));
    }

    pub(crate) fn disconnected(&self) {
        self.update(None);
    }

    fn update(&self, setting: Option<bool>) {
        let mut policy = self
            .policy
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // A disconnect cannot undo a person's Off choice.
        if setting.is_none() && !policy.enabled {
            return;
        }
        if policy.setting() != setting {
            policy.known = setting.is_some();
            policy.enabled = setting.unwrap_or(false);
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
        Command::Read(subject) => serde_json::to_vec(subject),
        Command::Set(change) => serde_json::to_vec(change),
    }
    .map_err(|_| "Invalid Vapor Approve request")?;
    let reply =
        crate::shared::person_session_request(&format!("/v2/session-approval/{operation}"), &body)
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

const INPUT_HELP: &str = "vapor sessions input snapshot|read|send|status|cancel --stdin
Snapshot takes {} for open sessions or {\"session\":\"ID\"} for one conversation
and its available reply options. Only the person can read it, outside a session.
Read takes host_id, task_id, created_at_secs, and session_id. It returns a target,
prompt_revision, idle flag, and steer_turn when you can correct the running turn.
Send takes that target and prompt_revision, a fresh 32-character lowercase hex
request_id, timing (reply, queue, or steer), and one line of text up to 500 bytes.
For steer, include the exact steer_turn from read. A refused correction stays unsent.
Reply requires an idle session. A queue entry expires after one hour.
Status and cancel take the original subject and request_id. If you lose the response,
check status. An unknown outcome may mean the client received the turn.

Steering requires a local Codex app server on macOS or Linux. In /statusline, choose
Model with reasoning and Session ID in that order. Keep the full ID visible below
the working prompt.";

fn checked_input(operation: &str, body: &[u8], reply: &[u8]) -> Result<String, String> {
    use vapor_proto::{selection_effects::request_id, session_approval::Subject, session_input::*};
    let invalid = "The host did not confirm this session request";
    if reply.len() > 4096 {
        return Err(invalid.into());
    }
    let id = match operation {
        "read" => {
            let s: Subject = serde_json::from_slice(body).map_err(|_| invalid)?;
            let offer: Availability = serde_json::from_slice(reply).map_err(|_| invalid)?;
            if offer.target.subject != s
                || !s.valid()
                || !request_id(&offer.target.generation)
                || !request_id(&offer.target.instance)
                || offer
                    .steer_turn
                    .as_deref()
                    .is_some_and(|token| offer.idle || !request_id(token))
            {
                return Err(invalid.into());
            }
            return serde_json::to_string(&offer).map_err(|_| invalid.into());
        }
        "send" => {
            serde_json::from_slice::<SendInput>(body)
                .map_err(|_| invalid)?
                .request_id
        }
        "cancel" | "status" => {
            serde_json::from_slice::<InputKey>(body)
                .map_err(|_| invalid)?
                .request_id
        }
        _ => return Err(invalid.into()),
    };
    let receipt: Receipt = serde_json::from_slice(reply).map_err(|_| invalid)?;
    if !request_id(&id) || id != receipt.request_id {
        return Err(invalid.into());
    }
    serde_json::to_string(&receipt).map_err(|_| invalid.into())
}

pub(crate) async fn input(args: &[String]) -> Result<i32, String> {
    use std::io::Read;
    if args.is_empty() || matches!(args,[flag] if flag=="--help" || flag=="-h") {
        println!("{INPUT_HELP}");
        return Ok(0);
    }
    let operation = match args {
        [op, flag]
            if flag == "--stdin"
                && matches!(
                    op.as_str(),
                    "snapshot" | "read" | "send" | "status" | "cancel"
                ) =>
        {
            op
        }
        _ => return Err(INPUT_HELP.into()),
    };
    let mut body = Vec::new();
    std::io::stdin()
        .lock()
        .take(4097)
        .read_to_end(&mut body)
        .map_err(|_| "Cannot read the session request")?;
    if body.len() > 4096 {
        return Err("The session request exceeds 4096 bytes".into());
    }
    if operation == "snapshot" {
        let reply = crate::shared::person_session_request("/v1/home/sessions", &body).await?;
        let text = std::str::from_utf8(&reply).map_err(|_| "Cannot read the conversation")?;
        println!("{text}");
        return Ok(0);
    }
    let path = format!("/v2/session-input/{operation}");
    let reply = crate::shared::person_session_request(&path, &body).await?;
    println!("{}", checked_input(operation, &body, &reply)?);
    Ok(0)
}

#[cfg(test)]
#[test]
fn session_input_rejects_a_different_session_or_a_stale_receipt() {
    use serde_json::json;
    let subject =
        json!({"host_id":"host","task_id":"task","created_at_secs":1,"session_id":"wrapper"});
    let offer = json!({"target":{"subject":subject,"instance":"a".repeat(32),"generation":"b".repeat(32)},"idle":true,"prompt_revision":9});
    let bytes = |v: &serde_json::Value| serde_json::to_vec(v).unwrap();
    assert!(checked_input("read", &bytes(&subject), &bytes(&offer)).is_ok());
    let mut unbound = offer.clone();
    unbound.as_object_mut().unwrap().remove("prompt_revision");
    assert!(checked_input("read", &bytes(&subject), &bytes(&unbound)).is_err());
    let mut other = subject.clone();
    other["created_at_secs"] = json!(2);
    assert!(checked_input("read", &bytes(&other), &bytes(&offer)).is_err());
    let key = json!({"subject":subject,"request_id":"a".repeat(32)});
    for (id, ok) in [("a", true), ("c", false)] {
        let receipt = json!({"phase":"submitted","request_id":id.repeat(32)});
        assert_eq!(
            checked_input("status", &bytes(&key), &bytes(&receipt)).is_ok(),
            ok
        );
    }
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
    fn a_lost_connection_retires_keys_without_forgetting_an_explicit_off() {
        let gate = SessionApproval::watched("wrapper", Arc::default());
        assert_eq!(gate.current().setting(), None);
        gate.set_enabled(true);
        let enabled = gate.current();
        gate.disconnected();
        assert_eq!(gate.current().setting(), None);
        assert!(gate.if_current(enabled, || ()).is_none());
        gate.set_enabled(true);
        assert!(gate.if_current(enabled, || ()).is_none());
        gate.set_enabled(false);
        gate.disconnected();
        assert_eq!(gate.current().setting(), Some(false));
    }

    #[test]
    fn only_the_persons_own_change_leaves_a_question_to_them() {
        let gate = SessionApproval::new(true);
        let first = gate.current();
        gate.disconnected();
        let away = gate.current();
        assert!(!away.changed_by_person(first));
        gate.set_enabled(true);
        let back = gate.current();
        assert!(!back.changed_by_person(away));

        // Off, seen at once, and off and on again between two looks.
        gate.set_enabled(false);
        let off = gate.current();
        assert!(off.changed_by_person(back));
        gate.set_enabled(true);
        let on = gate.current();
        assert!(on.changed_by_person(back));
        assert!(!on.changed_by_person(off));

        // Off while the service was away.
        gate.disconnected();
        let away = gate.current();
        gate.set_enabled(false);
        assert!(gate.current().changed_by_person(away));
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
