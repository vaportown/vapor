// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The pane under a terminal row can move or change owners between frames.

use crate::client::VaporClient;
use tokio::{runtime::Handle, sync::oneshot};
use vapor_proto::{DispatchRequest, TaskRecord};
use vapor_tui::{TuiState, app::same_rex_target};

struct Focus {
    target: Box<TaskRecord>,
    reply: oneshot::Receiver<Result<bool, ()>>,
}

pub(crate) enum LaunchFailure {
    Rejected(String),
    Unconfirmed(String),
}

impl LaunchFailure {
    pub(crate) fn http(status: u16, body: &[u8]) -> Self {
        let detail = String::from_utf8_lossy(body);
        let detail = detail.trim();
        if (400..500).contains(&status) && status != 408 {
            let mut reason = format!("Send rejected (HTTP {status})");
            if !detail.is_empty() {
                reason.push_str(". ");
                reason.push_str(detail);
            }
            return Self::Rejected(reason);
        }
        let mut reason = format!("vapord /v1/dispatch returned HTTP {status}");
        if !detail.is_empty() {
            reason.push_str(": ");
            reason.push_str(detail);
        }
        Self::Unconfirmed(reason)
    }

    pub(crate) fn message(self) -> String {
        match self {
            Self::Rejected(reason) | Self::Unconfirmed(reason) => reason,
        }
    }
}

struct Launch {
    sent: String,
    reply: oneshot::Receiver<Result<TaskRecord, LaunchFailure>>,
}

#[derive(Default)]
pub(crate) struct RexPanel {
    focus: Option<Focus>,
    launch: Option<Launch>,
}

impl RexPanel {
    pub(crate) fn focus(&mut self, target: Box<TaskRecord>, client: &VaporClient, handle: &Handle) {
        if self
            .focus
            .as_ref()
            .is_some_and(|old| same_rex_target(&old.target, &target))
        {
            return;
        }
        let (mut tx, reply) = oneshot::channel();
        let client = client.clone();
        let request = target.clone();
        crate::client::spawn_session_task(handle, async move {
            tokio::select! {
                biased;
                _ = tx.closed() => {},
                result = client.focus_in_rex(&request) => { let _ = tx.send(result); }
            }
        });
        self.focus = Some(Focus { target, reply });
    }

    pub(crate) fn dispatch(
        &mut self,
        state: &mut TuiState,
        prompt: String,
        client: &VaporClient,
        handle: &Handle,
    ) {
        if self.launch.is_some() {
            return;
        }
        let (tx, reply) = oneshot::channel();
        let client = client.clone();
        let panel = crate::rex::RexEnv::detect().block;
        state.start_dispatch();
        self.launch = Some(Launch {
            sent: prompt.clone(),
            reply,
        });
        crate::client::spawn_session_task(handle, async move {
            let req = DispatchRequest {
                prompt,
                project: None,
                cwd: None,
                provider: None,
                host_id: None,
            };
            let result = client
                .dispatch_composed(req, panel.as_deref())
                .await
                .map(|r| r.task);
            let _ = tx.send(result);
        });
    }

    /// True when the feed should check for a newly launched session.
    pub(crate) fn collect(&mut self, state: &mut TuiState, allowed: bool) -> bool {
        if !allowed {
            self.focus = None;
            self.launch = None;
            return false;
        }
        self.collect_focus(state);
        let Some(launch) = &mut self.launch else {
            return false;
        };
        let result = match launch.reply.try_recv() {
            Err(oneshot::error::TryRecvError::Empty) => return false,
            Ok(result) => result,
            Err(oneshot::error::TryRecvError::Closed) => {
                Err(LaunchFailure::Unconfirmed(String::new()))
            }
        };
        let refresh = !matches!(result, Err(LaunchFailure::Rejected(_)));
        match result {
            Err(LaunchFailure::Unconfirmed(_)) => state.dispatch_unconfirmed(&launch.sent),
            other => state.finish_dispatch(&launch.sent, other.map_err(LaunchFailure::message)),
        }
        self.launch = None;
        refresh
    }

    fn collect_focus(&mut self, state: &mut TuiState) {
        let Some(focus) = &mut self.focus else { return };
        if state
            .selected_task()
            .is_some_and(|row| same_rex_target(&focus.target, row))
        {
            match focus.reply.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => return,
                Ok(Ok(false)) => {}
                Ok(Ok(true)) => {
                    state.status_message =
                        Some("Pane selected. Switch to its session in Rex.".into())
                }
                _ => {
                    state.status_message =
                        Some("Could not open this pane. Check the session in Rex.".into())
                }
            }
        }
        self.focus = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    mod writing;

    // spec[verify ui.action.check-before-repeat]
    #[test]
    fn rejection_leads_with_the_result_and_timeout_requires_review() {
        let error = LaunchFailure::http(400, b"Choose a project.\n");
        assert!(matches!(error, LaunchFailure::Rejected(_)));
        assert_eq!(
            error.message(),
            "Send rejected (HTTP 400). Choose a project."
        );
        assert_eq!(
            LaunchFailure::http(403, b"").message(),
            "Send rejected (HTTP 403)"
        );
        for status in [408, 502] {
            assert!(matches!(
                LaunchFailure::http(status, b""),
                LaunchFailure::Unconfirmed(_)
            ));
        }
    }

    #[test]
    fn status_may_change_but_focus_cannot_follow_a_replaced_target() {
        let shown: TaskRecord = serde_json::from_value(serde_json::json!({
            "id":"task", "title":"Review", "state":"working", "provider":"codex",
            "host_id":"station", "session_id":"wrapper", "project":"App",
            "prompt":"Review.", "cwd":"/sample", "rex_session":"first", "rex_block":"block:1",
            "headline":"Reading files", "created_at_secs":10, "updated_at_secs":20
        }))
        .unwrap();
        let mut moved = shown.clone();
        moved.updated_at_secs += 1;
        moved.state = vapor_proto::TaskState::Idle;
        assert!(same_rex_target(&shown, &moved));
        for change in [
            serde_json::json!({"host_id":"another"}),
            serde_json::json!({"rex_block":"block:2"}),
            serde_json::json!({"rex_session":"second"}),
            serde_json::json!({"rex_window":"another"}),
            serde_json::json!({"account_id":"different"}),
            serde_json::json!({"session_id":"next"}),
            serde_json::json!({"facets":{"vapor.native_session":{"id":"other"}}}),
            serde_json::json!({"state":"exited"}),
            serde_json::json!({"state":"failed"}),
            serde_json::json!({"created_at_secs":11}),
        ] {
            let mut row = serde_json::to_value(&moved).unwrap();
            row.as_object_mut()
                .unwrap()
                .extend(change.as_object().unwrap().clone());
            assert!(!same_rex_target(
                &shown,
                &serde_json::from_value(row).unwrap()
            ));
        }
    }
}
