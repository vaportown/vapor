// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{DaemonEndpoint, VaporClient, http_request_async_with_auth, report};
use crate::session_approval::{Policy, ReviewRoute, SessionApproval};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;
use vapor_proto::session_approval::{FEATURE, Limits, Status, Subject, Synchronize};

// One outstanding watch per wrapper. The host coalesces changes while the wrapper applies one.
const RETRY: Duration = Duration::from_secs(1);
const CONNECT: Duration = Duration::from_secs(1);
const RETURN: Duration = Duration::from_secs(14);
// Bound startup on the first local metadata read, never on the long poll.
const HOOK_OFFER_WAIT: Duration = Duration::from_millis(100);

struct Subscription {
    sequence: u64,
    supports_enrollment: bool,
    session: String,
    instance: String,
    limits: Limits,
    task_id: Option<String>,
    host: Option<String>,
    // None until this connection confirms whether it records launch choices.
    launch_events: Option<bool>,
    managed: bool,
    enrolled: bool,
    offered_on: Arc<AtomicU64>,
    subject: Option<Subject>,
    observed: Option<(u32, bool)>,
    applied_revision: Option<u32>,
}

impl VaporClient {
    pub(crate) async fn watch_session_approval(
        &self,
        session: String,
        task_id: Option<String>,
        limits: Limits,
        inbox: Arc<crate::swap::InboxWatch>,
        wants_hook: bool,
        initial: Option<std::sync::mpsc::SyncSender<Policy>>,
    ) -> (SessionApproval, Option<tokio::task::JoinHandle<()>>) {
        let Some(endpoint) = self
            .endpoint
            .clone()
            .filter(|e| e.is_local() && !e.is_tls())
        else {
            return (SessionApproval::unavailable(true), None);
        };
        let mut random = [0u8; 16];
        if vapor_os::secrets::fill_random(&mut random).is_err() {
            return (SessionApproval::unavailable(false), None);
        }
        let instance: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let mut gate = SessionApproval::watched(&instance, self.reports.wrapper_clock());
        let (audit, observations) = crate::launch_choice::Audit::new();
        let offer = audit.offer.clone();
        let offered_on = Arc::new(AtomicU64::new(0));
        gate.audit = Some(audit);
        let runtime = tokio::runtime::Handle::current();
        super::spawn_session_task(
            &runtime,
            record_launch_choices(
                self.clone(),
                endpoint.clone(),
                session.clone(),
                instance.clone(),
                observations,
                offer,
                offered_on.clone(),
            ),
        );
        let sub = Subscription {
            sequence: 0,
            session,
            instance,
            limits,
            task_id,
            host: None,
            launch_events: None,
            managed: false,
            supports_enrollment: false,
            enrolled: false,
            offered_on,
            subject: None,
            observed: None,
            applied_revision: None,
        };
        // Subscribe before spawning so a fast reply cannot be missed.
        let offer = wants_hook.then(|| gate.hook_offers());
        let task = super::spawn_session_task(
            &runtime,
            watch(self.clone(), endpoint, gate.clone(), sub, inbox, initial),
        );
        wait_for_hook_offer(offer).await;
        (gate, Some(task))
    }
}

async fn wait_for_hook_offer(offer: Option<tokio::sync::watch::Receiver<(u64, ReviewRoute)>>) {
    if let Some(mut offer) = offer {
        let _ = tokio::time::timeout(HOOK_OFFER_WAIT, offer.changed()).await;
    }
}

async fn watch(
    client: VaporClient,
    endpoint: DaemonEndpoint,
    gate: SessionApproval,
    mut sub: Subscription,
    inbox: Arc<crate::swap::InboxWatch>,
    mut initial: Option<std::sync::mpsc::SyncSender<Policy>>,
) {
    let mut earlier_host = false;
    loop {
        let generation = client.reports.wrapper_generation();
        if sub.needs_offer(&gate, generation) {
            let meta = client
                .req_async(&endpoint, "GET", "/v2/meta", None)
                .await
                .ok()
                .filter(|r| r.status == 200 && r.body.len() <= 256 * 1024)
                .and_then(|r| serde_json::from_slice::<vapor_events::Meta>(&r.body).ok());
            if generation != client.reports.wrapper_generation() {
                continue;
            }
            earlier_host = meta.as_ref().is_some_and(|m| {
                m.has_feature(FEATURE) && !m.has_feature(vapor_providers::rex_recovery::FEATURE)
            });
            match sub.apply_offer(&gate, meta) {
                Offer::Legacy => {
                    // A positively identified older host cannot offer a live switch.
                    gate.set_enabled(true);
                    return;
                }
                Offer::Retry => {
                    gate.set_enabled(false);
                    sub.applied_revision = None;
                    tokio::time::sleep(RETRY).await;
                    continue;
                }
                Offer::Bound | Offer::Native => {}
            }
        }
        if sub.supports_enrollment
            && let Some(host) = &sub.host
            && client
                .reports
                .recover_roles(&endpoint, &sub.session, host, &sub.instance)
                .await
        {
            // Refresh the capabilities and approval revision for this new pair.
            continue;
        }
        let Some(sequence) = sub.sequence.checked_add(1) else {
            gate.set_enabled(false);
            sub.confirm_audit(&gate, None);
            return;
        };
        sub.sequence = sequence;
        // An attached terminal can already answer a managed poll before
        // the first report. That poll can outlast the continuation window.
        let reply = synchronize(&client, &endpoint, &sub, initial.is_some()).await;
        if initial.is_some() && generation != client.reports.wrapper_generation() {
            continue;
        }
        match reply {
            Some((status, role)) => {
                // An intervening Off→On can have the same final bit. Retire older work before
                // acknowledging the newer revision, including when a connection was lost.
                if sub
                    .observed
                    .is_some_and(|(old, _)| status.revision > old.saturating_add(1))
                {
                    gate.set_enabled(false);
                }
                let current = (generation == client.reports.wrapper_generation()).then_some(role);
                sub.confirm_audit(&gate, current);
                // Only the first confirmed wrapper binding can attest to a
                // terminal registration on a host predating Rex recovery.
                if sub.first_terminal(current, &status.subject) && earlier_host {
                    let _ = gate.earlier_terminal.set(status.subject.clone());
                }
                gate.set_enabled(status.enabled);
                sub.subject = Some(status.subject);
                sub.observed = Some((status.revision, status.enabled));
                sub.applied_revision = Some(status.revision);
                // The host also ends its long poll when a person sends a turn.
                // This is a hint only. The enrolled wrapper must claim it separately.
                if role == Role::Wrapper && generation == client.reports.wrapper_generation() {
                    if let Some(ready) = initial.take() {
                        let _ = ready.try_send(gate.current());
                    }
                    inbox.host_hint();
                }
            }
            None => {
                gate.set_enabled(false);
                sub.confirm_audit(&gate, None);
                sub.applied_revision = None;
                // spec[impl approval-request.policy.scoped]
                // Registration can precede enrollment. Keep answers off while
                // this wrapper waits for its own session setting.
                client.reports.wait_for_wrapper(generation, RETRY).await;
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Wrapper,
    Managed,
}

async fn synchronize(
    client: &VaporClient,
    endpoint: &DaemonEndpoint,
    sub: &Subscription,
    require_wrapper: bool,
) -> Option<(Status, Role)> {
    // Prefer the credential reserved for this wrapper, including for custom local sockets.
    // Only the fixed managed origin can use its own person's credential after a daemon
    // restart. A remote, forwarded or caller-selected origin never receives that fallback.
    let token = client.reports.session_approval_token(&sub.session).await;
    let fallback = || {
        if require_wrapper || endpoint != &DaemonEndpoint::parse(super::DEFAULT_DAEMON_URL).ok()? {
            return None;
        }
        let home = super::local_person_home("Session approval").ok()?;
        report::read_token(&report::local_token_path(&home))
    };
    let req = Synchronize {
        sequence: sub.sequence,
        session_id: sub.session.clone(),
        instance: sub.instance.clone(),
        limits: sub.limits,
        applied_revision: sub.applied_revision,
    };
    let body = serde_json::to_vec(&req).ok()?;
    async fn send(ep: &DaemonEndpoint, body: &[u8], token: &str) -> Option<super::HttpResponse> {
        http_request_async_with_auth(
            ep,
            "POST",
            "/v2/session-approval/sync",
            Some(body),
            Some(token),
            CONNECT,
            RETURN,
        )
        .await
        .ok()
    }
    let (response, role) = if let Some(token) = token {
        let first = send(endpoint, &body, &token).await?;
        if first.status == 401 {
            if sub.supports_enrollment {
                client.reports.refused_wrapper(&sub.session, &token).await;
                return None;
            }
            (send(endpoint, &body, &fallback()?).await?, Role::Managed)
        } else {
            (first, Role::Wrapper)
        }
    } else {
        (send(endpoint, &body, &fallback()?).await?, Role::Managed)
    };
    if response.status != 200 || response.body.len() > 4096 {
        return None;
    }
    let status: Status = serde_json::from_slice(&response.body).ok()?;
    sub.accepts(&status, client.reports.wrapper_generation())
        .then_some((status, role))
}

#[derive(Debug, PartialEq, Eq)]
enum Offer {
    Legacy,
    Retry,
    Bound,
    Native,
}

impl VaporClient {
    /// Only the enrolled local wrapper may claim its pass's single checkpoint reminder.
    pub(crate) async fn checkpoint_reminder(
        &self,
        request: vapor_proto::session_approval::CheckpointReminder,
    ) -> super::super::checkpoint_reminder::Verdict {
        use super::super::checkpoint_reminder::Verdict;
        use vapor_proto::session_approval::CHECKPOINT_FEATURE;
        let Some(endpoint) = self
            .endpoint
            .as_ref()
            .filter(|e| e.is_local() && !e.is_tls())
        else {
            return Verdict::Stop;
        };
        let meta = self
            .req_async(endpoint, "GET", "/v2/meta", None)
            .await
            .ok()
            .filter(|r| r.status == 200 && r.body.len() <= 256 * 1024)
            .and_then(|r| serde_json::from_slice::<vapor_events::Meta>(&r.body).ok());
        if !meta.is_some_and(|meta| {
            meta.features
                .iter()
                .any(|feature| feature.name == CHECKPOINT_FEATURE)
        }) {
            return Verdict::Stop;
        }
        let Some(token) = self.reports.session_approval_token(&request.run).await else {
            return Verdict::Stop;
        };
        let Ok(body) = serde_json::to_vec(&request) else {
            return Verdict::Stop;
        };
        let response = http_request_async_with_auth(
            endpoint,
            "POST",
            "/v2/session-approval/mission-checkpoint",
            Some(&body),
            Some(&token),
            CONNECT,
            RETURN,
        )
        .await;
        match response {
            Ok(r) if r.status == 200 && request.witness.is_none() => {
                match String::from_utf8(r.body) {
                    Ok(stamp)
                        if vapor_proto::session_approval::valid_checkpoint_witness(&stamp) =>
                    {
                        Verdict::Ready(stamp)
                    }
                    _ => Verdict::Stop,
                }
            }
            Ok(r) if r.status == 201 && r.body.is_empty() => Verdict::Admitted,
            Ok(r) if r.status == 204 && r.body.is_empty() => Verdict::NotReady,
            _ => Verdict::Stop,
        }
    }
}

impl Subscription {
    fn first_terminal(&mut self, role: Option<Role>, subject: &Subject) -> bool {
        // A managed or stale reply can pin the subject before enrollment.
        // Require a current wrapper and an offer from the same connection.
        if role != Some(Role::Wrapper) || self.launch_events.is_none() || self.enrolled {
            return false;
        }
        self.enrolled = true;
        self.task_id.is_none()
            && self.host.as_ref() == Some(&subject.host_id)
            && self.subject.as_ref().is_none_or(|prior| prior == subject)
            && subject.session_id == self.session
            && subject
                .task_id
                .strip_prefix("session-")
                .is_some_and(vapor_proto::dispatch::usable_launch_id)
    }

    fn needs_offer(&mut self, gate: &SessionApproval, generation: u64) -> bool {
        if self.offered_on.load(Ordering::Acquire) != generation {
            self.confirm_audit(gate, None);
            self.offered_on.store(generation, Ordering::Release);
        }
        !self.managed && self.launch_events.is_none()
    }

    fn apply_offer(&mut self, gate: &SessionApproval, meta: Option<vapor_events::Meta>) -> Offer {
        let offer = self.offer(meta);
        gate.offer_hook(
            self.offered_on.load(Ordering::Acquire),
            offer == Offer::Native,
        );
        offer
    }

    fn offer(&mut self, meta: Option<vapor_events::Meta>) -> Offer {
        let Some(meta) = meta.filter(|m| !m.host.is_empty() && m.host.len() <= 256) else {
            return Offer::Retry;
        };
        // Only the first connection can select legacy behavior. Losing the
        // feature or seeing a different host cannot release a prior Off choice.
        if self.host.as_ref().is_some_and(|host| host != &meta.host) {
            return Offer::Retry;
        }
        let Some(approval) = meta.features.iter().find(|f| f.name == FEATURE) else {
            return if self.host.is_none() {
                Offer::Legacy
            } else {
                Offer::Retry
            };
        };
        // spec[impl naming.compat.features]
        self.launch_events = Some(
            approval
                .levels
                .iter()
                .any(|level| level == vapor_events::registry::LAUNCH_CHOICE_LEVEL)
                && meta
                    .event_types
                    .iter()
                    .any(|t| t.name == "approval.launch.observed" && t.emitted),
        );
        self.supports_enrollment = meta
            .features
            .iter()
            .any(|entry| entry.name == vapor_proto::session_approval::ENROLL_FEATURE);
        self.host.get_or_insert(meta.host);
        if approval
            .levels
            .iter()
            .any(|level| level == vapor_events::registry::NATIVE_HOOK_LEVEL)
        {
            Offer::Native
        } else {
            Offer::Bound
        }
    }

    fn confirm_audit(&mut self, gate: &SessionApproval, role: Option<Role>) {
        // The managed fallback can recover the switch after a restart. Only
        // a wrapper can record observations, after reading the new host offer.
        // Keep a stable managed fallback from probing metadata on every poll.
        self.managed = role == Some(Role::Managed);
        if role != Some(Role::Wrapper) {
            self.launch_events = None;
            // Before the first report, the local host can advertise hooks but
            // have no session to synchronize yet. Keep that launch offer.
            if self.observed.is_some() || self.managed {
                gate.offer_hook(self.offered_on.load(Ordering::Acquire), false);
            }
        }
        if let Some(audit) = &gate.audit {
            audit.confirm((self.launch_events == Some(true)).then_some(self.sequence));
        }
    }

    /// Reconnecting withdraws the applied acknowledgment without forgetting a newer choice.
    fn accepts(&self, status: &Status, generation: u64) -> bool {
        self.offered_on.load(Ordering::Acquire) == generation
            && status.subject.valid()
            && status.instance == self.instance
            && status.limits == self.limits
            && status.subject.session_id == self.session
            && Some(&status.subject.host_id) == self.host.as_ref()
            && self
                .task_id
                .as_ref()
                .is_none_or(|t| *t == status.subject.task_id)
            && self.subject.as_ref().is_none_or(|s| *s == status.subject)
            && status.revision > 0
            && self.observed.is_none_or(|(r, on)| {
                status.revision > r || (status.revision == r && status.enabled == on)
            })
    }
}

/// The ordered, bounded receipt queue has no PTY callback. Delivery failure can
/// leave a presented choice without its outcome. It can never cause a key retry.
async fn record_launch_choices(
    client: VaporClient,
    endpoint: DaemonEndpoint,
    session_id: String,
    instance: String,
    mut observations: tokio::sync::mpsc::Receiver<crate::launch_choice::Observation>,
    offer: Arc<AtomicU64>,
    offered_on: Arc<AtomicU64>,
) {
    use vapor_proto::session_approval::LaunchChoiceReceipt;
    while let Some(observed) = observations.recv().await {
        let req = LaunchChoiceReceipt {
            session_id: session_id.clone(),
            instance: instance.clone(),
            ordinal: observed.ordinal,
            kind: observed.kind,
            phase: observed.phase,
        };
        let Ok(body) = serde_json::to_vec(&req) else {
            continue;
        };
        let generation = offered_on.load(Ordering::Acquire);
        for attempt in 0..3 {
            let Some(token) = client.reports.session_approval_token(&session_id).await else {
                break;
            };
            if !observed.current(&offer) || generation != client.reports.wrapper_generation() {
                break;
            }
            let reply = http_request_async_with_auth(
                &endpoint,
                "POST",
                "/v2/session-approval/launch-choice",
                Some(&body),
                Some(&token),
                CONNECT,
                Duration::from_secs(2),
            )
            .await;
            if reply.is_ok_and(|r| r.status < 500) {
                break;
            }
            if attempt < 2 {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::session_approval::PermissionMode;

    #[test]
    fn reconnect_with_a_cleared_ack_cannot_reenable_an_older_or_different_session() {
        let subject = Subject {
            host_id: "local".into(),
            task_id: "task:1".into(),
            session_id: "wrapper-1".into(),
            created_at_secs: 5,
        };
        let limits = Limits {
            permissions: PermissionMode::Review,
            launch_questions: false,
            transient_retries: true,
        };
        let sub = Subscription {
            sequence: 0,
            session: subject.session_id.clone(),
            instance: "1".repeat(32),
            limits,
            task_id: Some(subject.task_id.clone()),
            host: Some(subject.host_id.clone()),
            launch_events: None,
            managed: false,
            supports_enrollment: false,
            enrolled: false,
            offered_on: Arc::default(),
            subject: Some(subject.clone()),
            observed: Some((5, false)),
            applied_revision: None,
        };
        let mut status = Status {
            subject,
            instance: sub.instance.clone(),
            revision: 4,
            applied: true,
            enabled: true,
            limits,
        };
        assert!(!sub.accepts(&status, 0));
        status.revision = 5;
        assert!(!sub.accepts(&status, 0));
        status.enabled = false;
        assert!(sub.accepts(&status, 0));
        status.revision = 6;
        status.enabled = true;
        assert!(sub.accepts(&status, 0));
        // A successful poll under the old pair cannot enable answers
        // after the wrapper has switched credentials.
        assert!(!sub.accepts(&status, 1));
        sub.offered_on.store(1, Ordering::Release);
        assert!(sub.accepts(&status, 1));
        status.subject.created_at_secs += 1;
        assert!(!sub.accepts(&status, 1));
    }

    fn metadata(host: &str, emitted: bool) -> Option<vapor_events::Meta> {
        Some(
            serde_json::from_value(serde_json::json!({
                "host":host, "features":[{"name":FEATURE, "levels":["launch-choice-v1"]}],
                "event_types":[{"name":"approval.launch.observed","family":"approval",
                    "class":"fact","guarantee":"observed","emitted":emitted}]
            }))
            .unwrap(),
        )
    }

    fn subscription() -> Subscription {
        Subscription {
            sequence: 1,
            session: "wrapper".into(),
            instance: "b".repeat(32),
            limits: Limits {
                permissions: PermissionMode::Review,
                launch_questions: true,
                transient_retries: false,
            },
            task_id: None,
            host: None,
            launch_events: None,
            managed: false,
            supports_enrollment: false,
            enrolled: false,
            offered_on: Arc::default(),
            subject: None,
            observed: None,
            applied_revision: None,
        }
    }

    // spec[verify naming.compat.features]
    #[tokio::test(start_paused = true)]
    async fn hook_capability_requires_a_local_subscription_in_the_cli() {
        for url in ["https://127.0.0.1:7845", "https://remote.invalid"] {
            let mut client = VaporClient::new(url, None).unwrap();
            for connected in [true, false] {
                if !connected {
                    client.endpoint = None;
                }
                let (gate, task) = client
                    .watch_session_approval(
                        "wrapper".into(),
                        None,
                        subscription().limits,
                        Arc::default(),
                        true,
                        None,
                    )
                    .await;
                assert!(task.is_none());
                assert!(gate.current().enabled, "keep unrelated launch choices");
                assert_eq!(gate.hook_route(), ReviewRoute::Person);
            }
        }
    }

    #[test]
    fn a_managed_or_stale_reply_cannot_spend_the_first_wrapper_enrollment() {
        for early in [Some(Role::Managed), None] {
            let gate = SessionApproval::new(false);
            let mut sub = subscription();
            assert!(sub.needs_offer(&gate, 1));
            assert_eq!(sub.offer(metadata("local", true)), Offer::Bound);
            let status = Status {
                subject: Subject {
                    host_id: "local".into(),
                    task_id: "session-original".into(),
                    session_id: sub.session.clone(),
                    created_at_secs: 10,
                },
                instance: sub.instance.clone(),
                revision: 1,
                applied: false,
                enabled: true,
                limits: sub.limits,
            };
            assert!(sub.accepts(&status, 1));
            sub.confirm_audit(&gate, early);
            assert!(!sub.first_terminal(early, &status.subject));
            sub.subject = Some(status.subject.clone());
            sub.observed = Some((1, true));
            assert!(sub.needs_offer(&gate, 2));
            assert_eq!(sub.offer(metadata("local", true)), Offer::Bound);
            assert!(sub.accepts(&status, 2));
            sub.confirm_audit(&gate, Some(Role::Wrapper));
            assert!(sub.first_terminal(Some(Role::Wrapper), &status.subject));
            assert!(!sub.first_terminal(Some(Role::Wrapper), &status.subject));
        }
    }

    #[test]
    fn only_a_first_enrolled_terminal_can_outlive_an_older_service() {
        let offered = || {
            let mut sub = subscription();
            assert_eq!(sub.offer(metadata("here", true)), Offer::Bound);
            sub
        };
        let mut sub = offered();
        let mut subject = Subject {
            host_id: "here".into(),
            task_id: "session-wrapper".into(),
            session_id: sub.session.clone(),
            created_at_secs: 10,
        };
        let wrapper = Some(Role::Wrapper);
        assert!(!subscription().first_terminal(wrapper, &subject));
        assert!(!sub.first_terminal(None, &subject));
        assert!(!sub.first_terminal(Some(Role::Managed), &subject));
        assert!(sub.first_terminal(wrapper, &subject));
        assert!(!sub.first_terminal(wrapper, &subject));
        let mut sub = offered();
        sub.task_id = Some(subject.task_id.clone());
        assert!(!sub.first_terminal(wrapper, &subject));
        let mut sub = offered();
        sub.subject = Some(subject.clone());
        subject.task_id = "session-other".into();
        assert!(!sub.first_terminal(wrapper, &subject));
        assert!(offered().first_terminal(wrapper, &subject));
        subject.task_id = "dispatch-other".into();
        assert!(!offered().first_terminal(wrapper, &subject));
        subject.task_id = "session-wrapper".into();
        subject.host_id = "other".into();
        assert!(!offered().first_terminal(wrapper, &subject));
        subject.host_id = "here".into();
        subject.session_id = "other".into();
        assert!(!offered().first_terminal(wrapper, &subject));
    }

    fn native_offer() -> Option<vapor_events::Meta> {
        let mut meta = metadata("local", true).unwrap();
        meta.features[0].levels.push("native-hook-v1".into());
        Some(meta)
    }

    // spec[verify naming.compat.features]
    #[test]
    fn hook_capability_expires_before_the_next_wrapper_offer() {
        let generation = Arc::new(AtomicU64::new(1));
        let gate = SessionApproval::watched("wrapper", generation.clone());
        let mut sub = subscription();
        assert!(sub.needs_offer(&gate, 1));
        assert_eq!(sub.apply_offer(&gate, native_offer()), Offer::Native);
        sub.confirm_audit(&gate, None);
        assert_eq!(
            gate.hook_route(),
            ReviewRoute::Native,
            "the first report can follow launch"
        );
        assert!(sub.needs_offer(&gate, 1));
        assert_eq!(sub.apply_offer(&gate, native_offer()), Offer::Native);
        sub.confirm_audit(&gate, Some(Role::Wrapper));
        sub.observed = Some((1, true));
        assert_eq!(gate.hook_route(), ReviewRoute::Native);
        generation.store(2, Ordering::Release);
        assert_eq!(
            gate.hook_route(),
            ReviewRoute::Terminal,
            "an old poll is still pending"
        );
        assert_eq!(sub.apply_offer(&gate, native_offer()), Offer::Native);
        assert_eq!(
            gate.hook_route(),
            ReviewRoute::Terminal,
            "a late offer belongs to generation one"
        );
        assert!(sub.needs_offer(&gate, 2));
        assert_eq!(gate.hook_route(), ReviewRoute::Terminal);
    }

    // spec[verify naming.compat.features]
    #[test]
    fn hook_capability_expires_on_lost_enrollment_and_recovers_with_a_new_offer() {
        for role in [Some(Role::Managed), None] {
            let generation = Arc::new(AtomicU64::new(1));
            let gate = SessionApproval::watched("wrapper", generation.clone());
            let mut sub = subscription();
            assert!(sub.needs_offer(&gate, 1));
            assert_eq!(sub.apply_offer(&gate, native_offer()), Offer::Native);
            sub.confirm_audit(&gate, Some(Role::Wrapper));
            sub.observed = Some((1, true));
            assert_eq!(gate.hook_route(), ReviewRoute::Native);
            sub.confirm_audit(&gate, role);
            assert_eq!(gate.hook_route(), ReviewRoute::Terminal);
            assert_eq!(sub.needs_offer(&gate, 1), role.is_none());
            generation.store(2, Ordering::Release);
            assert!(sub.needs_offer(&gate, 2));
            assert_eq!(
                sub.apply_offer(&gate, metadata("local", true)),
                Offer::Bound
            );
            assert_eq!(gate.hook_route(), ReviewRoute::Terminal);
            generation.store(3, Ordering::Release);
            assert!(sub.needs_offer(&gate, 3));
            assert_eq!(sub.apply_offer(&gate, native_offer()), Offer::Native);
            assert_eq!(gate.hook_route(), ReviewRoute::Native);
        }
    }

    // spec[verify naming.compat.features]
    #[tokio::test(start_paused = true)]
    async fn hook_capability_is_local_to_the_approval_feature_and_independent_of_the_switch() {
        let gate = SessionApproval::watched("wrapper", Arc::default());
        let mut sub = subscription();
        let offer = |host: &str, levels: &[&str]| {
            let mut meta = metadata(host, false).unwrap();
            meta.features[0].levels = levels.iter().copied().map(str::to_owned).collect();
            meta.features.push(vapor_events::Feature {
                name: "other".into(),
                levels: vec!["native-hook-v1".into()],
            });
            Some(meta)
        };
        let first = gate.hook_offers();
        let start = tokio::time::Instant::now();
        assert_eq!(
            sub.apply_offer(&gate, offer("local", &["launch-choice-v1"])),
            Offer::Bound
        );
        wait_for_hook_offer(Some(first)).await;
        assert!(start.elapsed().is_zero());
        assert_eq!(gate.hook_route(), ReviewRoute::Terminal);
        let native = ["other", "native-hook-v1"];
        assert_eq!(
            sub.apply_offer(&gate, offer("local", &native)),
            Offer::Native
        );
        assert_eq!(gate.hook_route(), ReviewRoute::Native);
        assert_eq!(sub.launch_events, Some(false));
        assert!(!gate.current().enabled);
        for bad in [None, offer("elsewhere", &native), offer("", &native)] {
            assert_eq!(sub.apply_offer(&gate, bad), Offer::Retry);
            assert_eq!(gate.hook_route(), ReviewRoute::Terminal);
        }
        assert_eq!(
            sub.apply_offer(&gate, offer("local", &native)),
            Offer::Native
        );
        assert_eq!(
            sub.apply_offer(&gate, offer("local", &["native-hook-v2"])),
            Offer::Bound
        );
        assert_eq!(gate.hook_route(), ReviewRoute::Terminal);
        assert!(!gate.current().enabled);
    }

    #[tokio::test(start_paused = true)]
    async fn a_missing_hook_capability_reply_cannot_block_startup_or_enable_answers() {
        let gate = SessionApproval::watched("wrapper", Arc::default());
        let start = tokio::time::Instant::now();
        wait_for_hook_offer(None).await;
        assert!(start.elapsed().is_zero());
        wait_for_hook_offer(Some(gate.hook_offers())).await;
        assert!(start.elapsed() >= HOOK_OFFER_WAIT);
        assert!(start.elapsed() <= Duration::from_millis(101));
        assert_eq!(gate.hook_route(), ReviewRoute::Terminal);
        assert!(!gate.current().enabled);
    }

    // spec[verify naming.compat.features]
    #[test]
    fn the_event_registry_alone_cannot_enable_launch_receipts_on_reconnect() {
        let (audit, _rx) = crate::launch_choice::Audit::new();
        let mut gate = SessionApproval::new(false);
        gate.audit = Some(audit.clone());
        let mut sub = subscription();
        sub.observed = Some((2, false));
        for (levels, emitted, ready) in [
            (vec!["launch-choice-v1"], Some(true), true),
            (vec![], Some(true), false),
            (vec!["unknown"], Some(true), false),
            (vec!["launch-choice-v1"], None, false),
            (vec!["launch-choice-v1"], Some(false), false),
            (vec!["unknown", "launch-choice-v1"], Some(true), true),
        ] {
            sub.confirm_audit(&gate, None);
            assert!(sub.needs_offer(&gate, 1));
            let mut offer = metadata("local", emitted.unwrap_or(false)).unwrap();
            offer.features[0].levels = levels.into_iter().map(str::to_owned).collect();
            // A level on a different feature does not grant the route.
            offer.features.push(vapor_events::Feature {
                name: "other".into(),
                levels: vec!["launch-choice-v1".into()],
            });
            if emitted.is_none() {
                offer.event_types.clear();
            }
            assert_eq!(sub.offer(Some(offer)), Offer::Bound);
            sub.sequence += 1;
            sub.confirm_audit(&gate, Some(Role::Wrapper));
            assert_eq!(audit.offer.load(Ordering::Acquire) != 0, ready);
            assert!(!gate.current().enabled);
            assert_eq!(sub.observed, Some((2, false)));
        }
    }

    #[test]
    fn a_reconnect_renegotiates_observations_without_replacing_the_host_or_its_choice() {
        for first in [true, false] {
            let (audit, _rx) = crate::launch_choice::Audit::new();
            let mut gate = SessionApproval::new(false);
            gate.audit = Some(audit.clone());
            let ready = || audit.offer.load(Ordering::Acquire) != 0;
            let mut sub = subscription();
            let legacy =
                || Some(serde_json::from_str(r#"{"host":"local","features":[]}"#).unwrap());
            assert_eq!(sub.offer(legacy()), Offer::Legacy);
            assert!(sub.needs_offer(&gate, 1));
            assert_eq!(sub.offer(metadata("local", first)), Offer::Bound);
            sub.observed = Some((2, false));
            sub.confirm_audit(&gate, Some(Role::Wrapper));
            assert_eq!(ready(), first);
            assert!(!sub.needs_offer(&gate, 1));

            // A managed fallback can keep receiving policy without publishing observations.
            for _ in 0..2 {
                sub.sequence += 1;
                sub.confirm_audit(&gate, Some(Role::Managed));
                assert!(!ready());
                assert_eq!(sub.launch_events, None);
                assert!(!sub.needs_offer(&gate, 1));
            }
            sub.sequence += 1;
            sub.confirm_audit(&gate, Some(Role::Wrapper));
            assert!(!ready());
            assert!(sub.needs_offer(&gate, 1));
            assert_eq!(sub.offer(None), Offer::Retry);
            assert_eq!(sub.offer(legacy()), Offer::Retry);
            assert_eq!(sub.offer(metadata("another", true)), Offer::Retry);
            assert_eq!(sub.host.as_deref(), Some("local"));
            assert_eq!(sub.offer(metadata("local", !first)), Offer::Bound);
            sub.sequence += 1;
            assert!(!ready());
            sub.confirm_audit(&gate, Some(Role::Wrapper));
            assert_eq!(ready(), !first);
            // Another report can renew the wrapper role without a failed watch poll.
            assert!(sub.needs_offer(&gate, 2));
            assert!(!ready());
            assert_eq!(sub.observed, Some((2, false)));
            assert!(!gate.current().enabled);
        }
    }
}
