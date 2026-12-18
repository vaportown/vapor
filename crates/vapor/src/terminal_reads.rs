// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keep daemon waits off the terminal thread. Only the terminal may change
//! selection, install a page, or assign an image slot.

mod activity;

use crate::{VaporClient, surface_session::FeedStatus};
use std::collections::BTreeMap;
use tokio::{runtime::Handle, sync::oneshot};
use vapor_proto::{
    AccountId, HostId, PluginInfo, PoolSnapshot, TaskRecord, ViewNode, WorkspacePage,
};
use vapor_tui::{
    TuiState,
    app::{PROBING_POOL, SessionIcon, SessionSlotRead, workspace_read::Destination},
};

type Result<T> = std::result::Result<T, String>;

struct Read<T>(Option<oneshot::Receiver<Result<T>>>);

impl<T> Default for Read<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T: Send + 'static> Read<T> {
    fn start(
        &mut self,
        state: &TuiState,
        handle: &Handle,
        work: impl Future<Output = Result<T>> + Send + 'static,
    ) {
        // No unbounded work queue. Replacing the receiver also stops the old
        // read. A reply that won that race can only go to its own receiver.
        let (mut tx, rx) = oneshot::channel();
        self.0 = Some(rx);
        let notice = state.pending_reply();
        crate::client::spawn_session_task(handle, async move {
            tokio::select! {
                biased;
                _ = tx.closed() => {}
                answer = work => { let _ = tx.send(answer); }
            }
            drop(notice);
        });
    }

    fn take(&mut self) -> Option<Result<T>> {
        use oneshot::error::TryRecvError;
        let answer = match self.0.as_mut()?.try_recv() {
            Ok(value) => value,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Closed) => Err("The request was interrupted.".into()),
        };
        self.0 = None;
        Some(answer)
    }
}

enum Panel {
    Document(ViewNode),
    Catalog(Result<Vec<WorkspacePage>>, Vec<PluginInfo>),
}

type Slots = BTreeMap<String, BTreeMap<String, ViewNode>>;

#[derive(PartialEq)]
pub(crate) enum RexLink {
    Reset(String),
    AppDocs(&'static str),
}

impl RexLink {
    fn url(&self) -> &str {
        match self {
            Self::Reset(url) => url,
            Self::AppDocs(url) => url,
        }
    }

    fn account(&self, state: &TuiState) -> Option<(AccountId, Option<HostId>)> {
        match self {
            Self::Reset(_) => state.selected_account_record().map(|row| {
                (
                    row.id.clone(),
                    row.host_id.as_ref().or(row.pinned_host.as_ref()).cloned(),
                )
            }),
            Self::AppDocs(_) => None,
        }
    }

    fn message(&self, result: Result<()>) -> Option<String> {
        match (self, result) {
            (Self::Reset(url), Ok(())) => Some(format!("Opened reset URL via Rex: {url}")),
            (Self::Reset(_), Err(err)) => Some(format!("Open URL failed: {err}")),
            (Self::AppDocs(_), Ok(())) => None,
            // spec[impl app.panel.discovery]
            (Self::AppDocs(url), Err(_)) => Some((*url).into()),
        }
    }
}

struct Opening {
    link: RexLink,
    account: Option<(AccountId, Option<HostId>)>,
    notice: Option<String>,
    reply: Read<()>,
}

#[derive(Default)]
pub(crate) struct TerminalReads {
    opening: Option<Opening>,
    activity: activity::Activity,
    tasks: Read<Vec<TaskRecord>>,
    snapshot: Read<PoolSnapshot>,
    probe: Read<PoolSnapshot>,
    probe_on_feed: bool,
    slots: Option<(SessionSlotRead, Read<Slots>)>,
    requested_rows: bool,
    icons: Vec<(String, Read<Option<SessionIcon>>)>,
    remaining: Vec<String>,
    last_icon: Option<String>,
    panel: Option<(Destination, Read<Panel>)>,
}

impl TerminalReads {
    pub(crate) fn open_link(&mut self, state: &mut TuiState, handle: &Handle, link: RexLink) {
        // Never queue a second open. The first one may already have reached Rex.
        let account = link.account(state);
        if let Some(pending) = &self.opening {
            if pending.link != link || pending.account != account {
                state.status_message = link.message(Err("Rex is opening another link.".into()));
            }
            return;
        }
        if matches!(link, RexLink::AppDocs(_)) {
            state.status_message = Some("Opening app documentation.".into());
        }
        let url = link.url().to_owned();
        let mut reply = Read::default();
        reply.start(state, handle, async move {
            crate::rex::open_terminal_link(&url).await
        });
        self.opening = Some(Opening {
            link,
            account,
            notice: state.status_message.clone(),
            reply,
        });
    }

    fn collect_link(&mut self, state: &mut TuiState) {
        let Some(pending) = &mut self.opening else {
            return;
        };
        let Some(result) = pending.reply.take() else {
            return;
        };
        if state.status_message == pending.notice {
            let current = match pending.link {
                RexLink::Reset(_) => pending.account == pending.link.account(state),
                RexLink::AppDocs(_) => state.choosing_app(),
            };
            state.status_message = if current {
                pending.link.message(result)
            } else {
                None
            };
        }
        self.opening = None;
    }

    pub(crate) fn activity(&mut self, state: &mut TuiState, host: &str, handle: &Handle) {
        self.activity.start(state, host, handle);
    }

    /// Reads started before a launch cannot describe the newly selected row
    /// or its pool lease, even if a reply is already in the mailbox.
    pub(crate) fn after_launch(&mut self) {
        self.tasks = Read::default();
        self.snapshot = Read::default();
        self.probe = Read::default();
    }

    pub(crate) fn refresh(
        &mut self,
        state: &TuiState,
        client: &VaporClient,
        handle: &Handle,
        have_snapshot: bool,
    ) {
        if self.tasks.0.is_none() {
            let client = client.clone();
            self.tasks
                .start(state, handle, async move { client.list_tasks().await });
        }
        if !have_snapshot && self.snapshot.0.is_none() && self.probe.0.is_none() {
            let client = client.clone();
            self.snapshot
                .start(state, handle, async move { client.snapshot().await });
        }
    }

    pub(crate) fn probe(
        &mut self,
        state: &TuiState,
        client: &VaporClient,
        handle: &Handle,
        status: FeedStatus,
    ) {
        if self.probe.0.is_some() {
            return;
        }
        // An older fallback response must never replace the probe's snapshot.
        self.snapshot = Read::default();
        self.probe_on_feed = status == FeedStatus::Active;
        let client = client.clone();
        self.probe
            .start(state, handle, async move { client.probe().await });
    }

    pub(crate) fn visuals(
        &mut self,
        state: &TuiState,
        client: &VaporClient,
        handle: &Handle,
        host: Option<&str>,
        mut ids: Vec<String>,
        periodic: bool,
    ) {
        ids.sort_unstable();
        let request = state.session_slot_read(host, &ids);
        if self
            .slots
            .as_ref()
            .is_some_and(|(pending, read)| pending == &request && (!periodic || read.0.is_some()))
        {
            return;
        }
        let client = client.clone();
        let host = host.map(str::to_owned);
        // Show the first rows immediately. A run of arrow keys should issue
        // one follow-up read, without waiting for the next two-second tick.
        let settling = self.requested_rows && !periodic;
        self.requested_rows |= !ids.is_empty();
        let mut read = Read::default();
        read.start(state, handle, async move {
            if settling {
                tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            }
            client.session_slots_for(host.as_deref(), &ids).await
        });
        self.slots = Some((request, read));
    }

    pub(crate) fn icons(
        &mut self,
        state: &TuiState,
        client: &VaporClient,
        handle: &Handle,
        mut shas: Vec<String>,
    ) {
        // Keep shared requests alive when the viewport moves. Stop stale
        // work before reserving one of the four slots for a new image.
        self.icons.retain(|(key, _)| shas.contains(key));
        // Resume after the last read actually started. Missing blobs near
        // the top must not consume every refresh, but may recover later.
        if let Some(last) = self.last_icon.as_ref()
            && let Some(index) = shas.iter().position(|key| key == last)
        {
            shas.rotate_left(index + 1);
        }
        shas.retain(|key| !self.icons.iter().any(|(active, _)| active == key));
        shas.truncate(8 - self.icons.len());
        shas.reverse();
        self.remaining = shas;
        self.next_icons(state, client, handle);
    }

    fn next_icons(&mut self, state: &TuiState, client: &VaporClient, handle: &Handle) {
        while self.icons.len() < 4 {
            let Some(sha) = self.remaining.pop() else {
                break;
            };
            self.last_icon = Some(sha.clone());
            let client = client.clone();
            let mut image = Read::default();
            let key = sha.clone();
            image.start(state, handle, async move {
                let png = client.session_icon(&sha).await?;
                Ok(SessionIcon::prepare(sha, &png))
            });
            self.icons.push((key, image));
        }
    }

    pub(crate) fn open(
        &mut self,
        target: Destination,
        state: &TuiState,
        client: &VaporClient,
        handle: &Handle,
    ) {
        // A new navigation can revisit the same destination before the
        // terminal collects replies. Only its own response may be applied.
        let client = client.clone();
        let request = target.clone();
        let mut read = Read::default();
        read.start(state, handle, async move {
            match request {
                Destination::Forum {
                    project,
                    thread,
                    cursor,
                } => client
                    .forum_page_at(&project, thread.as_deref(), cursor.as_ref())
                    .await
                    .map(Panel::Document),
                Destination::Catalog(host) => {
                    let (pages, hooks) = tokio::join!(
                        client.workspace_pages(host.as_deref()),
                        client.list_plugins()
                    );
                    Ok(Panel::Catalog(pages, hooks.unwrap_or_default()))
                }
                Destination::Page(host, page) => client
                    .workspace_page(&page, host.as_deref())
                    .await
                    .map(Panel::Document),
            }
        });
        self.panel = Some((target, read));
    }

    fn collect_panel(&mut self, state: &mut TuiState, client: &VaporClient) {
        let Some((target, read)) = &mut self.panel else {
            return;
        };
        if !target.current(state) {
            target.clear_loading(state);
            self.panel = None;
            return;
        }
        let Some(reply) = read.take() else { return };
        target.clear_loading(state);
        if let Err(error) = &reply {
            state.status_message = Some(error.clone());
        }
        match (target, reply) {
            (Destination::Forum { .. }, Ok(Panel::Document(page))) => {
                state.set_forum_page(Some(page))
            }
            (Destination::Forum { .. }, _) => state.set_forum_page(None),
            (Destination::Catalog(_), Ok(Panel::Catalog(pages, plugins))) => {
                state.plugins = plugins;
                if let Err(error) = &pages {
                    state.status_message = Some(error.clone());
                }
                let pages = pages.unwrap_or_default();
                state.page_selection = state.page_selection.min(pages.len().saturating_sub(1));
                state.workspace_pages = pages;
            }
            (Destination::Catalog(_), _) => state.page_selection = 0,
            (Destination::Page(host, page), Ok(Panel::Document(node))) => {
                state.page_link = client.native_page_link(page, host.as_deref());
                state.workspace_page = Some((page.clone(), node));
                state.page_scroll.set(0);
            }
            (Destination::Page(..), _) => state.workspace_page = None,
        }
        self.panel = None;
    }

    /// Return true only for a successful, explicitly requested probe.
    pub(crate) fn collect(
        &mut self,
        state: &mut TuiState,
        client: &VaporClient,
        handle: &Handle,
        status: FeedStatus,
    ) -> bool {
        self.activity.collect(state, status == FeedStatus::Active);
        if status == FeedStatus::Denied {
            if let Some(pending) = &self.opening
                && state.status_message == pending.notice
            {
                state.status_message = None;
            }
            *self = Self::default();
            return false;
        }
        if let Some(tasks) = self.tasks.take() {
            match tasks {
                Ok(rows) => state.update_tasks(rows),
                Err(err) if state.status_message.is_none() => state.status_message = Some(err),
                Err(_) => {}
            }
        }
        if let Some(Ok(snapshot)) = self.snapshot.take() {
            state.update_snapshot(snapshot);
        }
        if let Some((request, read)) = &mut self.slots
            && let Some(values) = read.take()
            && !state.finish_session_slots(request, values.unwrap_or_default())
        {
            self.slots = None;
        }
        if state.showing_sessions() {
            self.icons.retain_mut(|(_, read)| {
                let Some(answer) = read.take() else {
                    return true;
                };
                if let Ok(Some(image)) = answer {
                    state.cache_prepared_icon(image);
                }
                false
            });
            if !state.voice.recording() {
                self.next_icons(state, client, handle);
            }
        } else {
            self.icons.clear();
            self.remaining.clear();
            self.last_icon = None;
        }
        self.collect_link(state);
        self.collect_panel(state, client);
        let probing = state.status_message.as_deref() == Some(PROBING_POOL);
        match self.probe.take() {
            Some(Ok(snapshot)) => {
                // The feed may have applied events after the probe sampled
                // the pool. Refresh through it without replacing those events.
                if status == FeedStatus::Unavailable && !self.probe_on_feed {
                    state.update_snapshot(snapshot);
                }
                if probing {
                    state.status_message = Some("Pool probe complete.".into());
                }
                true
            }
            Some(Err(err)) => {
                if probing {
                    state.status_message = Some(format!("Probe failed: {err}"));
                }
                false
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::timeout;

    fn state() -> TuiState {
        TuiState::new(
            Default::default(),
            vapor_tui::GraphicsMode::UnicodeTruecolor,
            "",
            "",
        )
    }

    fn completed<T>(answer: Result<T>) -> Read<T> {
        let (tx, rx) = oneshot::channel();
        assert!(tx.send(answer).is_ok());
        Read(Some(rx))
    }

    // spec[verify app.panel.discovery]
    #[test]
    fn links_keep_the_requested_url_and_offer_docs_when_rex_fails() {
        let docs = RexLink::AppDocs("https://example.invalid/docs");
        assert_eq!(
            docs.message(Err("offline".into())).as_deref(),
            Some(docs.url())
        );
        assert_eq!(docs.message(Ok(())), None);
        let reset = RexLink::Reset("https://example.invalid/reset".into());
        assert!(reset.message(Ok(())).unwrap().contains(reset.url()));
        assert!(
            reset
                .message(Err("offline".into()))
                .unwrap()
                .contains("offline")
        );
    }

    #[test]
    fn finished_links_cannot_replace_newer_notices_or_follow_a_removed_target() {
        let mut state = state();
        let mut reads = TerminalReads::default();
        for (link, account, newer) in [
            (RexLink::AppDocs("docs"), None, None),
            (
                RexLink::Reset("old".into()),
                Some((AccountId("gone".into()), None)),
                None,
            ),
            (RexLink::Reset("old".into()), None, Some("Draft saved")),
        ] {
            let notice = Some("Opening".to_owned());
            state.status_message = newer.map(str::to_owned).or_else(|| notice.clone());
            reads.opening = Some(Opening {
                link,
                account,
                notice,
                reply: completed(Err("offline".into())),
            });
            reads.collect_link(&mut state);
            assert!(reads.opening.is_none());
            assert_eq!(state.status_message.as_deref(), newer);
        }
    }

    #[tokio::test]
    async fn replacing_a_read_stops_the_old_work_and_delivers_only_the_new_result() {
        let mut read = Read::default();
        let state = state();
        let handle = Handle::current();
        let (mut old, blocked) = oneshot::channel::<()>();
        let (started, start) = oneshot::channel();
        read.start(&state, &handle, async move {
            started.send(()).unwrap();
            let _ = blocked.await;
            Ok(1)
        });
        timeout(Duration::from_secs(2), start)
            .await
            .unwrap()
            .unwrap();
        assert!(read.take().is_none());
        read.start(&state, &handle, async { Ok(2) });
        timeout(Duration::from_secs(2), old.closed()).await.unwrap();
        let answer = timeout(Duration::from_secs(2), async {
            loop {
                if let Some(value) = read.take() {
                    break value;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(answer, Ok(2));
        assert!(read.take().is_none());
    }

    // spec[verify summary.media.render]
    #[tokio::test]
    async fn missing_icons_rotate_on_refresh_without_interrupting_visible_reads() {
        let client = VaporClient::new("http://127.0.0.1:1", None).unwrap();
        let handle = Handle::current();
        let mut state = state();
        state.workspace = serde_json::from_str(r#""sessions""#).unwrap();
        state.graphics_mode = vapor_tui::GraphicsMode::KittyGraphics;
        let mut reads = TerminalReads::default();
        let visible = || (1..=9).map(|i| i.to_string()).collect();
        reads.icons(&state, &client, &handle, visible());
        // Finish both waves as misses before the next viewport refresh.
        for first in ["1", "5"] {
            assert_eq!(reads.icons.len(), 4);
            assert_eq!(reads.icons[0].0, first);
            for (_, read) in &mut reads.icons {
                *read = completed(Err(String::new()));
            }
            reads.collect(&mut state, &client, &handle, FeedStatus::Active);
        }
        assert!(reads.icons.is_empty() && reads.remaining.is_empty());
        reads.icons(&state, &client, &handle, visible());
        assert_eq!(reads.icons[0].0, "9");
        assert_eq!(reads.icons[1].0, "1"); // Retry earlier misses too.
        let (slow, rx) = oneshot::channel();
        reads.icons[0].1 = Read(Some(rx));
        for _ in 0..3 {
            reads.icons(&state, &client, &handle, visible());
            assert!(!slow.is_closed());
            assert_eq!((reads.icons.len(), reads.remaining.len()), (4, 4));
        }
        reads.icons(&state, &client, &handle, vec!["10".into()]);
        assert!(slow.is_closed());
        assert_eq!(reads.icons[0].0, "10");
        assert!(reads.remaining.is_empty());
    }

    #[tokio::test]
    async fn new_viewport_preserves_shared_icons_and_cancels_stale_ones() {
        let client = VaporClient::new("http://127.0.0.1:1", None).unwrap();
        let handle = Handle::current();
        let state = state();
        let (obsolete, old) = oneshot::channel();
        let (shared, keep) = oneshot::channel();
        let mut reads = TerminalReads {
            icons: vec![
                ("obsolete".into(), Read(Some(old))),
                ("shared".into(), Read(Some(keep))),
            ],
            remaining: vec!["unused".into()],
            ..Default::default()
        };
        reads.icons(
            &state,
            &client,
            &handle,
            std::iter::once("shared".into())
                .chain((1..10).map(|i| i.to_string()))
                .collect(),
        );
        assert!(obsolete.is_closed());
        assert!(!shared.is_closed());
        assert_eq!(reads.icons.len(), 4);
        assert_eq!(reads.remaining, ["7", "6", "5", "4"]);
        assert_eq!(reads.icons[1].0, "1");
        reads.icons(&state, &client, &handle, vec![]);
        assert!(shared.is_closed());
        assert!(reads.icons.is_empty() && reads.remaining.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn slots_coalesce_motion_and_periodic_checks_but_follow_a_new_host() {
        let client = VaporClient::new("http://127.0.0.1:1", None).unwrap();
        let handle = Handle::current();
        let state = state();
        let (previous, rx) = oneshot::channel();
        let batch = state.session_slot_read(Some("first"), &[]);
        let mut reads = TerminalReads {
            slots: Some((batch, Read(Some(rx)))),
            requested_rows: true,
            ..Default::default()
        };
        for periodic in [false, true] {
            reads.visuals(&state, &client, &handle, Some("first"), vec![], periodic);
            assert!(!previous.is_closed());
        }
        reads.visuals(&state, &client, &handle, Some("second"), vec![], false);
        assert!(previous.is_closed());
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(40)).await;
        assert!(reads.slots.as_mut().unwrap().1.take().is_none());
    }

    #[tokio::test]
    async fn an_old_fallback_list_cannot_retire_a_just_launched_session() {
        let client = VaporClient::new("http://127.0.0.1:1", None).unwrap();
        let mut state = state();
        let mut reads = TerminalReads {
            tasks: completed(Ok(vec![])),
            snapshot: completed(Ok(PoolSnapshot::default())),
            ..Default::default()
        };
        state.accept_task(
            serde_json::from_value(serde_json::json!({
                "id":"new", "title":"Review", "state":"working", "provider":"codex",
                "prompt":"Review.", "project":"App", "cwd":"/sample", "rex_session":"first",
                "headline":"Reading files", "created_at_secs":10, "updated_at_secs":10
            }))
            .unwrap(),
        );
        state.update_snapshot(PoolSnapshot {
            generated_at_secs: 10,
            ..Default::default()
        });
        reads.after_launch();
        reads.collect(
            &mut state,
            &client,
            &Handle::current(),
            FeedStatus::Unavailable,
        );
        assert_eq!(state.selected_task().map(|t| t.id.as_str()), Some("new"));
        assert_eq!(state.snapshot.generated_at_secs, 10);
    }

    #[tokio::test]
    async fn a_slow_probe_never_replaces_a_live_pool() {
        let client = VaporClient::new("http://127.0.0.1:1", None).unwrap();
        for (started_live, status, expected) in [
            (true, FeedStatus::Active, 42),
            (true, FeedStatus::Unavailable, 42),
            (false, FeedStatus::Unavailable, 41),
        ] {
            let mut state = state();
            let mut reads = TerminalReads {
                probe: completed(Ok(PoolSnapshot {
                    generated_at_secs: 41,
                    ..Default::default()
                })),
                probe_on_feed: started_live,
                ..Default::default()
            };
            state.update_snapshot(PoolSnapshot {
                generated_at_secs: 42,
                ..Default::default()
            });
            assert!(reads.collect(&mut state, &client, &Handle::current(), status));
            assert_eq!(state.snapshot.generated_at_secs, expected);
        }
    }

    #[tokio::test]
    async fn a_pending_probe_runs_once_and_cannot_overwrite_a_newer_message() {
        let client = VaporClient::new("http://127.0.0.1:1", None).unwrap();
        let handle = Handle::current();
        let mut state = state();
        let mut reads = TerminalReads {
            probe: completed(Ok(PoolSnapshot::default())),
            ..Default::default()
        };
        reads.probe(&state, &client, &handle, FeedStatus::Unavailable);
        state.status_message = Some("Draft saved".into());
        assert!(reads.collect(&mut state, &client, &handle, FeedStatus::Unavailable));
        assert!(!reads.collect(&mut state, &client, &handle, FeedStatus::Unavailable));
        assert_eq!(state.status_message.as_deref(), Some("Draft saved"));
    }

    #[tokio::test]
    async fn losing_access_discards_even_already_completed_reads() {
        let client = VaporClient::new("http://127.0.0.1:1", None).unwrap();
        let handle = Handle::current();
        let mut state = state();
        state.status_message = Some("Opening".into());
        let mut reads = TerminalReads {
            opening: Some(Opening {
                link: RexLink::AppDocs("docs"),
                account: None,
                notice: state.status_message.clone(),
                reply: completed(Err("offline".into())),
            }),
            tasks: completed(Err("stale".into())),
            probe: completed(Ok(PoolSnapshot::default())),
            ..Default::default()
        };
        assert!(!reads.collect(&mut state, &client, &handle, FeedStatus::Denied));
        assert!(!reads.collect(&mut state, &client, &handle, FeedStatus::Unavailable));
        assert!(state.status_message.is_none());
    }
}
