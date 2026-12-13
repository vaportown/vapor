// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Read visible rows together, away from the terminal paint loop.

use crate::client::{DEFAULT_DAEMON_URL, VaporClient, local_history_home};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};
use tokio::runtime::Handle;
use vapor_proto::chapters::SessionSummaries;
use vapor_tui::{
    TuiState,
    app::{SummaryRead, VisibleSessions},
};

const REFRESH: Duration = Duration::from_secs(20);
// Two normal refresh intervals. Recording pauses network reads, but the
// terminal keeps collecting replies before painting each frame.
const PREVIEW: Duration = Duration::from_secs(4);

#[derive(Default)]
pub(crate) struct SummaryPanel {
    local: Option<(PathBuf, String)>,
    pending: Option<Receiver<Option<SessionSummaries>>>,
    last: Option<(SummaryRead, Instant)>,
    preview_until: Option<Instant>,
    retry_after: Option<Instant>,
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

    pub(crate) fn local_host(&self) -> Option<&str> {
        self.local.as_ref().map(|(_, host)| host.as_str())
    }

    pub(crate) fn start(
        &mut self,
        state: &mut TuiState,
        visible: &VisibleSessions,
        handle: &Handle,
    ) {
        let Some((home, host)) = self.local.as_ref() else {
            return;
        };
        let Some(read) = state.summary_query(host, &visible.ids_for(Some(host))) else {
            self.clear(state);
            return;
        };
        let home = home.clone();
        let Some(tx) = self.request(&read, Instant::now()) else {
            return;
        };
        handle.spawn(async move {
            let rows = match VaporClient::new(DEFAULT_DAEMON_URL, None) {
                Ok(local) => local.session_summaries(&read.query, &home).await.ok(),
                Err(_) => None,
            };
            let _ = tx.send(rows);
        });
    }

    fn request(
        &mut self,
        read: &SummaryRead,
        now: Instant,
    ) -> Option<Sender<Option<SessionSummaries>>> {
        if self.pending.is_some()
            || self.retry_after.is_some_and(|retry| now < retry)
            || self.last.as_ref().is_some_and(|(last, when)| {
                last == read && now.saturating_duration_since(*when) < REFRESH
            })
        {
            return None;
        }
        let (tx, rx) = channel();
        self.pending = Some(rx);
        self.last = Some((read.clone(), now));
        Some(tx)
    }

    pub(crate) fn collect(&mut self, state: &mut TuiState, allowed: bool) {
        if !allowed || !state.showing_sessions() {
            self.clear(state);
            return;
        }
        self.collect_at(state, Instant::now());
    }

    fn collect_at(&mut self, state: &mut TuiState, now: Instant) {
        if self.preview_until.is_some_and(|until| now >= until) {
            state.clear_pending_turns();
            self.preview_until = None;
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
        let Some((read, issued)) = &self.last else {
            return;
        };
        // Pace denial retries even though clearing this read advances its
        // generation. An abandoned request cannot delay a different session.
        if next.is_none() && read.is_current(state) {
            self.retry_after = Some(now + REFRESH);
        }
        if !state.apply_session_summaries(read, next) {
            return;
        }
        self.preview_until = None;
        if state.has_pending_turns() {
            let until = *issued + PREVIEW;
            if now >= until {
                state.clear_pending_turns();
            } else {
                self.preview_until = Some(until);
            }
            self.last = None;
        }
    }

    fn clear(&mut self, state: &mut TuiState) {
        self.pending = None;
        self.preview_until = None;
        self.last = None;
        state.clear_session_summaries();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (TuiState, SummaryRead) {
        let mut state = TuiState::new(
            Default::default(),
            vapor_tui::GraphicsMode::UnicodeTruecolor,
            "rex",
            "local",
        );
        state.update_tasks(vec![
            serde_json::from_value(serde_json::json!({
                "id":"task", "title":"Review", "state":"working", "provider":"codex",
                "host_id":"station", "session_id":"wrapper", "project":"App",
                "prompt":"Review the sample.", "cwd":"/sample", "rex_session":"sample",
                "headline":"Reading files", "created_at_secs":10, "updated_at_secs":20
            }))
            .unwrap(),
        ]);
        let read = state.summary_query("station", &["task".into()]).unwrap();
        (state, read)
    }

    #[test]
    fn host_visuals_ignore_a_denial_after_leaving_the_original_detail() {
        let (mut state, read) = fixture();
        let mut panel = SummaryPanel::default();
        let now = Instant::now();
        let pending = panel.request(&read, now).unwrap();
        state.clear_session_summaries();
        let fresh = state.summary_query("station", &["task".into()]).unwrap();
        pending.send(None).unwrap();
        panel.collect_at(&mut state, now);
        assert!(panel.request(&fresh, now).is_some());
    }

    #[test]
    fn denied_reads_wait_between_attempts_despite_clearing_the_private_generation() {
        let (mut state, read) = fixture();
        let mut panel = SummaryPanel::default();
        let start = Instant::now();
        panel.request(&read, start).unwrap().send(None).unwrap();
        panel.collect_at(&mut state, start);
        let retry = state.summary_query("station", &["task".into()]).unwrap();
        assert!(read != retry);
        assert!(
            panel
                .request(&retry, start + Duration::from_secs(2))
                .is_none()
        );
        assert!(
            panel
                .request(&retry, start + Duration::from_secs(20))
                .is_some()
        );
    }

    #[test]
    fn previews_expire_from_issue_even_if_a_recording_pauses_refresh_or_delays_delivery() {
        let preview: SessionSummaries = serde_json::from_value(serde_json::json!({
            "host_id":"station", "sessions":[{
                "task_id":"task", "session_id":"wrapper", "source":"supplied_digests",
                "chapter":{"first_turn":1,"last_turn":1,"title":"App review","summary":"Reviewed layout."},
                "latest_turn":{"turn":1,"exchange_id":"a","summary":"Layout fits."},
                "pending_from":2, "pending_turn":{"turn":2,"exchange_id":"b","request":"Check images.","response":"Images fit."}
            }]
        })).unwrap();
        for delivered in [1, 4, 6] {
            let (mut state, read) = fixture();
            let mut panel = SummaryPanel::default();
            let start = Instant::now();
            let at = |seconds| start + Duration::from_secs(seconds);
            panel
                .request(&read, start)
                .unwrap()
                .send(Some(preview.clone()))
                .unwrap();
            panel.collect_at(&mut state, at(delivered));
            if delivered < 4 {
                assert!(state.has_pending_turns());
                panel.collect_at(&mut state, at(4));
            }
            assert!(!state.has_pending_turns());
        }
    }
}
