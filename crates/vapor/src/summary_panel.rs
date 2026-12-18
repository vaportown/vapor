// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Read visible rows together, away from the terminal paint loop.

mod original;

use crate::client::{DEFAULT_DAEMON_URL, VaporClient, local_history_home};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::oneshot::error::TryRecvError;
use tokio::{runtime::Handle, sync::oneshot};
use vapor_proto::chapters::{self, ChapterQuery, SessionSummaries, SessionSummaryQuery};
use vapor_tui::{
    TuiState,
    app::{SummaryRead, VisibleSessions},
};

const REFRESH: Duration = SummaryRead::REFRESH_INTERVAL;
const COMPLETION_RECHECK: Duration = Duration::from_secs(2);
// A short pass can finish before the wrapper's first 15-second sample.
const INDEX_WINDOW: Duration = Duration::from_secs(16);
// Two normal refresh intervals. Recording pauses network reads, but the
// terminal keeps collecting replies before painting each frame.
const PREVIEW: Duration = Duration::from_secs(4);

struct ChapterRead {
    request: Arc<ChapterQuery>,
    answer: oneshot::Receiver<Option<serde_json::Value>>,
}

impl ChapterRead {
    fn start(
        request: Arc<ChapterQuery>,
        client: VaporClient,
        home: PathBuf,
        handle: &Handle,
    ) -> Self {
        let (mut tx, answer) = oneshot::channel();
        let query = request.clone();
        crate::client::spawn_session_task(handle, async move {
            let read = async {
                let mut body = serde_json::to_value(&*query).ok()?;
                if query.timeline.is_some() && query.expand.is_none() {
                    let (200, bytes) = client
                        .v2_get("/v2/meta", Duration::from_secs(3))
                        .await
                        .ok()?
                    else {
                        return None;
                    };
                    let meta: vapor_events::Meta = serde_json::from_slice(&bytes).ok()?;
                    if meta.host != query.host_id || !meta.has_feature(chapters::FEATURE) {
                        return None;
                    }
                    // Discover only on an initial open. Never retry a refused
                    // expansion against a different source or an older host.
                    if !meta.has_feature(chapters::TIMELINE_FEATURE) {
                        body.as_object_mut()?.remove("timeline");
                    }
                }
                crate::history_cli::read(&client, &home, "chapters", body)
                    .await
                    .ok()
            };
            // Leaving the reader drops its receiver and cancels this request.
            tokio::select! {
                biased;
                _ = tx.closed() => {},
                reply = read => { let _ = tx.send(reply); }
            }
        });
        Self { request, answer }
    }
}

#[cfg_attr(test, derive(Debug))]
enum Projection {
    All(SessionSummaries),
    Timeline(SessionSummaries, Arc<ChapterQuery>, serde_json::Value),
    Receipts(
        SessionSummaries,
        Option<(Arc<ChapterQuery>, serde_json::Value)>,
    ),
}

async fn read_projection(
    client: &VaporClient,
    home: &std::path::Path,
    mut query: SessionSummaryQuery,
    open: Option<Arc<ChapterQuery>>,
) -> Option<Projection> {
    if let Ok(rows) = client.session_summaries(&query, home).await {
        if let Some(request) = open.as_ref().filter(|q| q.timeline.is_some()) {
            // The compact row attests only to the active source. Recheck
            // older chapters while (and only while) they are open.
            let body = serde_json::to_value(&**request).ok()?;
            let reply = crate::history_cli::read(client, home, "chapters", body)
                .await
                .unwrap_or(serde_json::Value::Null);
            return Some(Projection::Timeline(rows, request.clone(), reply));
        }
        return Some(Projection::All(rows));
    }
    // Learn which optional fields this host accepts only after the first read
    // fails. Never remove a trail binding to get a response for that task.
    if !query.tasks.iter().any(|t| t.trail_session_id.is_some()) {
        return None;
    }
    let (200, body) = client
        .v2_get("/v2/meta", Duration::from_secs(3))
        .await
        .ok()?
    else {
        return None;
    };
    let meta: vapor_events::Meta = serde_json::from_slice(&body).ok()?;
    if open.as_ref().is_some_and(|q| q.timeline.is_some())
        || meta.host != query.host_id
        || !meta.has_feature(chapters::FEATURE)
        || !meta.has_feature(chapters::SUMMARIES_FEATURE)
        || meta.has_feature(chapters::REPLY_EXCERPT_FEATURE)
    {
        return None;
    }
    if meta.has_feature(chapters::BOUND_SUMMARIES_FEATURE) {
        if !query.tasks.iter().any(|row| row.reply_excerpt) {
            return None;
        }
        for row in &mut query.tasks {
            row.reply_excerpt = false;
        }
        return client
            .session_summaries(&query, home)
            .await
            .ok()
            .map(Projection::All);
    }
    query.tasks.retain(|t| t.trail_session_id.is_none());
    let rows = if query.tasks.is_empty() {
        SessionSummaries {
            host_id: query.host_id,
            sessions: vec![],
        }
    } else {
        client.session_summaries(&query, home).await.ok()?
    };
    let check = if let Some(request) = open {
        let value = serde_json::to_value(&*request).ok()?;
        let reply = crate::history_cli::read(client, home, "chapters", value)
            .await
            .ok()?;
        Some((request, reply))
    } else {
        None
    };
    Some(Projection::Receipts(rows, check))
}

struct PendingSummary {
    answer: oneshot::Receiver<Option<Projection>>,
    read: SummaryRead,
    issued: Instant,
}

#[derive(Default)]
pub(crate) struct SummaryPanel {
    local: Option<(PathBuf, String)>,
    original: Option<original::Check>,
    chapters: Option<ChapterRead>,
    pending: Option<PendingSummary>,
    // The last accepted read and when an identical query can run again.
    last: Option<(SummaryRead, Instant)>,
    awaiting_index: Option<(SummaryRead, Instant)>,
    preview_until: Option<Instant>,
    // Keep only query identities and deadlines. A refused read for one
    // selection must not leave an unrelated conversation blank.
    denied: Vec<(SessionSummaryQuery, Instant)>,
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

    pub(crate) fn read_chapters(&mut self, state: &mut TuiState, handle: &Handle) {
        let Some(request) = state.pending_chapters().cloned() else {
            return;
        };
        if self
            .chapters
            .as_ref()
            .is_some_and(|old| Arc::ptr_eq(&request, &old.request))
        {
            return;
        }
        let Some((home, _)) = self
            .local
            .as_ref()
            .filter(|(_, host)| *host == request.host_id)
        else {
            state.finish_chapters(&request, None);
            return;
        };
        let Ok(client) = VaporClient::new(DEFAULT_DAEMON_URL, None) else {
            state.finish_chapters(&request, None);
            return;
        };
        self.chapters = Some(ChapterRead::start(request, client, home.clone(), handle));
    }

    fn collect_chapters(&mut self, state: &mut TuiState) {
        let Some(read) = &mut self.chapters else {
            return;
        };
        if let Some(request) = state.pending_chapters()
            && Arc::ptr_eq(request, &read.request)
        {
            let answer = match read.answer.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => return,
                other => other.ok().flatten(),
            };
            state.finish_chapters(&read.request, answer);
        }
        self.chapters = None;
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
        let Some(mut tx) = self.request(&read, Instant::now()) else {
            return;
        };
        let open = state.native_chapter_query();
        crate::client::spawn_session_task(handle, async move {
            let Ok(local) = VaporClient::new(DEFAULT_DAEMON_URL, None) else {
                return;
            };
            tokio::select! {
                biased;
                _ = tx.closed() => {},
                rows = read_projection(&local, &home, read.query, open) => { let _ = tx.send(rows); }
            }
        });
    }

    fn request(
        &mut self,
        read: &SummaryRead,
        now: Instant,
    ) -> Option<oneshot::Sender<Option<Projection>>> {
        // Dropping the receiver cancels the obsolete local read. Keep one
        // request in flight through ordinary activity and row reordering.
        self.pending
            .take_if(|pending| !pending.read.same_scope(read));
        self.denied.retain(|(_, deadline)| now < *deadline);
        if self.pending.is_some()
            || self.denied.iter().any(|(query, _)| query == &read.query)
            || self
                .last
                .as_ref()
                .is_some_and(|(last, due)| last == read && now < *due)
        {
            return None;
        }
        let (tx, rx) = oneshot::channel();
        self.pending = Some(PendingSummary {
            answer: rx,
            read: read.clone(),
            issued: now,
        });
        Some(tx)
    }

    pub(crate) fn collect(&mut self, state: &mut TuiState, allowed: bool, handle: &Handle) {
        if !allowed || !state.showing_sessions() {
            self.clear(state);
            return;
        }
        self.collect_at(state, Instant::now());
        self.collect_chapters(state);
        self.collect_original(state, handle);
        if self.chapters.is_none() && state.pending_chapters().is_some() {
            self.read_chapters(state, handle);
        }
    }

    fn collect_at(&mut self, state: &mut TuiState, now: Instant) {
        if self.preview_until.is_some_and(|until| now >= until) {
            state.clear_pending_turns();
            self.preview_until = None;
        }
        let Some(mut pending) = self.pending.take() else {
            return;
        };
        let next = match pending.answer.try_recv() {
            Err(TryRecvError::Empty) => {
                self.pending = Some(pending);
                return;
            }
            Err(TryRecvError::Closed) => None,
            Ok(update) => update,
        };
        let PendingSummary { read, issued, .. } = pending;
        // Pace denial retries even though clearing this read advances its
        // generation. An abandoned request cannot delay a different session.
        if next.is_none() && read.is_current(state) {
            // A selected row can change on every keypress. Bound the number
            // of failed batches even if the host stays unavailable.
            if self.denied.len() == chapters::MAX_SESSION_SUMMARIES {
                self.denied.remove(0);
            }
            self.denied.push((read.query.clone(), now + REFRESH));
        }
        let mut due = issued + REFRESH;
        if let Some(Projection::All(rows) | Projection::Timeline(rows, _, _)) = &next {
            if let Some((previous, _)) = &self.last
                && read.needs_completion_recheck(previous, state, rows)
            {
                self.awaiting_index = Some((previous.clone(), issued + INDEX_WINDOW));
            }
            if self.awaiting_index.as_ref().is_some_and(|(working, end)| {
                issued < *end && read.needs_completion_recheck(working, state, rows)
            }) {
                due = issued + COMPLETION_RECHECK;
            } else {
                self.awaiting_index = None;
            }
        }
        let applied = match next {
            Some(Projection::Receipts(rows, check)) => {
                state.apply_receipt_summaries(&read, rows, check)
            }
            Some(Projection::Timeline(rows, query, value)) => {
                state.apply_timeline_summaries(&read, rows, query, value)
            }
            Some(Projection::All(rows)) => state.apply_session_summaries(&read, Some(rows)),
            None => state.apply_session_summaries(&read, None),
        };
        if !applied {
            self.awaiting_index = None;
            return;
        }
        self.preview_until = None;
        if state.has_pending_turns() {
            let until = issued + PREVIEW;
            if now >= until {
                state.clear_pending_turns();
            } else {
                self.preview_until = Some(until);
            }
            due = now;
        }
        self.last = Some((read, due));
    }

    fn clear(&mut self, state: &mut TuiState) {
        self.original = None;
        self.chapters = None;
        self.pending = None;
        self.preview_until = None;
        self.last = None;
        self.awaiting_index = None;
        state.clear_session_summaries();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec[verify session.timeline.chapter-reader]
    #[tokio::test]
    async fn chapter_adapter_uses_the_local_person_and_rejects_a_denied_body() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let home = tempfile::tempdir().unwrap();
        let token = crate::client::local_token_path(home.path());
        std::fs::create_dir_all(token.parent().unwrap()).unwrap();
        std::fs::write(token, "fixture-person").unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        for (status, allowed) in [("200 OK", true), ("403 Forbidden", false)] {
            let request = Arc::new(ChapterQuery {
                host_id: "desk".into(),
                task_id: "task@one".into(),
                session_id: Some("wrap".into()),
                expand: Some(3),
                completion_only: false,
                timeline: None,
                earlier: None,
            });
            let call = ChapterRead::start(
                request,
                VaporClient::new(&url, None).unwrap(),
                home.path().to_owned(),
                &Handle::current(),
            );
            let answer = serde_json::json!({"state":"ready", "chapters":[]});
            let received = tokio::time::timeout(Duration::from_secs(10), async {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                while !bytes.ends_with(b"\r\n\r\n") {
                    bytes.push(stream.read_u8().await.unwrap());
                }
                let headers = String::from_utf8(bytes).unwrap();
                let path = headers
                    .lines()
                    .next()
                    .unwrap()
                    .strip_prefix("GET /v1/history/chapters?")
                    .unwrap()
                    .strip_suffix(" HTTP/1.1")
                    .unwrap();
                let mut query: Vec<_> = path.split('&').collect();
                query.sort_unstable();
                assert_eq!(
                    query,
                    [
                        "expand=3",
                        "host_id=desk",
                        "session_id=wrap",
                        "task_id=task%40one"
                    ]
                );
                assert!(
                    headers
                        .lines()
                        .any(|line| line == "Authorization: Bearer fixture-person")
                );
                assert!(!headers.to_lowercase().contains("vapor-acting-session:"));
                let body = answer.to_string();
                stream
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
                drop(stream);
                call.answer.await.unwrap()
            })
            .await
            .unwrap();
            assert_eq!(received, allowed.then_some(answer));
        }
    }

    fn fixture() -> (TuiState, SummaryRead) {
        let mut state = TuiState::new(
            Default::default(),
            vapor_tui::GraphicsMode::UnicodeTruecolor,
            "rex",
            "local",
        );
        state.workspace = serde_json::from_value(serde_json::json!("sessions")).unwrap();
        state.update_tasks(vec![
            serde_json::from_value(serde_json::json!({
                "id":"task", "title":"Review", "state":"working", "provider":"codex",
                "host_id":"station", "session_id":"wrapper", "project":"App",
                "facets":{"vapor.native_session":{"provider":"codex","id":"11111111-1111-1111-1111-111111111111"}},
                "prompt":"Review the sample.", "cwd":"/sample", "rex_session":"sample",
                "headline":"Reading files", "created_at_secs":10, "updated_at_secs":20
            }))
            .unwrap(),
        ]);
        let read = state.summary_query("station", &["task".into()]).unwrap();
        (state, read)
    }

    fn next_read(state: &mut TuiState, phase: vapor_proto::TaskState, updated: u64) -> SummaryRead {
        let mut task = state.selected_task().unwrap().clone();
        task.state = phase;
        task.updated_at_secs = updated;
        state.update_tasks(vec![task]);
        state.summary_query("station", &["task".into()]).unwrap()
    }

    fn visible_turn(turn: Option<u32>) -> SessionSummaries {
        let mut rows = SessionSummaries {
            host_id: "station".into(),
            sessions: vec![],
        };
        if let Some(n) = turn {
            rows.sessions.push(serde_json::from_value(serde_json::json!({
                "task_id":"task", "session_id":"wrapper", "source":"supplied_digests",
                "trail_session_id":"codex:22635b11502532f4bbc60355",
                "chapter":{"first_turn":1,"last_turn":n,"title":"Review","summary":"Read the diff."},
                "latest_turn":{"turn":n,"exchange_id":n.to_string(),"summary":"Reviewed."}
            })).unwrap());
        }
        rows
    }

    fn complete_read(
        panel: &mut SummaryPanel,
        state: &mut TuiState,
        read: &SummaryRead,
        at: Instant,
        turn: Option<u32>,
    ) {
        let rows = visible_turn(turn);
        assert!(read.query.accepts(&rows));
        panel
            .request(read, at)
            .unwrap()
            .send(Some(Projection::All(rows)))
            .unwrap();
        panel.collect_at(state, at);
    }

    // spec[verify session.timeline.chapter-reader]
    #[test]
    fn idle_reads_cover_a_late_index_sample_then_return_to_background_cadence() {
        for turn in [Some(1), None] {
            let (mut state, working) = fixture();
            assert!(working.query.tasks[0].reply_excerpt);
            let mut panel = SummaryPanel::default();
            let start = Instant::now();
            let at = |seconds| start + Duration::from_secs(seconds);
            complete_read(&mut panel, &mut state, &working, start, turn);
            let idle = next_read(&mut state, vapor_proto::TaskState::Idle, 22);
            complete_read(&mut panel, &mut state, &idle, at(2), turn);
            assert!(panel.request(&idle, at(3)).is_none());
            for at_second in (4..=18).step_by(2) {
                complete_read(&mut panel, &mut state, &idle, at(at_second), turn);
            }
            assert!(panel.request(&idle, at(20)).is_none());
            assert!(panel.request(&idle, at(37)).is_none());
            assert!(panel.request(&idle, at(38)).is_some());
        }
    }

    #[test]
    fn a_late_answer_ends_fast_refresh_for_each_terminal_or_waiting_state() {
        use vapor_proto::TaskState::{Exited, Failed, Idle, Waiting};
        for phase in [Idle, Waiting, Exited, Failed] {
            let (mut state, working) = fixture();
            let mut panel = SummaryPanel::default();
            let start = Instant::now();
            let at = |seconds| start + Duration::from_secs(seconds);
            complete_read(&mut panel, &mut state, &working, start, Some(1));
            let stopped = next_read(&mut state, phase, 22);
            for second in [2, 4, 6] {
                complete_read(&mut panel, &mut state, &stopped, at(second), Some(1));
            }
            complete_read(&mut panel, &mut state, &stopped, at(8), Some(2));
            assert!(panel.request(&stopped, at(10)).is_none());
            assert!(panel.request(&stopped, at(28)).is_some());
        }
    }

    #[test]
    fn a_late_recheck_cannot_replace_or_back_off_another_conversation() {
        let (mut state, working) = fixture();
        let mut panel = SummaryPanel::default();
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        complete_read(&mut panel, &mut state, &working, start, None);
        let idle = next_read(&mut state, vapor_proto::TaskState::Idle, 22);
        complete_read(&mut panel, &mut state, &idle, at(2), None);
        let late = panel.request(&idle, at(4)).unwrap();
        assert!(panel.request(&idle, at(4)).is_none());
        let mut task = state.selected_task().unwrap().clone();
        task.session_id = Some(vapor_proto::SessionId("another".into()));
        state.update_tasks(vec![task]);
        let replacement = state.summary_query("station", &["task".into()]).unwrap();
        assert!(!idle.is_current(&state));
        late.send(Some(Projection::All(visible_turn(Some(2)))))
            .unwrap();
        panel.collect_at(&mut state, at(5));
        complete_read(&mut panel, &mut state, &replacement, at(5), None);
        assert!(panel.request(&replacement, at(7)).is_none());
    }

    #[test]
    fn switching_conversations_cancels_a_slow_read_but_working_updates_do_not() {
        let (mut state, working) = fixture();
        let mut panel = SummaryPanel::default();
        let start = Instant::now();
        let slow = panel.request(&working, start).unwrap();
        let later = next_read(&mut state, vapor_proto::TaskState::Working, 40);
        assert!(panel.request(&later, start).is_none());

        let mut task = state.selected_task().unwrap().clone();
        task.session_id = Some(vapor_proto::SessionId("another".into()));
        state.update_tasks(vec![task]);
        let replacement = state.summary_query("station", &["task".into()]).unwrap();
        complete_read(&mut panel, &mut state, &replacement, start, None);
        assert!(slow.send(None).is_err());
    }

    // spec[verify summary.final.fallback]
    #[test]
    fn pending_metadata_is_not_a_new_reply_but_a_different_exchange_is() {
        for same_exchange in [true, false] {
            let (mut state, working) = fixture();
            let mut panel = SummaryPanel::default();
            let start = Instant::now();
            let at = |seconds| start + Duration::from_secs(seconds);
            complete_read(&mut panel, &mut state, &working, start, Some(1));
            let idle = next_read(&mut state, vapor_proto::TaskState::Idle, 22);
            let mut rows = visible_turn(Some(1));
            rows.sessions[0].pending_from = Some(2);
            if !same_exchange {
                rows.sessions[0].latest_turn.exchange_id = "another".into();
            }
            assert!(idle.query.accepts(&rows));
            panel
                .request(&idle, at(2))
                .unwrap()
                .send(Some(Projection::All(rows)))
                .unwrap();
            panel.collect_at(&mut state, at(2));
            assert_eq!(panel.request(&idle, at(4)).is_some(), same_exchange);
        }
    }

    #[test]
    fn updated_turn_needs_no_extra_read_and_a_denial_stays_paced() {
        for allowed in [true, false] {
            let (mut state, working) = fixture();
            let mut panel = SummaryPanel::default();
            let start = Instant::now();
            let at = |seconds| start + Duration::from_secs(seconds);
            complete_read(&mut panel, &mut state, &working, start, Some(1));
            let idle = next_read(&mut state, vapor_proto::TaskState::Idle, 22);
            let answer = panel.request(&idle, at(2)).unwrap();
            answer
                .send(allowed.then(|| Projection::All(visible_turn(Some(2)))))
                .unwrap();
            panel.collect_at(&mut state, at(2));
            let read = state.summary_query("station", &["task".into()]).unwrap();
            assert!(panel.request(&read, at(4)).is_none());
            assert!(panel.request(&read, at(22)).is_some());
        }
    }

    #[test]
    fn working_activity_updates_the_row_without_reading_the_same_turn_at_each_tick() {
        use vapor_proto::TaskState::{Idle, Working};
        let (mut state, working) = fixture();
        let mut panel = SummaryPanel::default();
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        complete_read(&mut panel, &mut state, &working, start, None);
        for n in 1..10 {
            let changed = next_read(&mut state, Working, 20 + n * 2);
            assert_eq!(state.selected_task().unwrap().updated_at_secs, 20 + n * 2);
            assert!(panel.request(&changed, at(n * 2)).is_none());
        }
        let later = next_read(&mut state, Working, 40);
        complete_read(&mut panel, &mut state, &later, at(20), None);
        let idle = next_read(&mut state, Idle, 40);
        assert!(panel.request(&idle, at(20)).is_some());
    }

    #[tokio::test]
    async fn older_host_only_receives_receipts_on_retry_and_rechecks_the_open_chapter() {
        let reply = retry_projection("station", &[], None).await;
        assert!(reply.is_none(), "a denial must discard the open chapter");
    }

    #[tokio::test]
    async fn previous_host_keeps_the_exact_trail_binding_and_only_loses_excerpts() {
        let reply =
            retry_projection("station", &[chapters::BOUND_SUMMARIES_FEATURE], Some(true)).await;
        assert!(matches!(reply, Some(Projection::All(_))));
    }

    #[tokio::test]
    async fn no_retry_on_different_host_or_host_that_already_knows_the_request() {
        let features = [
            chapters::BOUND_SUMMARIES_FEATURE,
            chapters::REPLY_EXCERPT_FEATURE,
        ];
        assert!(
            retry_projection("other", &features[..1], Some(false))
                .await
                .is_none()
        );
        assert!(
            retry_projection("station", &features, Some(false))
                .await
                .is_none()
        );
    }

    // spec[verify session.timeline.one-across-harnesses]
    #[tokio::test]
    async fn a_successful_compact_refresh_cannot_retain_a_withdrawn_earlier_chapter() {
        let result = retry_projection("station", &[chapters::TIMELINE_FEATURE], None).await;
        let Some(Projection::Timeline(rows, query, reply)) = result else {
            panic!("the chapter must be rechecked")
        };
        assert_eq!(rows.host_id, "station");
        assert_eq!(query.expand, Some(1));
        assert!(reply.is_null());
    }

    async fn retry_projection(
        host: &str,
        features: &[&str],
        bound_retry: Option<bool>,
    ) -> Option<Projection> {
        use serde_json::json;
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        let home = tempfile::tempdir().unwrap();
        let token = crate::client::local_token_path(home.path());
        std::fs::create_dir_all(token.parent().unwrap()).unwrap();
        std::fs::write(token, "fixture-person").unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client =
            VaporClient::new(&format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
        let mut query = fixture().1.query;
        let pass =
            json!({"task_id":"other","session_id":"mission-00000000000000000000000000000001"});
        query
            .tasks
            .push(serde_json::from_value(pass.clone()).unwrap());
        let timeline = features.contains(&chapters::TIMELINE_FEATURE);
        let detail = ChapterQuery {
            host_id: "station".into(),
            task_id: "task".into(),
            session_id: Some("wrapper".into()),
            expand: timeline.then_some(1),
            completion_only: false,
            timeline: timeline.then(|| "codex:be091036101ef54cb90cfb22".into()),
            earlier: timeline.then(|| "claude:82ad9c90e8efc1122ff0194a".into()),
        };
        let mut meta = json!({"host":host,"features":[
            {"name":chapters::FEATURE},{"name":chapters::SUMMARIES_FEATURE}
        ]});
        for name in features {
            meta["features"]
                .as_array_mut()
                .unwrap()
                .push(json!({"name":name}));
        }
        let batches = "POST /v1/history/session-summaries ";
        let mut steps = vec![
            (batches, 422, json!({}), Some(json!(query))),
            ("GET /v2/meta ", 200, meta, None),
        ];
        let empty = json!({"host_id":"station","sessions":[]});
        match bound_retry {
            Some(true) => {
                let mut next = query.clone();
                next.tasks[0].reply_excerpt = false;
                steps.push((batches, 200, empty, Some(json!(next))));
            }
            Some(false) => {}
            None if timeline => {
                steps = vec![
                    (batches, 200, empty, Some(json!(query))),
                    ("GET /v1/history/chapters?", 403, json!({}), None),
                ];
            }
            None => steps.extend([
                (
                    batches,
                    200,
                    empty,
                    Some(json!({"host_id":"station","tasks":[pass]})),
                ),
                ("GET /v1/history/chapters?", 403, json!({}), None),
            ]),
        }
        let responder = async move {
            for (prefix, status, reply, body) in steps {
                let (stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                    .await
                    .expect("missing request")
                    .unwrap();
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                assert!(line.starts_with(prefix));
                if timeline && prefix.starts_with("GET") {
                    assert!(
                        line.contains("timeline=codex:be091036101ef54cb90cfb22"),
                        "{line}"
                    );
                    assert!(
                        line.contains("earlier=claude:82ad9c90e8efc1122ff0194a"),
                        "{line}"
                    );
                    assert!(line.contains("expand=1"));
                }
                let mut len = 0usize;
                loop {
                    line.clear();
                    assert!(stream.read_line(&mut line).await.unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                        len = n.trim().parse().unwrap();
                    }
                }
                let mut bytes = vec![0; len];
                stream.read_exact(&mut bytes).await.unwrap();
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&bytes).ok(),
                    body
                );
                let response = format!(
                    "HTTP/1.1 {status} Mock\r\nContent-Length: {}\r\n\r\n{reply}",
                    reply.to_string().len()
                );
                stream
                    .get_mut()
                    .write_all(response.as_bytes())
                    .await
                    .unwrap();
            }
        };
        let request = read_projection(&client, home.path(), query.clone(), Some(Arc::new(detail)));
        let ((), reply) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(responder, request)
        })
        .await
        .unwrap();
        reply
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

    // spec[verify session.timeline.chapter-reader]
    #[test]
    fn a_denied_read_does_not_leave_a_replacement_session_blank() {
        let (mut state, first) = fixture();
        let mut panel = SummaryPanel::default();
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let select = |state: &mut TuiState, wrapper: &str| {
            let mut task = state.selected_task().unwrap().clone();
            task.session_id = Some(vapor_proto::SessionId(wrapper.into()));
            state.update_tasks(vec![task]);
            state.summary_query("station", &["task".into()]).unwrap()
        };
        panel.request(&first, start).unwrap().send(None).unwrap();
        panel.collect_at(&mut state, start);
        let second = select(&mut state, "second");
        let read = panel.request(&second, at(1)).expect("fresh session");
        read.send(None).unwrap();
        panel.collect_at(&mut state, at(1));
        let first = select(&mut state, "wrapper");
        assert!(panel.request(&first, at(2)).is_none());
        let second = select(&mut state, "second");
        assert!(panel.request(&second, at(20)).is_none());
        let first = select(&mut state, "wrapper");
        complete_read(&mut panel, &mut state, &first, at(20), Some(1));
        let second = select(&mut state, "second");
        assert!(panel.request(&second, at(21)).is_some());
    }

    #[test]
    fn the_same_wrapper_at_a_different_host_gets_its_own_summary() {
        let (mut state, first) = fixture();
        let mut panel = SummaryPanel::default();
        let start = Instant::now();
        panel.request(&first, start).unwrap().send(None).unwrap();
        panel.collect_at(&mut state, start);
        let mut task = state.selected_task().unwrap().clone();
        task.host_id = Some(vapor_proto::HostId("studio".into()));
        state.update_tasks(vec![task]);
        let second = state.summary_query("studio", &["task".into()]).unwrap();
        assert_eq!(first.query.tasks, second.query.tasks);
        let mut rows = visible_turn(Some(1));
        rows.host_id = "studio".into();
        assert!(second.query.accepts(&rows));
        panel
            .request(&second, start)
            .unwrap()
            .send(Some(Projection::All(rows)))
            .unwrap();
        panel.collect_at(&mut state, start);
        assert!(panel.last.is_some_and(|(read, _)| read == second));
    }

    #[test]
    fn a_host_outage_keeps_only_recent_denials() {
        let (mut state, first) = fixture();
        let mut panel = SummaryPanel::default();
        let start = Instant::now();
        for index in 0..=chapters::MAX_SESSION_SUMMARIES {
            let (mut fresh, _) = fixture();
            let mut task = fresh.selected_task().unwrap().clone();
            task.id = index.to_string();
            fresh.update_tasks(vec![task]);
            let read = fresh
                .summary_query("station", &[index.to_string()])
                .unwrap();
            panel.request(&read, start).unwrap().send(None).unwrap();
            panel.collect_at(&mut fresh, start);
        }
        assert_eq!(panel.denied.len(), chapters::MAX_SESSION_SUMMARIES);
        assert_eq!(panel.denied[0].0.tasks[0].task_id, "1");
        complete_read(&mut panel, &mut state, &first, start, Some(1));
        assert!(panel.request(&first, start + REFRESH).is_some());
        assert!(panel.denied.is_empty());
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
                "trail_session_id":"codex:22635b11502532f4bbc60355",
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
                .send(Some(Projection::All(preview.clone())))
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
