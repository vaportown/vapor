// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Return to a dispatched chat without following a reused session or pane.

use super::{
    AccountId, DaemonState, FocusError, FocusSelection, FocusTaskResponse, HostId, ProviderKind,
    TaskRecord, TaskState,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use vapor_proto::SessionId;

/// During launch the wrapper, process and account can still be absent.
/// Require an explicit null in that case. An omitted field cannot act as
/// a wildcard for a later registration.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConfirmedFocus {
    host_id: HostId,
    task_id: String,
    provider: ProviderKind,
    created_at_secs: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    account_id: Option<AccountId>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pid: Option<u32>,
    rex_session: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    rex_window: Option<String>,
    rex_block: String,
    prompt_sha256: String,
    project_sha256: String,
    cwd_sha256: String,
}

impl ConfirmedFocus {
    // spec[impl mission.reader.target]
    fn matches(&self, row: &TaskRecord, host: &HostId) -> bool {
        let hash = |text: &str| format!("{:x}", Sha256::digest(text.as_bytes()));
        self.host_id == *host
            && !host.0.trim().is_empty()
            && row.host_id.as_ref() == Some(host)
            && self.task_id == row.id
            && row.origin.is_dispatch()
            && !row.facets.contains_key("vapor.mission")
            && !matches!(row.state, TaskState::Exited | TaskState::Failed)
            && self.created_at_secs == row.created_at_secs
            && self.provider == row.provider
            && self.account_id == row.account_id
            && self.session_id == row.session_id
            && self.pid == row.pid
            && !self.rex_session.is_empty()
            && self.rex_session == row.rex_session
            && self.rex_window == row.rex_window
            && !self.rex_block.is_empty()
            && self.rex_block.trim() == self.rex_block
            && row.rex_block.as_ref() == Some(&self.rex_block)
            && self.prompt_sha256 == hash(&row.prompt)
            && self.project_sha256 == hash(&row.project)
            && self.cwd_sha256 == hash(&row.cwd)
    }

    fn validate(&self, owner: &DaemonState, task: &TaskRecord) -> Result<(), FocusError> {
        let store = owner.inner.tasks.read().map_err(|_| FocusError::Changed)?;
        store
            .current_pane_owner(task, owner.host_id())
            .filter(|now| self.matches(now, owner.host_id()))
            .map(|_| ())
            .ok_or(FocusError::Changed)
    }
}

impl DaemonState {
    pub(crate) async fn focus_confirmed(
        &self,
        id: &str,
        receipt: ConfirmedFocus,
    ) -> Result<FocusTaskResponse, FocusError> {
        let task = self.get_task(id).ok_or(FocusError::Changed)?;
        // Check before joining the queue. An invalid receipt must not
        // supersede a request the person already made.
        receipt.validate(self, &task)?;
        self.queue_focus(task, FocusSelection::Confirmed(Box::new(receipt)))
            .await
    }
}

impl FocusSelection {
    pub(super) fn execute(
        &self,
        owner: &DaemonState,
        task: &TaskRecord,
    ) -> Result<FocusTaskResponse, FocusError> {
        let rex = &owner.inner.rex_client;
        if matches!(self, Self::Session) {
            return rex
                .focus_block(
                    &task.rex_session,
                    task.rex_window.as_deref(),
                    task.rex_block.as_deref(),
                )
                .map_err(FocusError::Failed);
        }
        let block = task.rex_block.as_deref().ok_or(FocusError::Changed)?;
        // Claim only when this worker is ready. Keep registration fenced
        // through the final read even if the HTTP caller disconnects.
        let _pane = if let Self::Confirmed(receipt) = self {
            Some(
                owner
                    .reserve_pane_control(task, false, |now| receipt.matches(now, owner.host_id()))
                    .map_err(|_| FocusError::Changed)?,
            )
        } else {
            None
        };
        let mut answer = rex.focus_exact_block(block).map_err(FocusError::Failed)?;
        if let Self::Confirmed(receipt) = self {
            receipt.validate(owner, task)?;
            if answer.rex_session != receipt.rex_session
                || (receipt.rex_window.is_some() && answer.rex_window != receipt.rex_window)
            {
                return Err(FocusError::Changed);
            }
            answer.rex_session_label = None;
        }
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use vapor_proto::TaskOrigin;

    // These digests come from the phone's UTF-8 request. The second prompt
    // contains a combining accent, distinct from a precomposed é.
    // spec[verify mission.reader.target]
    #[test]
    fn phone_receipts_match_dispatches_before_and_after_registration() {
        let host = HostId("studio".into());
        for (prompt, hash, attached) in [
            (
                "Tuesday? target #1",
                "ac9bcf8e90e0a21862790d14e61969168f6a9318080775a64e792d4850b24c28",
                true,
            ),
            (
                "e\u{301}?",
                "3b65408773ba79465a5e76d09719f3917022acdfc264982dbdee9b2573ab783f",
                false,
            ),
        ] {
            let mut row: TaskRecord = serde_json::from_value(json!({
                "host_id":"studio","id":"chat","created_at_secs":30,"updated_at_secs":30,
                "provider":"codex","prompt":prompt,"title":"","project":"app","cwd":"/app",
                "pid":attached.then_some(10),"account_id":attached.then_some("one"),
                "session_id":attached.then_some("original"),"rex_session":"chat",
                "rex_window":attached.then_some("view"),"rex_block":"left",
                "state":"working","headline":""
            }))
            .unwrap();
            let receipt: ConfirmedFocus = serde_json::from_value(json!({
                "task_id":"chat","host_id":"studio","created_at_secs":30,"provider":"codex",
                "pid":attached.then_some(10),"session_id":attached.then_some("original"),
                "account_id":attached.then_some("one"),"rex_window":attached.then_some("view"),
                "rex_session":"chat","rex_block":"left","prompt_sha256":hash,
                "project_sha256":"a172cedcae47474b615c54d510a5d84a8dea3032e958587430b413538be3f333",
                "cwd_sha256":"f53b52ad6d21cceb72dfa78fb67614fe14f110c58e68412b01508d6a485501c3"
            }))
            .unwrap();
            let wire = serde_json::to_value(&row).unwrap();
            assert!(wire.get("origin").is_none());
            row.updated_at_secs += 1;
            row.title = "Fresh answer".into();
            assert!(receipt.matches(&row, &host));
            row.prompt = "é?".into();
            assert!(!receipt.matches(&row, &host));
            row.prompt = prompt.into();
            row.origin = TaskOrigin::Terminal;
            assert!(!receipt.matches(&row, &host));
            row.origin = TaskOrigin::Dispatch;
            row.facets.insert("vapor.mission".into(), json!({}));
            assert!(!receipt.matches(&row, &host));
            row.facets.clear();
            for state in [TaskState::Exited, TaskState::Failed] {
                row.state = state;
                assert!(!receipt.matches(&row, &host));
            }
        }
    }
}
