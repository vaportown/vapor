// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The person's archive request acts on the selected local wrapper and pane.
//! Only the app records the archive mark after this host confirms closure.

use super::{Close, DaemonState, TaskControlError, changed_pane};
use serde::{Deserialize, Serialize};
use vapor_proto::{HostId, SessionId, TaskRecord, TaskState};

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Archive,
    Stop,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    action: Action,
    host_id: Option<HostId>,
    session_id: Option<SessionId>,
    pid: Option<u32>,
    created_at_secs: u64,
    updated_at_secs: u64,
    rex_session: String,
    rex_window: Option<String>,
    rex_block: Option<String>,
}

impl Selection {
    fn matches(&self, task: &TaskRecord, host: &HostId) -> bool {
        self.host_id.as_ref().unwrap_or(host) == host
            && task.host_id.as_ref().unwrap_or(host) == host
            && self.created_at_secs == task.created_at_secs
            && self.session_id == task.session_id
            && self.pid == task.pid
            && self.rex_session == task.rex_session
            && self.rex_window == task.rex_window
            && self.rex_block == task.rex_block
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Working,
    StopRequested,
    Closed,
}

impl DaemonState {
    pub(crate) async fn archive_selected(
        &self,
        id: &str,
        selected: Selection,
    ) -> Result<Option<Outcome>, TaskControlError> {
        let Some(task) = self.get_task(id) else {
            return Ok(None);
        };
        if !selected.matches(&task, self.host_id()) || task.id.starts_with("mission-") {
            return Err(changed_pane());
        }
        if matches!(task.state, TaskState::Working | TaskState::Launching) {
            if matches!(selected.action, Action::Archive) {
                return Ok(Some(Outcome::Working));
            }
            if selected.updated_at_secs != task.updated_at_secs {
                return Err(changed_pane());
            }
            self.stop_selected(task, true).await?;
            return Ok(Some(Outcome::StopRequested));
        }
        if matches!(selected.action, Action::Stop)
            || task.updated_at_secs != selected.updated_at_secs
        {
            return Err(changed_pane());
        }
        if matches!(task.state, TaskState::Exited | TaskState::Failed) {
            let _control = {
                let mut tasks = self.inner.tasks.write().map_err(|_| {
                    TaskControlError::Store(std::io::Error::other("task store lock poisoned"))
                })?;
                let Some(now) = tasks.get(id) else {
                    return Err(changed_pane());
                };
                if !selected.matches(&now, self.host_id())
                    || now.updated_at_secs != selected.updated_at_secs
                    || now.attention.is_some()
                    || !matches!(now.state, TaskState::Exited | TaskState::Failed)
                    || !tasks.archiving_sessions.insert(id.to_owned())
                {
                    return Err(changed_pane());
                }
                super::PaneControl {
                    store: self.inner.tasks.clone(),
                    block: None,
                    archive_task: Some(id.to_owned()),
                }
            };
            let state = self.clone();
            let historical = task.clone();
            crate::blocking::run(move || state.check_archive_questions(&historical))
                .await
                .map_err(|e| TaskControlError::Rex(e.to_string()))??;
            if let Some(block) = task.rex_block.as_ref().filter(|b| !b.trim().is_empty()) {
                let rex = self.inner.rex_client.clone();
                let block = block.clone();
                let gone = crate::blocking::run(move || rex.block_exists(&block))
                    .await
                    .map_err(|e| TaskControlError::Rex(e.to_string()))?
                    .map_err(TaskControlError::Rex)?;
                if gone != Some(false) {
                    return Err(TaskControlError::Conflict(
                        "Close the session's original pane in Rex before archiving it.".into(),
                    ));
                }
            }
            if !self.get_task(id).is_some_and(|now| {
                selected.matches(&now, self.host_id())
                    && now.updated_at_secs == selected.updated_at_secs
                    && now.attention.is_none()
                    && matches!(now.state, TaskState::Exited | TaskState::Failed)
            }) {
                return Err(changed_pane());
            }
        } else {
            if task.attention.is_some() {
                return Err(TaskControlError::Conflict(
                    "Answer or dismiss the session's request before archiving it.".into(),
                ));
            }
            self.close_selected(task, Some(selected.updated_at_secs), Close::Archive)
                .await?;
        }
        Ok(Some(Outcome::Closed))
    }

    pub(crate) async fn archive_from_detail(
        &self,
        task: TaskRecord,
    ) -> Result<(), TaskControlError> {
        if task.state != TaskState::Idle || task.attention.is_some() {
            return Err(changed_pane());
        }
        self.close_selected(task, None, Close::Detail).await?;
        Ok(())
    }

    pub(super) fn archive_pane_gone(&self, block: &str) -> Result<bool, TaskControlError> {
        Ok(self
            .inner
            .rex_client
            .block_exists(block)
            .map_err(TaskControlError::Rex)?
            == Some(false))
    }

    /// Serialize an actionable declaration's local transaction with acceptance
    /// of Archive. The task store is free throughout the later Rex call.
    pub(crate) fn admit_question<T>(
        &self,
        session: Option<&str>,
        write: impl FnOnce() -> T,
    ) -> Result<T, TaskControlError> {
        let Some(id) = session else {
            return Ok(write());
        };
        let tasks = self.inner.tasks.read().map_err(|_| {
            TaskControlError::Store(std::io::Error::other("task store lock poisoned"))
        })?;
        if tasks.archiving_sessions.contains(id) {
            return Err(TaskControlError::Conflict(
                "The session is closing. Check its current status before asking again.".into(),
            ));
        }
        let answer = write();
        drop(tasks);
        Ok(answer)
    }

    pub(super) fn check_archive_questions(
        &self,
        task: &TaskRecord,
    ) -> Result<(), TaskControlError> {
        let db = self.vapor_store().map_err(TaskControlError::Store)?;
        if db
            .session_needs_you(&task.id)
            .map_err(|e| TaskControlError::Store(std::io::Error::other(e)))?
        {
            return Err(TaskControlError::Conflict(
                "Answer or dismiss the session's request before archiving it.".into(),
            ));
        }
        Ok(())
    }

    // Runs with an exclusive registration reservation for this block. The process
    // query can yield to a move to a *different* block, so check the binding again.
    pub(super) fn check_archive_owner(
        &self,
        task: &TaskRecord,
        block: &str,
        allow: impl FnOnce(&TaskRecord) -> bool,
    ) -> Result<(), TaskControlError> {
        let pid = self
            .inner
            .rex_client
            .block_root_pid(&task.rex_session, block)
            .map_err(TaskControlError::Rex)?;
        let is_owner = pid.filter(|p| Some(*p) == task.pid).is_some_and(|p| {
            vapor_os::process::age_secs(p).is_some_and(|age| {
                !super::started_after_task(age, task.updated_at_secs, Self::now_secs())
            })
        });
        if !is_owner {
            return Err(TaskControlError::Conflict("Rex could not verify the wrapper owns this pane. Close it in Rex before archiving the session.".into()));
        }
        if !self.inner.tasks.read().is_ok_and(|tasks| {
            tasks
                .current_pane_owner(task, self.host_id())
                .is_some_and(allow)
        }) {
            return Err(changed_pane());
        }
        Ok(())
    }
}
