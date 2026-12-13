// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Read visible rows together, away from the terminal paint loop.

use crate::client::{DEFAULT_DAEMON_URL, VaporClient, local_history_home};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};
use tokio::runtime::Handle;
use vapor_proto::chapters::SessionSummaries;
use vapor_tui::{TuiState, app::SummaryRead};

#[derive(Default)]
pub(crate) struct SummaryPanel {
    local: Option<(PathBuf, String)>,
    pending: Option<Receiver<Option<SessionSummaries>>>,
    last: Option<(SummaryRead, Instant)>,
}

impl SummaryPanel {
    pub(crate) fn new() -> Self {
        let local = local_history_home("Session summaries")
            .ok()
            .and_then(|home| {
                let host = vapor_providers::host_identity::load_host_id(&home)?;
                Some((home, host.0))
            });
        Self {
            local,
            ..Self::default()
        }
    }

    pub(crate) fn start(&mut self, state: &mut TuiState, ids: &[String], handle: &Handle) {
        let Some((home, host)) = self.local.as_ref() else {
            return;
        };
        let Some(read) = state.summary_query(host, ids) else {
            self.clear(state);
            return;
        };
        if self.pending.is_some()
            || self.last.as_ref().is_some_and(|(last, when)| {
                last == &read && when.elapsed() < Duration::from_secs(20)
            })
        {
            return;
        }
        let (tx, rx) = channel();
        self.pending = Some(rx);
        self.last = Some((read.clone(), Instant::now()));
        let home = home.clone();
        handle.spawn(async move {
            let rows = match VaporClient::new(DEFAULT_DAEMON_URL, None) {
                Ok(local) => local.session_summaries(&read.query, &home).await.ok(),
                Err(_) => None,
            };
            let _ = tx.send(rows);
        });
    }

    pub(crate) fn collect(&mut self, state: &mut TuiState, allowed: bool) {
        if !allowed || !state.showing_sessions() {
            self.clear(state);
            return;
        }
        let Some(receiver) = &self.pending else {
            return;
        };
        let next = match receiver.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => None,
            Ok(update) => update,
        };
        self.pending = None;
        let Some((read, _)) = &self.last else {
            return;
        };
        // Only rows with a confirmed in-flight helper need the next UI refresh.
        let active = next
            .as_ref()
            .is_some_and(|batch| batch.sessions.iter().any(|row| row.pending_turn.is_some()));
        state.apply_session_summaries(read, next);
        if active {
            self.last = None;
        }
    }

    fn clear(&mut self, state: &mut TuiState) {
        self.pending = None;
        self.last = None;
        state.clear_session_summaries();
    }
}
