// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A compact summary can stay identical while the underlying original changes.

use super::{DEFAULT_DAEMON_URL, SummaryPanel, VaporClient, local_history_home};
use std::{sync::Arc, time::Instant};
use tokio::{runtime::Handle, sync::oneshot};
use vapor_proto::chapters::{TurnQuery, TurnReport};
use vapor_tui::TuiState;

pub(super) struct Check {
    query: Arc<TurnQuery>,
    answer: oneshot::Receiver<Result<Option<TurnReport>, String>>,
}

async fn read(query: &TurnQuery) -> Result<Option<TurnReport>, String> {
    let home = local_history_home("Session original")?;
    let client = VaporClient::new(DEFAULT_DAEMON_URL, None)?;
    let args = serde_json::to_value(query).map_err(|e| e.to_string())?;
    let value = crate::history_cli::read(&client, &home, "turn", args).await?;
    if value["state"] == "unavailable" {
        return Ok(None);
    }
    serde_json::from_value(value)
        .map(Some)
        .map_err(|e| e.to_string())
}

impl SummaryPanel {
    pub(super) fn collect_original(&mut self, state: &mut TuiState, handle: &Handle) {
        let now = Instant::now();
        let Some(query) = state.original_check(now) else {
            self.original = None;
            return;
        };
        if let Some(check) = self
            .original
            .as_mut()
            .filter(|c| Arc::ptr_eq(&query, &c.query))
        {
            match check.answer.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => return,
                Ok(Ok(reply)) => {
                    state.finish_original_check(&query, reply, now);
                    self.original = None;
                }
                // Losing the person transport or host authorization invalidates all rows.
                _ => self.clear(state),
            }
            return;
        }
        let (mut tx, answer) = oneshot::channel();
        self.original = Some(Check {
            query: query.clone(),
            answer,
        });
        crate::client::spawn_session_task(handle, async move {
            // Leaving this opening, changing scope or reaching its deadline
            // drops the receiver and cancels the read.
            tokio::select! {
                biased;
                _ = tx.closed() => {},
                reply = read(&query) => { let _ = tx.send(reply); }
            }
        });
    }
}
