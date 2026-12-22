// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Focusing a session. The confirmed form, which only the iPhone app called, is gone.

use super::{DaemonState, FocusError, FocusSelection, FocusTaskResponse, TaskRecord};

/// No receipt is accepted any more.
#[derive(serde::Deserialize)]
pub(crate) enum ConfirmedFocus {}

impl DaemonState {
    pub(crate) async fn focus_confirmed(
        &self,
        _id: &str,
        receipt: ConfirmedFocus,
    ) -> Result<FocusTaskResponse, FocusError> {
        match receipt {}
    }
}

impl FocusSelection {
    pub(super) fn execute(
        &self,
        owner: &DaemonState,
        task: &TaskRecord,
    ) -> Result<FocusTaskResponse, FocusError> {
        let rex = &owner.inner.rex_client;
        match self {
            Self::Session => rex
                .focus_block(
                    &task.rex_session,
                    task.rex_window.as_deref(),
                    task.rex_block.as_deref(),
                )
                .map_err(FocusError::Failed),
            Self::Pane => {
                let block = task.rex_block.as_deref().ok_or(FocusError::Changed)?;
                rex.focus_exact_block(block).map_err(FocusError::Failed)
            }
            Self::Confirmed(receipt) => match **receipt {},
        }
    }
}
