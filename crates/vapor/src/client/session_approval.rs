// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{DaemonEndpoint, VaporClient, http_request_async_with_auth, report};
use crate::session_approval::SessionApproval;
use std::time::Duration;
use vapor_proto::session_approval::{FEATURE, Limits, Status, Subject, Synchronize};

// One outstanding watch per wrapper. The host coalesces changes while the wrapper applies one.
const RETRY: Duration = Duration::from_secs(1);
const CONNECT: Duration = Duration::from_secs(1);
const RETURN: Duration = Duration::from_secs(14);

struct Subscription {
    sequence: u64,
    session: String,
    instance: String,
    limits: Limits,
    task_id: Option<String>,
    host: Option<String>,
    subject: Option<Subject>,
    observed: Option<(u32, bool)>,
    applied_revision: Option<u32>,
}

impl VaporClient {
    pub(crate) fn watch_session_approval(
        &self,
        session: String,
        task_id: Option<String>,
        limits: Limits,
    ) -> (SessionApproval, Option<tokio::task::JoinHandle<()>>) {
        let Some(endpoint) = self
            .endpoint
            .clone()
            .filter(|e| e.is_local() && !e.is_tls())
        else {
            return (SessionApproval::new(true), None);
        };
        let mut gate = SessionApproval::new(false);
        let mut random = [0u8; 16];
        if vapor_os::secrets::fill_random(&mut random).is_err() {
            return (gate, None);
        }
        let instance: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let (audit, observations) = crate::launch_choice::Audit::new();
        gate.audit = Some(audit);
        tokio::spawn(record_launch_choices(
            self.clone(),
            endpoint.clone(),
            session.clone(),
            instance.clone(),
            observations,
        ));
        let sub = Subscription {
            sequence: 0,
            session,
            instance,
            limits,
            task_id,
            host: None,
            subject: None,
            observed: None,
            applied_revision: None,
        };
        let task = tokio::spawn(watch(self.clone(), endpoint, gate.clone(), sub));
        (gate, Some(task))
    }
}

async fn watch(
    client: VaporClient,
    endpoint: DaemonEndpoint,
    gate: SessionApproval,
    mut sub: Subscription,
) {
    let mut audit_advertised = false;
    loop {
        if sub.host.is_none() {
            let meta = client
                .req_async(&endpoint, "GET", "/v2/meta", None)
                .await
                .ok()
                .filter(|r| r.status == 200 && r.body.len() <= 256 * 1024)
                .and_then(|r| serde_json::from_slice::<vapor_events::Meta>(&r.body).ok());
            if let Some(meta) = meta.filter(|m| !m.host.is_empty() && m.host.len() <= 256) {
                if !meta.features.iter().any(|f| f.name == FEATURE) {
                    // A positively identified older host cannot offer a live switch.
                    gate.set_enabled(true);
                    return;
                }
                audit_advertised = meta
                    .event_types
                    .iter()
                    .any(|t| t.name == "approval.launch.observed" && t.emitted);
                sub.host = Some(meta.host);
            } else {
                tokio::time::sleep(RETRY).await;
                continue;
            }
        }
        let Some(sequence) = sub.sequence.checked_add(1) else {
            gate.set_enabled(false);
            return;
        };
        sub.sequence = sequence;
        match synchronize(&client, &endpoint, &sub).await {
            Some(status) => {
                // An intervening Off→On can have the same final bit. Retire older work before
                // acknowledging the newer revision, including when a connection was lost.
                if sub
                    .observed
                    .is_some_and(|(old, _)| status.revision > old.saturating_add(1))
                {
                    gate.set_enabled(false);
                }
                gate.set_enabled(status.enabled);
                if let Some(audit) = &gate.audit {
                    audit
                        .ready
                        .store(audit_advertised, std::sync::atomic::Ordering::Release);
                }
                sub.subject = Some(status.subject);
                sub.observed = Some((status.revision, status.enabled));
                sub.applied_revision = Some(status.revision);
            }
            None => {
                gate.set_enabled(false);
                if let Some(audit) = &gate.audit {
                    audit
                        .ready
                        .store(false, std::sync::atomic::Ordering::Release);
                }
                sub.applied_revision = None;
                tokio::time::sleep(RETRY).await;
            }
        }
    }
}

async fn synchronize(
    client: &VaporClient,
    endpoint: &DaemonEndpoint,
    sub: &Subscription,
) -> Option<Status> {
    // Prefer the credential reserved for this wrapper, including for custom local sockets.
    // Only the fixed managed origin can use its own person's credential after a daemon
    // restart. A remote, forwarded or caller-selected origin never receives that fallback.
    let token = client.reports.session_approval_token(&sub.session).await;
    let fallback = || {
        if endpoint != &DaemonEndpoint::parse(super::DEFAULT_DAEMON_URL).ok()? {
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
    let response = if let Some(token) = token {
        let first = send(endpoint, &body, &token).await?;
        if first.status == 401 {
            send(endpoint, &body, &fallback()?).await?
        } else {
            first
        }
    } else {
        send(endpoint, &body, &fallback()?).await?
    };
    if response.status != 200 || response.body.len() > 4096 {
        return None;
    }
    let status: Status = serde_json::from_slice(&response.body).ok()?;
    sub.accepts(&status).then_some(status)
}

impl Subscription {
    /// Reconnecting withdraws the applied acknowledgment without forgetting a newer choice.
    fn accepts(&self, status: &Status) -> bool {
        status.subject.valid()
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
        for attempt in 0..3 {
            let Some(token) = client.reports.session_approval_token(&session_id).await else {
                break;
            };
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
        assert!(!sub.accepts(&status));
        status.revision = 5;
        assert!(!sub.accepts(&status));
        status.enabled = false;
        assert!(sub.accepts(&status));
        status.revision = 6;
        status.enabled = true;
        assert!(sub.accepts(&status));
        status.subject.created_at_secs += 1;
        assert!(!sub.accepts(&status));
    }
}
