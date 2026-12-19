// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! TUI state model, pane navigation, and keybinding actions.

pub mod activity;
pub(crate) mod chapters;
pub(crate) mod guide;
pub mod kept;
pub mod marks;
pub(crate) mod mission;
pub mod mission_chat;
pub(crate) mod mission_jump;
mod navigation;
pub mod original;
pub mod panel;
pub mod passes;
pub mod reply;
pub mod work_list;
pub mod workspace_read;

pub const PROBING_POOL: &str = "Probing pool usage...";

use crossterm::event::{KeyCode, KeyModifiers};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use vapor_app_core::{
    InputMode, KeyIntent, KeyStroke, SessionBrowser, SessionPresentation, WorkspaceTab,
    resolve_key_intent,
};
use vapor_core::rank_accounts;
use vapor_proto::chapters::{
    MAX_SESSION_SUMMARIES, SessionSelection, SessionSummaries, SessionSummary, SessionSummaryQuery,
};
use vapor_proto::{
    AccountReadiness, AccountRecord, HostId, PoolSnapshot, ProviderKind, UsageSnapshot,
};
use vapor_proto::{ForumPageCursor, PluginInfo, TaskRecord, ViewNode, ViewportClass};

use crate::graphics::{GraphicsMode, KittyImage};
use crate::scroll::{self, Pane};

/// Currently focused pane in the Vapor TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivePane {
    Pool,
    Sessions,
}

/// Side-effecting user action emitted by key handling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TuiAction {
    /// Request an immediate quota probe across the pool.
    ProbeNow,
    ReadChapters,
    LoadForum,
    LoadMissions,
    MissionHistory {
        id: String,
        host: String,
    },
    NextMissions,
    PreviousMissions,
    SetupMission,
    PrepareMission,
    CreateMission,
    Kept(std::sync::Arc<kept::Request>),
    MissionControl {
        id: String,
        host: String,
        revision: u64,
        action: vapor_proto::missions::MissionAction,
    },
    LoadIcons(Vec<String>),
    LoadVisuals(VisibleSessions),
    /// Update summaries immediately. Let visuals follow the settled viewport.
    LoadSummaries(VisibleSessions),
    OpenInRex(Box<TaskRecord>),
    SessionMark(std::sync::Arc<marks::Request>),
    LoadPlugins,
    OpenWorkspacePage(vapor_proto::WorkspacePage),
    Dispatch(String),
    SessionInput(std::sync::Arc<reply::InputRequest>),
    ReadOriginal(std::sync::Arc<vapor_proto::chapters::TurnQuery>),
    OpenPanelDocs,
    MissionChat(std::sync::Arc<mission_chat::Question>),
    MissionEdit(std::sync::Arc<vapor_proto::missions::edit::Request>),
    ReadAttachment {
        request: std::sync::Arc<vapor_proto::chapters::AttachmentQuery>,
        save: bool,
    },
    /// Open the earned-reset claim URL for the selected account.
    OpenResetUrl(String),
}

// Each result belongs to the submitted revision. Edits, including undo, can
// produce the same words without being the same submission.
#[derive(Debug, Clone, Default)]
enum Dispatch {
    #[default]
    Idle,
    Sending(u64),
    Unconfirmed(u64),
    Rejected(u64, String),
}

const SENDING: &str = "Sending";
const CHECK_REX: &str = "May have started. Check Rex.";

/// Complete state for the interactive Vapor TUI.
#[derive(Debug, Clone)]
pub struct TuiState {
    activity: activity::Activity,
    pub(crate) replies: crate::replies::Replies,
    pub(crate) apps_directory: Option<std::path::PathBuf>,
    pub(crate) apps: Option<crate::local_apps::AppsPage>,
    pub(crate) apps_worker: crate::local_apps::Worker,
    pub snapshot: PoolSnapshot,
    pool_anchor: Option<Instant>,
    pool_age_secs: u64,
    pub(crate) keep_awake: Option<crate::keep_awake::Status>,
    pub(crate) keep_awake_request: Option<bool>,
    pub workspace: WorkspaceTab,
    pub editor: InputMode,
    pub draft: String,
    dispatch: Dispatch,
    closed_prompt: Option<String>,
    pub(crate) composer: crate::compose::ComposerEdit,
    pub(crate) external_editor_requested: bool,
    pub(crate) composer_width: std::cell::Cell<u16>,
    pub detail_open: bool,
    // Keep a preferred column while traversing short rows within one layout.
    grid_column: Option<(usize, usize)>,
    allow_session_input: bool,
    reply: reply::Reply,
    other_replies: Vec<reply::Reply>,
    chat: mission_chat::Chat,
    other_chats: Vec<mission_chat::Chat>,
    original: Option<original::Original>,
    panel: panel::Shared,
    pub(crate) chapters: Option<Box<chapters::Reader>>,
    pub(crate) detail_reader: crate::session_detail::Reader,
    forum_project: String,
    forum: Option<ViewNode>,
    pub(crate) forum_view: Option<crate::forum_thread::ThreadView>,
    pub(crate) workflows: Option<crate::workflow_view::LinkedWorkflows>,
    pub forum_thread: Option<String>,
    forum_cursors: Vec<ForumPageCursor>,
    forum_return_end: bool,
    forum_return_id: Option<String>,
    // Only the title's row survives while the index is unloaded.
    forum_return_row: Option<usize>,
    pub forum_selection: usize,
    pub(crate) forum_index: crate::workspace::ForumIndexScroll,
    pub(crate) manual_missions: bool,
    pub(crate) kept: kept::State,
    pub(crate) work: work_list::List,
    pub(crate) returning_to_prompt: std::cell::Cell<bool>,
    pub(crate) mission_review: Option<Box<mission::Review>>,
    pub missions: Vec<vapor_proto::missions::Mission>,
    pub mission_selection: usize,
    pub mission_detail: bool,
    pub(crate) mission_reading: crate::document::MissionReading,
    pub mission_history: passes::History,
    pub mission_notice: Option<String>,
    pub mission_cursors: Vec<String>,
    pub mission_has_next: bool,
    pub plugins: Vec<PluginInfo>,
    pub workspace_pages: Vec<vapor_proto::WorkspacePage>,
    pub workspace_page: Option<(vapor_proto::WorkspacePage, ViewNode)>,
    pub page_host: Option<String>,
    pub page_link: Option<String>,
    pub terminal_links: bool,
    pub(crate) frame: std::cell::RefCell<crate::pointer::FrameCtx>,
    pub(crate) guide: Option<Box<guide::Guide>>,
    pub(crate) returning_from_guide: std::cell::Cell<bool>,
    pub(crate) lists: scroll::Lists,
    pub(crate) hover: Option<crate::pointer::WidgetId>,
    pub(crate) drag: Option<scroll::Drag>,
    pub(crate) lifecycle_focused: bool,
    pub(crate) lifecycle_selection: usize,
    pub page_selection: usize,
    pub page_scroll: std::cell::Cell<usize>,
    pub(crate) tasks: Vec<TaskRecord>,
    // Person-only text stays out of shared task records, slots, and plugin inputs.
    last_visible: VisibleSessions,
    check_icons: bool,
    summaries: Option<SessionSummaries>,
    summary_sources: Vec<SessionSource>,
    requested_replies: [bool; MAX_SESSION_SUMMARIES],
    summary_generation: u64,
    pub(crate) summary_phase: Option<usize>,
    browser: SessionBrowser,
    pub sessions: SessionPresentation,
    slots: BTreeMap<String, (SessionSource, SlotValues)>,
    draft_slots: SlotValues,
    pub(crate) menu_selection: usize,
    grid: marks::Grid,
    pub(crate) icons: std::collections::HashMap<String, KittyImage>,
    pub(crate) gauge: std::cell::RefCell<Option<(u16, KittyImage)>>,
    pub active_pane: ActivePane,
    pub selected_account: usize,
    pub selected_session: usize,
    pub(crate) canvas: std::cell::RefCell<crate::canvas::CanvasCache>,
    pub graphics_mode: GraphicsMode,
    /// Use the terminal's own text and background colors, even under an explicit Kitty overlay.
    pub no_color: bool,
    pub rex_summary: String,
    pub daemon_label: String,
    pub rex_focus_available: bool,
    pub(crate) opencode: crate::OpenCodeLaunch,
    pub status_message: Option<String>,
    pub should_quit: bool,
    /// The run's `/voice` setting and the open recording, if any.
    pub voice: crate::voice::Voice,
}

type SlotValues = BTreeMap<String, ViewNode>;

/// A delayed visual must still belong to the session that requested it.
#[derive(PartialEq, Eq)]
pub struct SessionSlotRead {
    host: Option<String>,
    sources: Vec<SessionSource>,
    visible: VisibleSessions,
}

const SESSION_ICON_CAPACITY: usize = 128;

/// The daemon bytes never reach the terminal. Verify the address, bound
/// dimensions, and re-encode the pixels before returning to the input loop.
pub struct SessionIcon(String, KittyImage);

impl SessionIcon {
    pub fn prepare(sha: String, png: &[u8]) -> Option<Self> {
        use sha2::{Digest, Sha256};
        if png.len() > 128 * 1024
            || png.len() < 24
            || !png.starts_with(b"\x89PNG\r\n\x1a\n")
            || png[12..16] != *b"IHDR"
            || png[16..24] != [0, 0, 0, 128, 0, 0, 0, 128]
            || format!("{:x}", Sha256::digest(png)) != sha
        {
            return None;
        }
        let image = tiny_skia::Pixmap::decode_png(png).ok()?;
        Some(Self(sha, KittyImage::new(0, &image)?))
    }
}

/// Keep the issuing host until the caller chooses a destination. Slot
/// batches and local history each accept IDs from one host.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VisibleSessions(Vec<(Option<HostId>, String)>);

impl VisibleSessions {
    // Navigation puts the selection first. The host looks up the same set of
    // IDs regardless of that order, so moving within a page can share a read.
    fn slot_rows(&self) -> Self {
        let mut rows = self.clone();
        rows.0.sort_unstable();
        rows
    }

    pub fn first_host(&self) -> Option<&str> {
        self.0.first()?.0.as_ref().map(|host| host.0.as_str())
    }

    pub fn ids_for(&self, host: Option<&str>) -> Vec<String> {
        self.0
            .iter()
            .filter(|(owner, _)| owner.as_ref().map(|h| h.0.as_str()) == host)
            .map(|(_, id)| id.clone())
            .collect()
    }
}

/// The native conversation and account stay local even when the wrapper is reused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionSource {
    task_id: String,
    host: Option<vapor_proto::HostId>,
    wrapper: Option<vapor_proto::SessionId>,
    account: Option<vapor_proto::AccountId>,
    provider: ProviderKind,
    native: Option<serde_json::Value>,
    created: u64,
}

impl SessionSource {
    fn capture(task: &TaskRecord) -> Self {
        Self {
            task_id: task.id.clone(),
            host: task.host_id.clone(),
            wrapper: task.session_id.clone(),
            account: task.account_id.clone(),
            provider: task.provider,
            native: task.facets.get(vapor_proto::NATIVE_SESSION_FACET).cloned(),
            created: task.created_at_secs,
        }
    }

    fn matches(&self, task: &TaskRecord) -> bool {
        self.task_id == task.id
            && self.host == task.host_id
            && self.wrapper == task.session_id
            && self.account == task.account_id
            && self.provider == task.provider
            && self.created == task.created_at_secs
            && self.native.as_ref() == task.facets.get(vapor_proto::NATIVE_SESSION_FACET)
    }
}

/// Only the query crosses the local transport. A late answer must also match
/// the generation in which the terminal observed those conversations.
#[derive(Clone, PartialEq, Eq)]
pub struct SummaryRead {
    pub query: SessionSummaryQuery,
    generation: u64,
    observed: Vec<(vapor_proto::TaskState, u64)>,
}

impl SummaryRead {
    pub const REFRESH_INTERVAL: Duration = Duration::from_secs(20);

    fn replies_in(
        &self,
        phases: &[vapor_proto::TaskState],
    ) -> impl Iterator<Item = &SessionSelection> {
        self.query
            .tasks
            .iter()
            .zip(&self.observed)
            .filter_map(move |(row, &(state, _))| {
                (row.reply_excerpt && phases.contains(&state)).then_some(row)
            })
    }

    // spec[impl session.timeline.chapter-reader]
    /// A prompt can return before Trail has indexed the reply. Check the
    /// conversation that stopped working, even if the rows moved.
    pub fn needs_completion_recheck(
        &self,
        previous: &Self,
        state: &TuiState,
        next: &SessionSummaries,
    ) -> bool {
        use vapor_proto::TaskState::{Exited, Failed, Idle, Waiting, Working};

        if self.query.host_id != previous.query.host_id {
            return false;
        }
        self.replies_in(&[Idle, Waiting, Exited, Failed])
            .any(|task| {
                if !previous.replies_in(&[Working]).any(|old| old == task) {
                    return false;
                }
                let matches = |row: &&SessionSummary| row.task_id == task.task_id;
                let Some(received) = next.sessions.iter().find(matches) else {
                    return true;
                };
                let shown = state
                    .summaries
                    .as_ref()
                    .and_then(|batch| batch.sessions.iter().find(matches));
                // A chapter or pending range can advance before the reply.
                // Preview and excerpt refreshes have their own shorter deadline.
                shown.is_some_and(|old| {
                    old.latest_turn.turn == received.latest_turn.turn
                        && old.latest_turn.exchange_id == received.latest_turn.exchange_id
                })
            })
    }

    /// A change in public activity leaves the private read in flight.
    pub fn same_scope(&self, other: &Self) -> bool {
        self.generation == other.generation && self.query == other.query
    }

    pub fn is_current(&self, state: &TuiState) -> bool {
        state.editor != InputMode::Composer && self.generation == state.summary_generation
    }
}

// A private response has one row per host and task ID. Reject ambiguous feed rows.
fn unique_session<'a>(tasks: &'a [TaskRecord], host: &str, id: &str) -> Option<&'a TaskRecord> {
    let mut found = tasks
        .iter()
        .filter(|t| t.id == id && t.host_id.as_ref().is_some_and(|h| h.0 == host));
    let task = found.next()?;
    found.next().is_none().then_some(task)
}

fn belongs_to(host: &str, row: &SessionSummary, task: &TaskRecord) -> bool {
    task.id == row.task_id
        && task.host_id.as_ref().is_some_and(|id| id.0 == host)
        && row.session_id.as_deref() == task.session_id.as_ref().map(|id| id.0.as_str())
}

fn can_focus(task: &TaskRecord) -> bool {
    !matches!(
        task.state,
        vapor_proto::TaskState::Exited | vapor_proto::TaskState::Failed
    ) && task
        .rex_block
        .as_deref()
        .is_some_and(|id| !id.trim().is_empty())
}

// A feed update may change a status or a title while the same menu is open.
fn same_menu_target(shown: &TaskRecord, current: &TaskRecord) -> bool {
    shown.rex_block == current.rex_block
        && shown.rex_session == current.rex_session
        && shown.rex_window == current.rex_window
        && SessionSource::capture(shown).matches(current)
}

/// Only the same live conversation in the same pane can receive a focus request.
// spec[impl ui.action.gesture]
pub fn same_rex_target(shown: &TaskRecord, current: &TaskRecord) -> bool {
    can_focus(shown) && can_focus(current) && same_menu_target(shown, current)
}

impl TuiState {
    /// Creates a new [`TuiState`] initialized from a [`PoolSnapshot`].
    pub fn new(
        snapshot: PoolSnapshot,
        graphics_mode: GraphicsMode,
        rex_summary: impl Into<String>,
        daemon_label: impl Into<String>,
    ) -> Self {
        Self {
            activity: Default::default(),
            replies: Default::default(),
            apps_directory: None,
            apps: None,
            apps_worker: Default::default(),
            snapshot,
            pool_anchor: None,
            pool_age_secs: 0,
            keep_awake: None,
            keep_awake_request: None,
            workspace: WorkspaceTab::Pool,
            editor: InputMode::Normal,
            draft: String::new(),
            dispatch: Dispatch::Idle,
            closed_prompt: None,
            composer: Default::default(),
            external_editor_requested: false,
            composer_width: std::cell::Cell::new(70),
            detail_open: false,
            grid_column: None,
            chapters: None,
            detail_reader: Default::default(),
            allow_session_input: false,
            reply: Default::default(),
            other_replies: Vec::new(),
            chat: Default::default(),
            other_chats: Vec::new(),
            original: None,
            panel: Default::default(),
            forum_project: String::new(),
            forum: None,
            forum_view: None,
            workflows: None,
            forum_thread: None,
            forum_cursors: Vec::new(),
            forum_return_end: false,
            forum_return_id: None,
            forum_return_row: None,
            forum_selection: 0,
            forum_index: Default::default(),
            manual_missions: false,
            kept: Default::default(),
            work: Default::default(),
            returning_to_prompt: std::cell::Cell::new(false),
            mission_review: None,
            missions: Vec::new(),
            mission_selection: 0,
            mission_detail: false,
            mission_reading: Default::default(),
            mission_history: Default::default(),
            mission_notice: Some("Loading Missions…".into()),
            mission_cursors: Vec::new(),
            mission_has_next: false,
            plugins: Vec::new(),
            workspace_pages: Vec::new(),
            workspace_page: None,
            page_host: None,
            page_link: None,
            terminal_links: false,
            frame: Default::default(),
            guide: None,
            returning_from_guide: Default::default(),
            lists: Default::default(),
            drag: None,
            lifecycle_focused: false,
            lifecycle_selection: 0,
            hover: None,
            page_selection: 0,
            page_scroll: std::cell::Cell::new(0),
            tasks: Vec::new(),
            last_visible: VisibleSessions::default(),
            check_icons: false,
            summaries: None,
            summary_sources: Vec::new(),
            requested_replies: [false; MAX_SESSION_SUMMARIES],
            summary_generation: 0,
            summary_phase: None,
            browser: SessionBrowser::new(),
            sessions: SessionBrowser::new().present(&[], ViewportClass::Regular),
            icons: Default::default(),
            gauge: Default::default(),
            slots: Default::default(),
            draft_slots: Default::default(),
            menu_selection: 0,
            grid: Default::default(),
            active_pane: ActivePane::Pool,
            selected_account: 0,
            selected_session: 0,
            canvas: Default::default(),
            graphics_mode,
            no_color: false,
            rex_summary: rex_summary.into(),
            daemon_label: daemon_label.into(),
            rex_focus_available: true,
            opencode: crate::OpenCodeLaunch::Disabled,
            status_message: None,
            should_quit: false,
            voice: Default::default(),
        }
    }

    /// Advance the display from the last host clock sample. A usage event
    /// cannot move that clock, even if its reading is dated in the future.
    pub fn advance_pool_clock(&mut self, now: Instant) {
        self.check_activity_focus();
        let anchor = *self.pool_anchor.get_or_insert(now);
        self.pool_age_secs = self
            .pool_age_secs
            .max(now.saturating_duration_since(anchor).as_secs());
    }

    pub(crate) fn pool_now_secs(&self) -> u64 {
        match self.snapshot.generated_at_secs {
            0 => 0,
            sample => sample.saturating_add(self.pool_age_secs),
        }
    }

    pub fn update_snapshot(&mut self, snapshot: PoolSnapshot) {
        self.change_pool(|pool| *pool = snapshot);
    }

    /// Apply a snapshot or a live event without retargeting a reset when the ranking changes.
    pub(crate) fn change_pool<T>(&mut self, change: impl FnOnce(&mut PoolSnapshot) -> T) -> T {
        let (harness, session) = if self.workspace == WorkspaceTab::Pool {
            // The account and session indices are valid only for the painted order.
            self.frame.borrow_mut().clear();
            let harness = self.selected_account_record().map(|row| {
                (
                    row.id.clone(),
                    row.host_id.as_ref().or(row.pinned_host.as_ref()).cloned(),
                )
            });
            let session = self
                .snapshot
                .leases
                .get(self.selected_session)
                .map(|row| (row.session_id.clone(), row.host_id.clone()));
            (harness, session)
        } else {
            (None, None)
        };
        let sample = self.snapshot.generated_at_secs;
        let result = change(&mut self.snapshot);
        if self.snapshot.generated_at_secs != sample {
            self.pool_anchor = None;
            self.pool_age_secs = 0;
        }
        if let Some((id, host)) = harness
            && let Some(index) = self.ranked_accounts().iter().position(|row| {
                row.id == id && row.host_id.as_ref().or(row.pinned_host.as_ref()) == host.as_ref()
            })
        {
            self.selected_account = index;
        }
        if let Some((id, host)) = session
            && let Some(index) = self
                .snapshot
                .leases
                .iter()
                .position(|row| row.session_id == id && row.host_id == host)
        {
            self.selected_session = index;
        }
        self.clamp_selections();
        self.check_activity();
        result
    }

    /// Rank within each provider using the same snapshot as the router.
    // spec[impl harness.provider.grouping-everywhere]
    pub fn ranked_accounts(&self) -> Vec<&AccountRecord> {
        // Rerank with a host update. A clock tick must not change the selected row.
        let ranked = rank_accounts(&self.snapshot.accounts, self.snapshot.generated_at_secs);
        // Each provider takes one pass, in order of its best ranked harness.
        let mut grouped = Vec::with_capacity(ranked.len());
        let mut seen = Vec::new();
        for first in &ranked {
            if !seen.contains(&first.provider) {
                seen.push(first.provider);
                for &row in &ranked {
                    if row.provider == first.provider {
                        grouped.push(row);
                    }
                }
            }
        }
        grouped
    }

    /// Returns the currently selected account in ranked display order, if any.
    pub fn selected_account_record(&self) -> Option<&AccountRecord> {
        let ranked = self.ranked_accounts();
        ranked.get(self.selected_account).copied()
    }

    /// Clamps selection indices to valid ranges for the current snapshot.
    pub fn clamp_selections(&mut self) {
        let account_len = self.snapshot.accounts.len();
        if account_len == 0 {
            self.selected_account = 0;
        } else if self.selected_account >= account_len {
            self.selected_account = account_len - 1;
        }

        let session_len = self.snapshot.leases.len();
        if session_len == 0 {
            self.selected_session = 0;
        } else if self.selected_session >= session_len {
            self.selected_session = session_len - 1;
        }
    }

    /// Processes a terminal keypress, mutating state and optionally emitting a [`TuiAction`].
    pub fn handle_key(&mut self, key: KeyCode) -> Option<TuiAction> {
        self.handle_modified_key(key, KeyModifiers::empty())
    }

    pub fn update_tasks(&mut self, tasks: Vec<TaskRecord>) {
        self.tasks = tasks;
        self.tasks_changed();
    }

    pub(crate) fn tasks_changed(&mut self) {
        self.check_browser_owner();
        self.prune_replies();
        self.prune_chats();
        self.frame.borrow_mut().invalidate_rex();
        let menu = self.current_menu();
        self.slots
            .retain(|_, (source, _)| self.tasks.iter().any(|task| source.matches(task)));
        self.close_replaced_menu(menu);
        self.present();
    }

    fn present(&mut self) {
        self.drop_stale_summaries();
        // Navigation updates the browser before presentation. A refresh can
        // silently pick a fallback row when the requested match disappears.
        let requested = self
            .tasks
            .iter()
            .find(|task| self.browser.is_selected(task));
        let batch = self.summaries.as_ref();
        let mut next =
            self.browser
                .present_with_titles(&self.tasks, self.sessions.viewport, |task| {
                    let active = batch?;
                    active
                        .sessions
                        .iter()
                        .find(|row| belongs_to(&active.host_id, row, task))?
                        .chapter
                        .title
                        .as_deref()
                        .filter(|title| *title != "Summary unavailable")
                });
        // Keep the complete host inventory for bindings, drafts and receipts.
        // Selection and navigation use only rows in the visible grid.
        Self::apply_marks(&mut self.grid, &self.tasks, &mut next);
        if self.can_manage_sessions()
            && !next
                .sections
                .iter()
                .flat_map(|s| &s.rows)
                .any(|r| r.selected)
        {
            if let Some(row) = next.sections.first_mut().and_then(|s| s.rows.first_mut()) {
                self.browser.select_record(&row.task);
                row.selected = true;
            } else {
                self.browser.select_task_id(None);
            }
            next.selected_task_id = self.browser.selected_task_id().map(str::to_owned);
        }
        let changed = self.selected_task().is_none_or(|old| {
            !self.browser.is_selected(old)
                || (self.editor == InputMode::ContextMenu
                    && requested.is_none_or(|new| {
                        !same_menu_target(old, new) || can_focus(old) != can_focus(new)
                    }))
        });
        if changed {
            self.grid_column = None;
            self.frame.borrow_mut().invalidate_rex();
            self.detail_reader.clear();
            if self.editor == InputMode::ContextMenu {
                self.editor = InputMode::Normal;
                self.menu_selection = 0;
            }
        }
        if !self.mission_focused() {
            self.detail_open &= requested.is_some_and(|task| self.browser.is_selected(task));
        }
        self.sessions = next;
        self.expire_mark_menu();
        if self.editor == InputMode::Search && self.work_selection().is_none() {
            self.focus_session();
        }
        if self.sessions.total_matching == 0 && !self.mission_focused() {
            self.recheck_work();
        }
        self.check_activity();
        self.recheck_reply();
        self.recheck_original();
        self.check_chapters();
        if changed {
            self.restrict_detail();
        }
    }

    /// Arrows move by screen position. j and k keep their linear order.
    // spec[impl ui.focus.navigation]
    pub(crate) fn move_grid(&mut self, key: KeyCode) -> bool {
        let columns = self.frame.borrow().grid_columns;
        if self.sessions.viewport != ViewportClass::Regular
            || columns < 2
            || !matches!(
                key,
                KeyCode::Left | KeyCode::Right | KeyCode::Down | KeyCode::Up
            )
        {
            return false;
        }
        let missions = self.work_rows().count();
        if self.mission_focused() {
            if key == KeyCode::Down
                && self.work_rows().last().is_some_and(|r| r.selected(self))
                && let Some(first) = self.sessions.sections.first()
            {
                let preferred = self
                    .grid_column
                    .filter(|(width, _)| *width == columns)
                    .map_or(0, |(_, col)| col);
                let column = preferred.min(first.rows.len().saturating_sub(1));
                self.session_at(missions + column);
                self.grid_column = Some((columns, preferred));
            } else if matches!(key, KeyCode::Down | KeyCode::Up) {
                self.navigate_workspace(key, false);
            }
            return true;
        }
        let mut bands = self
            .sessions
            .sections
            .iter()
            .flat_map(|s| s.rows.chunks(columns));
        let mut previous = None;
        while let Some(band) = bands.next() {
            let Some(column) = band.iter().position(|cell| cell.selected) else {
                previous = Some(band);
                continue;
            };
            let preferred = self
                .grid_column
                .filter(|(width, _)| *width == columns)
                .map_or(column, |(_, col)| col);
            if key == KeyCode::Up && previous.is_none() && missions != 0 {
                self.session_at(missions - 1);
                self.grid_column = Some((columns, preferred));
                return true;
            }
            let target = match key {
                KeyCode::Left => band.get(column.wrapping_sub(1)),
                KeyCode::Right => band.get(column + 1),
                KeyCode::Down => bands.next().map(|row| &row[preferred.min(row.len() - 1)]),
                KeyCode::Up => previous.map(|row| &row[preferred.min(row.len() - 1)]),
                _ => None,
            };
            if let Some(cell) = target {
                self.status_message = None;
                self.browser.select_record(&cell.task);
                self.detail_open = false;
                self.present();
                if matches!(key, KeyCode::Up | KeyCode::Down) {
                    self.grid_column = Some((columns, preferred));
                }
            }
            break;
        }
        true
    }

    pub(crate) fn open_session_detail(&mut self) {
        self.detail_open = true;
        self.restrict_detail();
    }

    // A compact detail replaces the list. A preview for a different
    // session may be in flight, even on the same host or with the same ID.
    fn restrict_detail(&mut self) {
        if !self.detail_open || self.sessions.viewport != ViewportClass::Compact {
            return;
        }
        let Some(owner) = self.summary_sources.first() else {
            return;
        };
        let Some(task) = self
            .selected_task()
            .filter(|task| task.host_id == owner.host)
        else {
            self.clear_session_summaries();
            return;
        };
        if self
            .summary_sources
            .iter()
            .any(|source| source.task_id != task.id)
        {
            let selected = task.id.clone();
            self.summary_generation = self.summary_generation.wrapping_add(1);
            if let Some(batch) = self.summaries.as_mut() {
                for row in &mut batch.sessions {
                    if row.task_id != selected {
                        row.pending_turn = None;
                        row.reply_excerpt = None;
                    }
                }
            }
        }
    }

    /// Only a visible Sessions surface may retain the local chapter projection.
    pub fn showing_sessions(&self) -> bool {
        self.apps.is_none()
            && self.workspace == WorkspaceTab::Sessions
            && self.editor != InputMode::Composer
    }

    /// Opt into Apps with a host-supplied directory. Opening the page loads it.
    #[must_use]
    pub fn with_local_apps(mut self, directory: std::path::PathBuf) -> Self {
        self.apps_directory = Some(directory);
        self
    }

    /// Read the initial list and changes in selection or scroll position without
    /// waiting for the next icon and plugin refresh. Hidden lists need no reads.
    pub(crate) fn visual_update(
        &mut self,
        area: ratatui::layout::Rect,
        periodic: bool,
    ) -> Option<TuiAction> {
        if self.workspace != WorkspaceTab::Sessions || self.apps.is_some() {
            self.last_visible = VisibleSessions::default();
            return None;
        }
        if self.voice.recording() {
            return None;
        }
        let visible = self.visible_sessions(area);
        if !periodic && self.last_visible == visible {
            return None;
        }
        self.check_icons = true;
        self.last_visible = visible.clone();
        if periodic {
            Some(TuiAction::LoadVisuals(visible))
        } else if self.showing_sessions() {
            Some(TuiAction::LoadSummaries(visible))
        } else {
            None
        }
    }

    /// Fetch visuals for the rows on screen, including compact detail.
    pub fn visible_sessions(&self, area: ratatui::layout::Rect) -> VisibleSessions {
        if !self.showing_sessions() {
            return VisibleSessions::default();
        }
        let rows = crate::workspace::visible_rows(self, area);
        let ids = self
            .selected_task()
            .into_iter()
            .chain(
                rows.into_iter()
                    .filter(|(_, _, row)| !row.selected)
                    .map(|(_, _, row)| &row.task),
            )
            // A legacy unqualified ID cannot disambiguate another host's row.
            .filter(|task| {
                task.host_id.is_some()
                    || !self
                        .tasks
                        .iter()
                        .any(|row| row.id == task.id && row.host_id.is_some())
            })
            .take(128)
            .map(|task| (task.host_id.clone(), task.id.clone()))
            .collect();
        VisibleSessions(ids)
    }

    /// The response only names IDs. Capture the host and conversation before
    /// the request goes out, even when different hosts issue the same ID.
    pub fn session_slot_read(&self, host: Option<&str>, ids: &[String]) -> SessionSlotRead {
        let sources = ids
            .iter()
            .filter_map(|id| {
                self.tasks
                    .iter()
                    .find(|task| {
                        task.id == *id
                            && task.host_id.as_ref().map(|owner| owner.0.as_str()) == host
                    })
                    .map(SessionSource::capture)
            })
            .collect();
        SessionSlotRead {
            host: host.map(str::to_owned),
            sources,
            visible: self.last_visible.slot_rows(),
        }
    }

    /// Set visuals already available on this turn.
    pub fn set_session_slots(
        &mut self,
        host: Option<&str>,
        ids: &[String],
        batch: BTreeMap<String, SlotValues>,
    ) {
        self.finish_session_slots(&self.session_slot_read(host, ids), batch);
    }

    pub fn finish_session_slots(
        &mut self,
        read: &SessionSlotRead,
        mut batch: BTreeMap<String, SlotValues>,
    ) -> bool {
        if read.visible != self.last_visible.slot_rows() {
            return false;
        }
        self.check_icons = true;
        let menu = self.current_menu();
        // The reserved empty ID belongs to the draft, independent of any row.
        self.draft_slots = batch.remove("").unwrap_or_default();
        self.slots.clear();
        for source in &read.sources {
            if let Some(values) = batch.remove(&source.task_id)
                && self.tasks.iter().any(|task| source.matches(task))
            {
                self.slots
                    .insert(source.task_id.clone(), (source.clone(), values));
            }
        }
        self.close_replaced_menu(menu);
        true
    }

    fn current_menu(&self) -> Option<Vec<(String, String)>> {
        (self.editor == InputMode::ContextMenu).then(|| crate::workspace::menu_items(self))
    }

    fn close_replaced_menu(&mut self, before: Option<Vec<(String, String)>>) {
        if before.is_some_and(|previous| previous != crate::workspace::menu_items(self)) {
            self.frame.borrow_mut().clear();
            self.editor = InputMode::Normal;
            self.menu_selection = 0;
            self.expire_mark_menu();
        }
    }

    pub(crate) fn slot(&self, task: Option<&TaskRecord>, name: &str) -> Option<&ViewNode> {
        let Some(task) = task else {
            return self.draft_slots.get(name);
        };
        let (source, values) = self.slots.get(&task.id)?;
        if !source.matches(task) {
            return None;
        }
        values.get(name)
    }

    /// Prioritize the detail pane if the terminal can fit more than one batch.
    pub fn summary_query(&mut self, host_id: &str, visible: &[String]) -> Option<SummaryRead> {
        if self.editor == InputMode::Composer {
            return None;
        }
        let detail = if self.detail_open && self.sessions.viewport == ViewportClass::Compact {
            let task = self.selected_task()?;
            if task.host_id.as_ref()?.0 != host_id {
                return None;
            }
            Some(&task.id)
        } else {
            None
        };
        let mut selected: Vec<(&TaskRecord, SessionSource)> = Vec::new();
        // A typo can hide every match. Recheck the previous local selection
        // while editing so Backspace can recover titles that remain authorized.
        // The visible rows alone determine which plugin slots and icons load.
        let prior = self
            .summary_sources
            .iter()
            .filter(|_| {
                self.editor == InputMode::Search
                    || (self.chapters.is_some() && !self.browser.query().is_empty())
            })
            .map(|source| &source.task_id);
        for id in visible.iter().chain(prior) {
            if detail.is_some_and(|only| only != id)
                || selected.iter().any(|(task, _)| task.id == *id)
            {
                continue;
            }
            if let Some(task) = unique_session(&self.tasks, host_id, id) {
                let source = SessionSource::capture(task);
                // Bind the read to the native conversation the task feed actually
                // showed. An older host can reject this read but cannot supply a
                // different conversation through the same wrapper.
                if source.has_chapter_reference() {
                    selected.push((task, source));
                    if selected.len() == MAX_SESSION_SUMMARIES {
                        break;
                    }
                }
            }
        }
        // visible_sessions puts the selection first, but the host and
        // chapter filters can leave only neighbors. Keep the selection first
        // when present and let every neighbor move without retiring the read.
        if selected.len() > 1 {
            let first = selected[0].0;
            let pinned = self
                .selected_task()
                .is_some_and(|task| first.host_id == task.host_id && first.id == task.id);
            selected[usize::from(pinned)..].sort_unstable_by(|a, b| a.0.id.cmp(&b.0.id));
        }
        let mut replies = [false; MAX_SESSION_SUMMARIES];
        let mut tasks = Vec::with_capacity(selected.len());
        let mut sources = Vec::with_capacity(selected.len());
        let mut observed = Vec::with_capacity(selected.len());
        for (task, source) in selected {
            let id = &task.id;
            let trail_session_id = if let Some(native) = &source.native {
                Some(vapor_app_core::presenter::trail_session_id(
                    source.provider.as_str(),
                    native["id"].as_str()?,
                )?)
            } else {
                None
            };
            // A search can retain hidden titles. Only visible rows with
            // both identities may request the private reply text.
            let reply_excerpt = self.showing_sessions()
                && self.chapters.is_none()
                && visible.contains(id)
                && trail_session_id.is_some()
                && task.session_id.is_some();
            replies[tasks.len()] = reply_excerpt;
            tasks.push(SessionSelection {
                task_id: id.clone(),
                session_id: task.session_id.as_ref().map(|id| id.0.clone()),
                reply_excerpt,
                trail_session_id,
            });
            sources.push(source);
            // Keep live status exact. As on Mac, group working timestamps
            // only in the key that paces private summary reads.
            let revision = if task.state == vapor_proto::TaskState::Working {
                task.updated_at_secs / SummaryRead::REFRESH_INTERVAL.as_secs()
            } else {
                task.updated_at_secs
            };
            observed.push((task.state, revision));
        }
        let query = SessionSummaryQuery {
            host_id: host_id.into(),
            tasks,
        };
        if !query.valid() {
            return None;
        }
        // The same titles can stay in a search after its reply rows disappear.
        if self.summary_sources != sources || self.requested_replies != replies {
            let menu = self.current_menu();
            self.requested_replies = replies;
            self.summary_generation = self.summary_generation.wrapping_add(1);
            self.summary_sources = sources;
            self.check_chapters();
            self.close_replaced_menu(menu);
        }
        Some(SummaryRead {
            query,
            generation: self.summary_generation,
            observed,
        })
    }

    /// Replace the private projection. A late reply cannot renew a preview's lifetime.
    pub fn apply_session_summaries(
        &mut self,
        read: &SummaryRead,
        next: Option<SessionSummaries>,
    ) -> bool {
        self.apply_batch(read, next, true)
    }

    fn apply_batch(
        &mut self,
        read: &SummaryRead,
        next: Option<SessionSummaries>,
        covers_native: bool,
    ) -> bool {
        if !read.is_current(self) {
            return false;
        }
        let Some(next) = next.filter(|rows| read.query.accepts(rows)) else {
            self.clear_session_summaries();
            return false;
        };
        if self.summaries.as_ref().is_some_and(|old| {
            old.sessions.iter().any(|previous| {
                !next
                    .sessions
                    .iter()
                    .any(|row| row.task_id == previous.task_id)
            })
        }) {
            self.summary_generation = self.summary_generation.wrapping_add(1);
        }
        self.refresh_chapters(&next, covers_native);
        let next = Some(next);
        if self.summaries != next {
            self.summaries = next;
            self.recheck_original();
            if self.browser.query().is_empty() {
                self.drop_stale_summaries();
            } else {
                self.present();
            }
        }
        true
    }

    pub fn has_pending_turns(&self) -> bool {
        self.summaries.as_ref().is_some_and(|batch| {
            batch
                .sessions
                .iter()
                .any(|row| row.pending_turn.is_some() || row.reply_excerpt.is_some())
        })
    }

    pub fn clear_pending_turns(&mut self) {
        if let Some(batch) = self.summaries.as_mut() {
            for row in &mut batch.sessions {
                row.pending_turn = None;
                row.reply_excerpt = None;
            }
        }
        self.recheck_original();
    }

    pub fn clear_session_summaries(&mut self) {
        self.close_chapters();
        self.close_original();
        if !self.summary_sources.is_empty() {
            let menu = self.current_menu();
            self.summary_generation = self.summary_generation.wrapping_add(1);
            self.summary_sources.clear();
            self.close_replaced_menu(menu);
        }
        if self.summaries.take().is_some() && !self.browser.query().is_empty() {
            self.present();
        }
    }

    fn drop_stale_summaries(&mut self) {
        let before = self.summary_sources.len();
        self.summary_sources.retain(|source| {
            source
                .host
                .as_ref()
                .and_then(|host| unique_session(&self.tasks, &host.0, &source.task_id))
                .is_some_and(|task| source.matches(task))
        });
        if before != self.summary_sources.len() {
            // Detect a switch away and back even within one refresh interval.
            self.last_visible = VisibleSessions::default();
            self.summary_generation = self.summary_generation.wrapping_add(1);
        }
        if let Some(batch) = &mut self.summaries {
            batch.sessions.retain(|row| {
                self.summary_sources
                    .iter()
                    .any(|source| source.task_id == row.task_id)
            });
        }
    }

    pub(crate) fn session_summary(&self, task: &TaskRecord) -> Option<&SessionSummary> {
        let batch = self.summaries.as_ref()?;
        batch
            .sessions
            .iter()
            .find(|row| belongs_to(&batch.host_id, row, task))
    }

    /// Recompute row labels only when crossing the compact layout breakpoint.
    pub fn set_terminal_width(&mut self, cols: u16) {
        let viewport = ViewportClass::from_terminal_cols(cols);
        if self.sessions.viewport != viewport {
            self.grid_column = None;
            self.sessions.viewport = viewport;
            self.present();
            self.restrict_detail();
        }
    }

    /// Check the content address and dimensions before forwarding an icon to the terminal.
    pub fn cache_icon(&mut self, sha: String, png: &[u8]) {
        if !self.icons.contains_key(&sha)
            && let Some(icon) = SessionIcon::prepare(sha, png)
        {
            self.cache_prepared_icon(icon);
        }
    }

    pub fn cache_prepared_icon(&mut self, SessionIcon(sha, image): SessionIcon) {
        if self.icons.contains_key(&sha) {
            return;
        }
        if self.icons.len() >= SESSION_ICON_CAPACITY {
            self.icons.clear();
        }
        let slot = 11 + self.icons.len() as u8;
        self.icons.insert(sha, image.at_slot(slot));
    }

    pub(crate) fn icon_update(&mut self, area: ratatui::layout::Rect) -> Option<TuiAction> {
        if self.voice.recording() || !std::mem::take(&mut self.check_icons) {
            return None;
        }
        // An empty set cancels outstanding reads for the previous viewport.
        (self.graphics_mode == GraphicsMode::KittyGraphics)
            .then(|| TuiAction::LoadIcons(self.missing_icons(area)))
    }

    pub fn missing_icons(&self, area: ratatui::layout::Rect) -> Vec<String> {
        if !self.showing_sessions() || self.graphics_mode != GraphicsMode::KittyGraphics {
            return vec![];
        }
        let mut seen = std::collections::HashSet::new();
        crate::workspace::visible_icons(self, area)
            .into_iter()
            .map(|(_, _, sha)| sha)
            .filter(|sha| {
                sha.len() == 64
                    && sha.bytes().all(|c| c.is_ascii_hexdigit())
                    && !self.icons.contains_key(*sha)
                    && seen.insert(*sha)
            })
            // The reader rotates smaller batches across the visible cache window.
            .take(SESSION_ICON_CAPACITY)
            .map(str::to_owned)
            .collect()
    }

    /// Bracketed paste edits the draft. Only explicit confirmation can dispatch it.
    pub fn paste_draft(&mut self, text: &str) {
        if self.editor != InputMode::Composer || self.reviewing_mission() {
            return;
        }
        if !self.composer.paste(&mut self.draft, text) && !text.is_empty() {
            self.status_message =
                Some("Paste exceeds the draft limit or contains no usable text.".into());
        }
    }

    pub(crate) fn replace_composer_text(&mut self, text: &str) {
        if !self.composer.replace_body(&mut self.draft, text) && self.draft != text {
            self.status_message =
                Some("The editor returned an invalid draft or more than 1 MiB.".into());
        }
    }

    pub(crate) fn select_session(&mut self, host: &Option<vapor_proto::HostId>, id: &str) -> bool {
        // A pointer event may arrive after its frame has been superseded.
        let Some(row) = self
            .sessions
            .sections
            .iter()
            .flat_map(|s| &s.rows)
            .find(|row| row.task.id == id && &row.task.host_id == host)
        else {
            return false;
        };
        self.status_message = None;
        self.browser.select_record(&row.task);
        self.focus_session();
        self.present();
        self.selected_task()
            .is_some_and(|task| task.id == id && &task.host_id == host)
    }

    pub fn selected_task(&self) -> Option<&TaskRecord> {
        self.selected_session_row().map(|row| &row.task)
    }

    pub(crate) fn selected_session_row(&self) -> Option<&vapor_app_core::PresentedSessionRow> {
        if self.mission_focused() {
            return None;
        }
        self.sessions
            .sections
            .iter()
            .flat_map(|s| &s.rows)
            .find(|row| row.selected)
    }

    fn host_supports_panel(&self) -> bool {
        self.snapshot
            .metadata
            .get(vapor_core::dispatch::panel::SNAPSHOT_KEY)
            .is_some_and(|v| v == "1")
    }

    pub(crate) fn rex_target(&self) -> Option<&TaskRecord> {
        self.selected_task()
            .filter(|row| self.rex_focus_available && self.host_supports_panel() && can_focus(row))
    }

    fn open_in_rex(&mut self) -> Option<TuiAction> {
        let task = self.rex_target()?.clone();
        self.status_message = None;
        self.editor = InputMode::Normal;
        self.frame.borrow_mut().invalidate_rex();
        Some(TuiAction::OpenInRex(Box::new(task)))
    }

    pub(crate) fn prompt_shortcut(&self) -> &'static str {
        if self.closed_prompt.is_some() || self.voice.has_kept_draft() {
            "n Open draft"
        } else {
            "n New prompt"
        }
    }

    pub(crate) fn discard_prompt(&mut self) {
        self.draft.clear();
        self.composer.reset(&self.draft);
        if matches!(
            self.dispatch,
            Dispatch::Rejected(..) | Dispatch::Unconfirmed(_)
        ) {
            self.dispatch = Dispatch::Idle;
            self.status_message = None;
        }
    }

    // spec[impl compose.draft.recover]
    fn open_composer(&mut self) {
        self.editor = InputMode::Composer;
        self.clear_session_summaries();
        // Search borrows the draft string but leaves the prompt's edit history
        // and revision alone. Resetting here would turn a retry into a new send.
        if let Some(prompt) = self.closed_prompt.take() {
            self.draft = prompt;
        } else {
            self.draft = self.voice_reopen();
            self.composer.reset(&self.draft);
        }
        self.status_message = self.dispatch_notice().map(str::to_owned);
    }

    fn dispatch_notice(&self) -> Option<&str> {
        match &self.dispatch {
            Dispatch::Sending(_) => Some(SENDING),
            Dispatch::Unconfirmed(r) if *r == self.composer.revision => Some(CHECK_REX),
            Dispatch::Rejected(r, reason) if *r == self.composer.revision => Some(reason),
            _ => None,
        }
    }

    pub(crate) fn sending(&self) -> bool {
        matches!(self.dispatch, Dispatch::Sending(_))
    }

    /// A second Enter may already be waiting in the terminal input queue.
    // spec[impl ui.action.gesture]
    pub fn start_dispatch(&mut self) {
        if !self.sending() {
            self.dispatch = Dispatch::Sending(self.composer.revision);
            self.status_message = Some(SENDING.into());
        }
    }

    fn submitted_prompt(&self, revision: u64, sent: &str) -> bool {
        let prompt = if self.editor == InputMode::Composer {
            Some(self.draft.as_str())
        } else {
            self.closed_prompt.as_deref()
        };
        self.composer.revision == revision && prompt == Some(sent)
    }

    /// A connection can close after Rex has started work. Keep the text
    /// and require a deliberate retry instead of accepting a buffered Enter.
    // spec[impl ui.action.check-before-repeat]
    pub fn dispatch_unconfirmed(&mut self, sent: &str) {
        let Dispatch::Sending(revision) = self.dispatch else {
            return;
        };
        self.dispatch = if self.submitted_prompt(revision, sent) {
            Dispatch::Unconfirmed(revision)
        } else {
            Dispatch::Idle
        };
        self.status_message = Some(CHECK_REX.into());
    }

    pub(crate) fn needs_dispatch_review(&self) -> bool {
        self.editor == InputMode::Composer
            && matches!(self.dispatch, Dispatch::Unconfirmed(r) if r == self.composer.revision)
    }

    /// The feed may have advanced and the person may be writing another prompt.
    pub fn finish_dispatch(&mut self, sent: &str, result: Result<TaskRecord, String>) {
        let Dispatch::Sending(revision) = self.dispatch else {
            return;
        };
        let submitted = self.submitted_prompt(revision, sent);
        self.dispatch = Dispatch::Idle;
        self.status_message = Some(match result {
            Err(reason) => {
                if submitted {
                    self.dispatch = Dispatch::Rejected(revision, reason.clone());
                }
                reason
            }
            Ok(task) => {
                if submitted && self.editor != InputMode::Composer {
                    self.closed_prompt = None;
                } else if submitted && !self.voice.recording() && !self.reviewing_mission() {
                    self.activate_task(task, false);
                }
                if self.rex_focus_available && !self.host_supports_panel() {
                    "Started. Host chose the tab.".into()
                } else {
                    "Session dispatched".into()
                }
            }
        });
    }

    pub fn accept_task(&mut self, task: TaskRecord) {
        self.activate_task(task, true);
    }

    fn activate_task(&mut self, task: TaskRecord, replace: bool) {
        // Only a successful dispatch that still owns the composer gets
        // here. A rejection keeps both the draft and the filtered archive.
        if self.showing_archive() {
            self.toggle_archive();
        }
        self.browser.set_query("");
        self.focus_session();
        self.browser.select_record(&task);
        match self
            .tasks
            .iter_mut()
            .find(|row| row.id == task.id && row.host_id == task.host_id)
        {
            Some(current) if replace => *current = task,
            Some(_) => (),
            None => self.tasks.push(task),
        }
        self.editor = InputMode::Normal;
        self.draft.clear();
        self.mission_review = None;
        self.tasks_changed();
    }

    /// Keep navigation and refresh on the project shown in the header. A session
    /// update may move the selection behind Forum while a person reads a thread.
    pub fn forum_project(&self) -> &str {
        &self.forum_project
    }

    fn enter_forum(&mut self) {
        let project = self
            .selected_task()
            .map_or("", |task| task.project.as_str());
        let project = if project.trim().is_empty() || project == "*" {
            ""
        } else {
            project
        };
        if self.forum_project != project {
            self.forum_project = project.to_owned();
            self.forum_thread = None;
            self.forum_cursors.clear();
            self.forum_selection = 0;
            self.set_forum_page(None);
        }
    }

    pub(crate) fn forum_has_items(&self) -> bool {
        matches!(&self.forum, Some(ViewNode::SectionList { sections }) if sections.iter().any(|s| !s.items.is_empty()))
    }

    /// Project only complete posts when a page arrives, outside the draw loop.
    pub fn set_forum_page(&mut self, page: Option<ViewNode>) {
        fn position(page: Option<&ViewNode>) -> Option<(&str, Option<&ForumPageCursor>)> {
            match page {
                Some(ViewNode::ThreadView {
                    thread_id, start, ..
                }) => Some((thread_id, start.as_ref())),
                _ => None,
            }
        }
        let same = position(self.forum.as_ref()) == position(page.as_ref());
        let return_end = std::mem::take(&mut self.forum_return_end)
            && position(page.as_ref()).is_some_and(|(id, start)| {
                Some(id) == self.forum_thread.as_deref() && start == self.forum_cursor()
            });
        self.frame.borrow_mut().clear();
        // The outgoing document is retired before the replacement arrives.
        // Keep the selected identity even when Esc interrupts a page fetch.
        let returning = self.forum_return_id.take();
        if let Some(ViewNode::SectionList { sections }) = &page {
            let selected = returning.as_ref().or_else(|| match self.forum.as_ref() {
                Some(ViewNode::ThreadView { thread_id, .. }) => Some(thread_id),
                _ => self
                    .forum_threads()
                    .get(self.forum_selection)
                    .map(|item| &item.id),
            });
            let threads = sections
                .iter()
                .find(|s| s.id == "threads")
                .map_or(&[][..], |s| s.items.as_slice());
            let same_thread =
                selected.and_then(|id| threads.iter().position(|item| &item.id == id));
            let row = self
                .forum_return_row
                .take()
                .or_else(|| self.forum_index.title_row(self.forum_selection));
            self.forum_index.restore.set(same_thread.zip(row));
            self.forum_selection = same_thread.unwrap_or_else(|| {
                self.forum_index.can_open.set(false);
                self.forum_selection.min(threads.len().saturating_sub(1))
            });
            self.forum_thread = None;
            self.forum_cursors.clear();
        } else if !matches!(&page, Some(ViewNode::ThreadView { thread_id, .. }) if self.forum_thread.as_ref() == Some(thread_id))
        {
            self.forum_return_row = None;
        }
        let previous = self.forum_view.take();
        self.forum_view = match &page {
            Some(ViewNode::ThreadView {
                thread_id,
                title,
                posts,
                start,
                next,
                ..
            }) => {
                self.forum_thread = Some(thread_id.clone());
                let mut view = crate::forum_thread::ThreadView::new(
                    title,
                    posts,
                    start.as_ref().is_some_and(|c| c.offset > 0),
                    next.as_ref().is_some_and(|c| c.offset > 0),
                );
                if let Some(old) = previous.filter(|_| same) {
                    view.offset.set(old.offset.get());
                    view.source = old.source && view.has_reading();
                } else if return_end {
                    view.offset.set(usize::MAX);
                }
                Some(view)
            }
            _ => None,
        };
        self.forum = page;
        if self.forum_has_items() {
            self.forum_index.invalidate();
        } else {
            self.forum_index = Default::default();
        }
        if self.workspace == WorkspaceTab::Forum
            && self.workflows.as_ref().is_some_and(|open| {
                !self
                    .forum_view
                    .as_ref()
                    .is_some_and(|view| same && open.still_listed(&view.workflow_links))
            })
        {
            self.workflows = None;
        }
    }

    /// The footer and reducer use the same set of actions for each host revision.
    pub(crate) fn mission_controls(
        &self,
    ) -> &'static [(char, &'static str, vapor_proto::missions::MissionAction)] {
        use vapor_proto::missions::{MissionAction, MissionStatus};
        let Some(m) = self.missions.get(self.mission_selection) else {
            return &[];
        };
        match m.status {
            MissionStatus::Active if m.brief.wake.is_mailbox() => {
                &[('p', "p pause", MissionAction::Pause)]
            }
            MissionStatus::Active => &[
                ('p', "p pause", MissionAction::Pause),
                ('w', "w wake", MissionAction::Wake),
            ],
            MissionStatus::Paused => &[('p', "p resume", MissionAction::Resume)],
            MissionStatus::Ended => &[],
        }
    }

    pub(crate) fn mission_links(&self) -> Vec<String> {
        self.missions
            .get(self.mission_selection)
            .filter(|_| self.mission_detail)
            .map(crate::document::mission_links)
            .unwrap_or_default()
    }

    /// A refreshed Mission may withdraw or replace the brief that opened this overlay.
    pub fn recheck_mission_workflows(&mut self) {
        self.recheck_result_link();
        if !self.mission_detail {
            self.mission_reading.clear();
            if self.workspace == WorkspaceTab::Missions {
                self.page_scroll.set(0);
            }
        }
        if self.workspace == WorkspaceTab::Missions
            && self
                .workflows
                .as_ref()
                .is_some_and(|opened| !opened.still_listed(&self.mission_links()))
        {
            self.workflows = None;
        }
    }

    pub fn forum_page(&self) -> Option<&ViewNode> {
        self.forum.as_ref()
    }

    pub fn forum_cursor(&self) -> Option<&ForumPageCursor> {
        self.forum_cursors.last()
    }

    pub(crate) fn next_forum_cursor(&self) -> Option<&ForumPageCursor> {
        match &self.forum {
            Some(ViewNode::ThreadView { next, .. }) => next.as_ref(),
            _ => None,
        }
    }

    pub fn forum_threads(&self) -> &[vapor_proto::ViewListItem] {
        if let Some(ViewNode::SectionList { sections }) = &self.forum {
            return sections
                .iter()
                .find(|s| s.id == "threads")
                .map_or(&[], |s| &s.items);
        }
        &[]
    }

    fn prefix_draft_lines(&mut self, prefix: &str) {
        let lines = self.draft.split('\n').count();
        if self
            .draft
            .len()
            .saturating_add(lines.saturating_mul(prefix.len()))
            > crate::compose::MAX_BODY_BYTES
        {
            self.status_message = Some("Draft is too large for this transform".into());
            return;
        }
        let edited = self
            .draft
            .split('\n')
            .map(|line| format!("{prefix}{line}"))
            .collect::<Vec<_>>()
            .join("\n");
        self.replace_composer_text(&edited);
    }

    pub(crate) fn dispatch_draft(&mut self) -> Option<TuiAction> {
        if self.sending()
            || self.reviewing_mission()
            || self.needs_dispatch_review()
            || self.unresolved_prompt()
        {
            return None;
        }
        if let Err(reason) = vapor_core::dispatch::check_direct_prompt(&self.draft) {
            self.status_message = Some(reason);
            return None;
        }
        Some(TuiAction::Dispatch(self.draft.clone()))
    }

    pub fn handle_modified_key(
        &mut self,
        key: KeyCode,
        modifiers: KeyModifiers,
    ) -> Option<TuiAction> {
        if self.guide_key(key, modifiers) {
            return None;
        }
        if self.reading_full_forum() {
            if modifiers.is_empty() {
                self.full_forum_key(key);
            }
            return None;
        }
        if self.replying() {
            return self.reply_key(key, modifiers);
        }
        // Esc and Enter may be queued together before the prompt has been repainted.
        if self.returning_to_prompt.get() && matches!(key, KeyCode::Enter | KeyCode::Esc) {
            return None;
        }
        if self.kept.review.is_some() {
            return self.kept_key(key, modifiers);
        }
        if self.reviewing_mission() {
            return self.mission_review_key(key, modifiers);
        }
        if key == KeyCode::F(8) && modifiers.is_empty() {
            return self.open_kept();
        }
        if self.needs_dispatch_review()
            && !self.voice.recording()
            && key == KeyCode::Char('r')
            && modifiers == KeyModifiers::CONTROL
        {
            self.dispatch = Dispatch::Idle;
            return self.dispatch_draft();
        }
        if self.chapters.is_some() {
            return if modifiers.is_empty()
                || (key == KeyCode::BackTab && modifiers == KeyModifiers::SHIFT)
            {
                self.chapter_key(key)
            } else {
                None
            };
        }
        if let Some(open) = &mut self.workflows {
            if open.key(key) {
                self.workflows = None;
            }
            return None;
        }
        if let Some(page) = &mut self.apps {
            if key == KeyCode::Char('q') && modifiers.is_empty() && !page.editing() {
                self.should_quit = true;
            } else if page.key(key, modifiers, &mut self.apps_worker) {
                self.apps = None;
            }
            self.frame.borrow_mut().clear();
            return None;
        }
        if self.editing_reader() {
            self.edit_reading_key(key, modifiers);
            return None;
        }
        if self.choosing_app() {
            return if modifiers.is_empty() {
                self.picker_key(key)
            } else {
                None
            };
        }
        if self.browser_expanded() && modifiers.is_empty() {
            return self.panel_key(key);
        }
        if self.panel_focused() && modifiers.is_empty() && matches!(key, KeyCode::Char('i' | 'x')) {
            if self.returns_to_panel() {
                return None;
            }
            self.panel_key(KeyCode::Char('v'));
        }
        if self.editor == InputMode::Normal
            && (modifiers.is_empty()
                || (matches!(key, KeyCode::Char('+' | '<' | '>'))
                    && modifiers == KeyModifiers::SHIFT))
            && (self.panel_focused()
                || matches!(key, KeyCode::Char('+' | 'v'))
                || (key == KeyCode::Char('b') && self.temporary_reader()))
        {
            if self.panel_focused() && key == KeyCode::Char('q') {
                self.should_quit = true;
                return None;
            }
            return self.panel_key(key);
        }
        if self.editor == InputMode::Normal
            && modifiers.is_empty()
            && key == KeyCode::Char('6')
            && let Some(directory) = &self.apps_directory
        {
            self.apps = Some(crate::local_apps::AppsPage::open(
                directory.clone(),
                &mut self.apps_worker,
            ));
            self.frame.borrow_mut().clear();
            return None;
        }
        if self.workspace == WorkspaceTab::Sessions
            && self.editor == InputMode::Normal
            && modifiers.is_empty()
        {
            let compact_reader =
                self.detail_open && self.sessions.viewport == ViewportClass::Compact;
            if self.can_manage_sessions()
                && (key == KeyCode::Char('a')
                    || (self.showing_archive()
                        && key == KeyCode::Esc
                        && !self.detail_open
                        && self.sessions.query.is_empty()
                        && self.original.is_none()))
            {
                self.toggle_archive();
                return None;
            }
            if self.mission_focused() {
                match key {
                    KeyCode::Enter | KeyCode::Tab => return self.open_work_mission(),
                    KeyCode::Char(']') if !compact_reader => {
                        return self
                            .work_selection()?
                            .next_id(self)
                            .map(|_| TuiAction::NextMissions);
                    }
                    KeyCode::Char('[') if !compact_reader => {
                        return self
                            .work_selection()?
                            .has_previous(self)
                            .then_some(TuiAction::PreviousMissions);
                    }
                    KeyCode::Char('s')
                        if compact_reader || self.sessions.viewport == ViewportClass::Regular =>
                    {
                        self.jump_from_kept();
                        return None;
                    }
                    KeyCode::Char('i' | 'x' | 'o' | '.' | 'b') => return None,
                    _ => {}
                }
            }
            if key == KeyCode::Char('i')
                || (key == KeyCode::Tab && self.sessions.viewport == ViewportClass::Regular)
            {
                return self.begin_reply();
            }
            if key == KeyCode::Char('x') {
                return self.toggle_original();
            }
            // With the grid visible its arrows stay spatial, including
            // after leaving a reply above an expanded turn. Page keys
            // and a wheel over the original still scroll the document.
            let grid_arrow = self.sessions.viewport == ViewportClass::Regular
                && self.work_count() > 1
                && matches!(key, KeyCode::Up | KeyCode::Down);
            if self.original.is_some()
                && !grid_arrow
                && matches!(
                    key,
                    KeyCode::Esc
                        | KeyCode::Up
                        | KeyCode::Down
                        | KeyCode::Home
                        | KeyCode::End
                        | KeyCode::PageUp
                        | KeyCode::PageDown
                        | KeyCode::Char('[' | ']' | 's' | 'm' | 'f' | 'l' | 'r' | 'c')
                        | KeyCode::F(6 | 7)
                )
            {
                return self.original_key(key);
            }
            if key == KeyCode::Char('o') {
                return self.open_in_rex();
            }
            if key == KeyCode::Char('b') {
                return self.mission_jump_key(key);
            }
            if compact_reader && matches!(key, KeyCode::Up | KeyCode::Down) {
                self.detail_reader
                    .wheel(if key == KeyCode::Up { -1 } else { 1 });
                return None;
            }
            // A short detail owns page keys too. Only an explicit session
            // command such as j/k should change the reply target.
            if self.detail_reader.key(key)
                || (compact_reader && scroll::page_key(key))
                || self.move_grid(key)
            {
                return None;
            }
        }
        if self.editor == InputMode::Normal
            && key == KeyCode::F(12)
            && modifiers.is_empty()
            && let Some(status) = self.keep_awake
        {
            self.keep_awake_request = status.next();
            return None;
        }
        if self.editor == InputMode::Normal
            && (modifiers - KeyModifiers::SHIFT).is_empty()
            && key == KeyCode::Char('W')
        {
            let links = match self.workspace {
                WorkspaceTab::Forum => self.forum_view.as_ref().map(|v| v.workflow_links.clone()),
                WorkspaceTab::Missions if self.mission_detail => Some(self.mission_links()),
                _ => None,
            };
            if let Some(links) = links
                && !links.is_empty()
            {
                self.workflows = crate::workflow_view::LinkedWorkflows::new(links);
                return None;
            }
        }
        if self.editor == InputMode::Composer
            && let KeyCode::F(key) = key
        {
            if let Some((_, action)) = crate::workspace::DRAFT_ACTIONS
                .iter()
                .find(|(n, _)| *n == key)
                && crate::workspace::draft_action_label(self, action).is_some()
            {
                match *action {
                    "composer.trim" => {
                        let edited = self.draft.trim().to_owned();
                        self.replace_composer_text(&edited);
                    }
                    "composer.quote" => self.prefix_draft_lines("> "),
                    "composer.bullets" => self.prefix_draft_lines("- "),
                    _ => {}
                }
            }
            return None;
        }
        if self.workspace == WorkspaceTab::Forum
            && self.editor == InputMode::Normal
            && modifiers.is_empty()
        {
            match key {
                KeyCode::Char(']') => return self.forum_forward(),
                KeyCode::Char('[') => {
                    self.forum_cursors.pop()?;
                    return Some(TuiAction::LoadForum);
                }
                KeyCode::Char('r') => return Some(TuiAction::LoadForum),
                _ => {}
            }
            if self.forum_thread.is_none() && self.forum_has_items() && self.forum_index.handle(key)
            {
                return None;
            }
        }
        if self.workspace == WorkspaceTab::Missions
            && self.editor == InputMode::Normal
            && modifiers.is_empty()
        {
            match key {
                KeyCode::Char('l') | KeyCode::F(7) if self.mission_detail => {
                    self.follow_result_link(key, None);
                    return None;
                }
                KeyCode::Char('i') if self.mission_detail => {
                    self.begin_chat();
                    return None;
                }
                KeyCode::Char('c') if self.mission_detail => return self.continue_chat(),
                KeyCode::Char('s') if self.mission_detail => return self.mission_jump_key(key),
                KeyCode::Char('x') if self.mission_detail => {
                    let mission = self.missions.get(self.mission_selection)?;
                    if self.mission_reading.toggle_result(mission) {
                        self.page_scroll.set(0);
                    }
                    return None;
                }
                KeyCode::Char('n') => return Some(TuiAction::SetupMission),
                KeyCode::Char(']' | '[') if self.mission_detail => {
                    return self.pass_key(key);
                }
                KeyCode::Char(']') if !self.mission_detail && self.mission_has_next => {
                    return Some(TuiAction::NextMissions);
                }
                KeyCode::Char('[') if !self.mission_detail && !self.mission_cursors.is_empty() => {
                    return Some(TuiAction::PreviousMissions);
                }
                KeyCode::Char('r') => {
                    return self.mission_jump_key(key).or(Some(TuiAction::LoadMissions));
                }
                KeyCode::Char(c @ ('p' | 'w')) => {
                    let mission = self.missions.get(self.mission_selection)?;
                    let (_, _, action) = self
                        .mission_controls()
                        .iter()
                        .find(|(key, _, _)| *key == c)?;
                    return Some(TuiAction::MissionControl {
                        id: mission.id.clone(),
                        host: mission.host.clone(),
                        revision: mission.revision,
                        action: action.clone(),
                    });
                }
                _ => {}
            }
        }
        if self.editor == InputMode::Composer {
            if key == KeyCode::Char('n') && modifiers == KeyModifiers::CONTROL {
                return self.prepare_mission();
            }
            if key == KeyCode::Char('g') && modifiers == KeyModifiers::CONTROL {
                if self.voice.recording() {
                    self.status_message =
                        Some("Pause dictation before opening the external editor.".into());
                    return None;
                }
                self.external_editor_requested = true;
                return None;
            }
            if self
                .composer
                .key(&mut self.draft, key, modifiers, self.composer_width.get())
            {
                return None;
            }
        }
        if modifiers.is_empty() && scroll::page_key(key) {
            match self.editor {
                InputMode::Normal => return self.scroll_workspace(key),
                InputMode::ContextMenu => {
                    let last = crate::workspace::menu_items(self).len().saturating_sub(1);
                    self.step_list(Pane::Menu, key);
                    self.menu_selection =
                        scroll::position(key, self.menu_selection, last, self.visible(Pane::Menu))?;
                }
                InputMode::Search => self.session_page(key),
                InputMode::Composer => {}
            }
            return None;
        }
        let name = match key {
            KeyCode::Char(c) => c.to_string(),
            KeyCode::Backspace => "Backspace".into(),
            KeyCode::Enter => "Enter".into(),
            KeyCode::Esc => "Esc".into(),
            KeyCode::Tab => "Tab".into(),
            KeyCode::Down => "Down".into(),
            KeyCode::Up => "Up".into(),
            KeyCode::Left => "Left".into(),
            KeyCode::Right => "Right".into(),
            _ => return None,
        };
        let intent = resolve_key_intent(&KeyStroke {
            key: name,
            mode: self.editor,
            ctrl: modifiers.contains(KeyModifiers::CONTROL),
            meta: modifiers.contains(KeyModifiers::SUPER),
            alt: modifiers.contains(KeyModifiers::ALT),
            shift: modifiers.contains(KeyModifiers::SHIFT),
        });
        if self.editor == InputMode::Normal {
            let destination = match intent {
                KeyIntent::SwitchTab(tab) => tab,
                KeyIntent::OpenSearch | KeyIntent::OpenComposer => WorkspaceTab::Sessions,
                _ => self.workspace,
            };
            if destination != self.workspace {
                self.mission_reading.clear();
                self.forum_view = None;
            }
        }
        if self.editor != InputMode::Normal {
            match intent {
                KeyIntent::Dismiss => {
                    if self.editor == InputMode::ContextMenu {
                        self.frame.borrow_mut().clear();
                        self.menu_selection = 0;
                    }
                    if self.editor == InputMode::Search {
                        self.browser.set_query("");
                        self.present();
                    }
                    if self.editor == InputMode::Composer {
                        self.mission_review = None;
                        self.voice_closing();
                        if !self.draft.is_empty() {
                            self.closed_prompt = Some(std::mem::take(&mut self.draft));
                        }
                    }
                    self.editor = InputMode::Normal;
                    self.expire_mark_menu();
                    self.draft.clear();
                }
                KeyIntent::Confirm => match self.editor {
                    InputMode::Search => self.editor = InputMode::Normal,
                    // `/voice` is the one slash command the composer answers itself; any
                    // other slash text goes to the session as typed.
                    InputMode::Composer if crate::voice::parse_command(&self.draft).is_some() => {
                        if let Some(command) = crate::voice::parse_command(&self.draft) {
                            self.voice_command(command);
                        }
                    }
                    InputMode::Composer if !self.draft.trim().is_empty() => {
                        return self.dispatch_draft();
                    }
                    InputMode::ContextMenu => {
                        match crate::workspace::menu_items(self)
                            .get(self.menu_selection)
                            .map(|(id, _)| id.as_str())
                        {
                            Some("session.chapters") => return self.open_chapters(),
                            Some("session.rex") => return self.open_in_rex(),
                            Some(id) if id.starts_with("mark.") => return self.select_mark(id),
                            Some("session.open") => {
                                self.editor = InputMode::Normal;
                                self.open_session_detail();
                            }
                            Some("composer.open") => self.open_composer(),
                            _ => {}
                        }
                    }
                    _ => {}
                },
                KeyIntent::SelectNext | KeyIntent::SelectPrev
                    if self.editor == InputMode::ContextMenu =>
                {
                    let count = crate::workspace::menu_items(self).len();
                    if count > 0 {
                        self.menu_selection = if intent == KeyIntent::SelectNext {
                            (self.menu_selection + 1) % count
                        } else {
                            (self.menu_selection + count - 1) % count
                        };
                    }
                }
                KeyIntent::SelectNext | KeyIntent::SelectPrev
                    if self.editor == InputMode::Search =>
                {
                    self.navigate_workspace(
                        if intent == KeyIntent::SelectNext {
                            KeyCode::Down
                        } else {
                            KeyCode::Up
                        },
                        false,
                    );
                }
                KeyIntent::Backspace => {
                    self.draft.pop();
                }
                KeyIntent::InsertText(c) => self.draft.push_str(&c),
                _ => {}
            }
            if self.editor == InputMode::Search {
                self.browser.set_query(&self.draft);
                self.present();
            }
            return None;
        }
        match intent {
            KeyIntent::SwitchTab(tab) => {
                self.close_original();
                self.detail_reader.clear();
                self.status_message = None;
                let entering = self.workspace != tab;
                if entering {
                    self.forum_index.reading.set(false);
                }
                self.work.returning = false;
                self.workspace = tab;
                self.lifecycle_focused = false;
                self.frame.borrow_mut().clear();
                self.workspace_page = None;
                self.page_scroll.set(0);
                return match tab {
                    WorkspaceTab::Forum => {
                        if entering {
                            self.enter_forum();
                        }
                        Some(TuiAction::LoadForum)
                    }
                    WorkspaceTab::Missions => Some(TuiAction::LoadMissions),
                    WorkspaceTab::Plugins => Some(TuiAction::LoadPlugins),
                    _ => None,
                };
            }
            KeyIntent::OpenComposer | KeyIntent::OpenSearch => {
                self.close_original();
                self.status_message = None;
                self.workspace = WorkspaceTab::Sessions;
                if intent == KeyIntent::OpenSearch {
                    self.detail_reader.clear();
                    self.detail_open = false;
                    self.editor = InputMode::Search;
                    self.draft = self.browser.query().to_string();
                } else {
                    self.open_composer();
                }
                return None;
            }
            _ => {}
        }
        if self.workspace == WorkspaceTab::Forum && self.forum_index.reading.get() {
            // A refresh can invalidate pagination between two buffered
            // keypresses. Apply the reading guard to modified keys too.
            match intent {
                KeyIntent::Confirm | KeyIntent::SelectNext | KeyIntent::SelectPrev => return None,
                KeyIntent::CyclePane if modifiers.is_empty() => {
                    let page = self.viewport(Pane::Threads)?;
                    self.forum_selection = self.forum_index.visible_title(page)?;
                    self.forum_index.reading.set(false);
                    // Enter must see the newly highlighted title first.
                    self.forum_index.can_open.set(false);
                    return None;
                }
                KeyIntent::Dismiss => {
                    self.forum_index.reading.set(false);
                    return None;
                }
                _ => {}
            }
        }
        if self.workspace != WorkspaceTab::Pool {
            match intent {
                KeyIntent::SelectNext => return self.navigate_workspace(KeyCode::Down, false),
                KeyIntent::SelectPrev => return self.navigate_workspace(KeyCode::Up, false),
                KeyIntent::CyclePane
                    if self.workspace == WorkspaceTab::Plugins
                        && self.workspace_page.is_none()
                        && !self.workspace_pages.is_empty()
                        && !self.plugins.is_empty() =>
                {
                    self.lifecycle_focused = !self.lifecycle_focused;
                }
                KeyIntent::Confirm if self.workspace == WorkspaceTab::Missions => {
                    if self.mission_detail {
                        return self.pass_key(KeyCode::Enter);
                    }
                    self.missions.get(self.mission_selection)?;
                    self.mission_detail = true;
                    self.page_scroll.set(0);
                    return self.refresh_passes();
                }
                KeyIntent::Dismiss if self.workspace == WorkspaceTab::Missions => {
                    self.mission_detail = false;
                    self.mission_history.clear();
                    self.recheck_mission_workflows();
                    if std::mem::take(&mut self.work.returning) {
                        self.workspace = WorkspaceTab::Sessions;
                        self.frame.borrow_mut().clear();
                    }
                    return None;
                }
                KeyIntent::CyclePane
                    if self.workspace == WorkspaceTab::Missions && self.mission_detail =>
                {
                    let source = &self.mission_reading.source;
                    source.set(!source.get());
                    self.page_scroll.set(0);
                }
                KeyIntent::Confirm
                    if self.workspace == WorkspaceTab::Plugins
                        && self.workspace_page.is_none()
                        && !self.lifecycle_active() =>
                {
                    return self
                        .workspace_pages
                        .get(self.page_selection)
                        .cloned()
                        .map(TuiAction::OpenWorkspacePage);
                }
                KeyIntent::Dismiss
                    if self.workspace == WorkspaceTab::Plugins && self.workspace_page.is_some() =>
                {
                    self.workspace_page = None;
                    self.page_scroll.set(0);
                    return Some(TuiAction::LoadPlugins);
                }
                KeyIntent::CyclePane
                    if self.workspace == WorkspaceTab::Forum
                        && self.forum_view.as_ref().is_some_and(|v| v.has_reading()) =>
                {
                    let view = self.forum_view.as_mut()?;
                    view.source = !view.source;
                    view.offset.set(0);
                }
                KeyIntent::Confirm
                    if self.workspace == WorkspaceTab::Forum && self.forum_index.can_open.get() =>
                {
                    self.forum_thread =
                        Some(self.forum_threads().get(self.forum_selection)?.id.clone());
                    self.forum_return_row = self.forum_index.title_row(self.forum_selection);
                    self.forum_cursors.clear();
                    return Some(TuiAction::LoadForum);
                }
                KeyIntent::Dismiss
                    if self.workspace == WorkspaceTab::Forum && self.forum_thread.is_some() =>
                {
                    self.forum_return_id = self.forum_thread.take();
                    self.forum_cursors.clear();
                    return Some(TuiAction::LoadForum);
                }
                KeyIntent::Confirm | KeyIntent::CyclePane
                    if self.workspace == WorkspaceTab::Sessions =>
                {
                    self.detail_open = self.sessions.viewport == ViewportClass::Compact
                        && !self.detail_open
                        && self.sessions.selected_task_id.is_some();
                    self.restrict_detail();
                }
                KeyIntent::Dismiss
                    if self.workspace == WorkspaceTab::Sessions
                        && self.sessions.viewport == ViewportClass::Compact
                        && self.detail_open =>
                {
                    self.detail_open = false
                }
                KeyIntent::Dismiss
                    if self.workspace == WorkspaceTab::Sessions
                        && !self.browser.query().is_empty() =>
                {
                    self.detail_open = false;
                    self.browser.set_query("");
                    self.present();
                }
                KeyIntent::OpenContextMenu
                    if self.workspace == WorkspaceTab::Sessions
                        && self.selected_task().is_some() =>
                {
                    // The previous menu's pointer rows expire before another
                    // session can receive a queued click.
                    self.expire_mark_menu();
                    self.frame.borrow_mut().clear();
                    self.menu_selection = 0;
                    self.editor = InputMode::ContextMenu
                }
                KeyIntent::ToggleGraphics => self.toggle_graphics(),
                KeyIntent::Quit => self.should_quit = true,
                _ => {}
            }
            return None;
        }
        match key {
            KeyCode::Char('j' | 'k') | KeyCode::Down | KeyCode::Up if modifiers.is_empty() => {
                self.navigate_workspace(key, false)
            }
            KeyCode::Left | KeyCode::Right
                if modifiers.is_empty() && self.frame.borrow().side_by_side =>
            {
                self.status_message = None;
                self.active_pane = if key == KeyCode::Left {
                    ActivePane::Pool
                } else {
                    ActivePane::Sessions
                };
                None
            }
            KeyCode::Tab => {
                self.status_message = None;
                self.active_pane = match self.active_pane {
                    ActivePane::Pool => ActivePane::Sessions,
                    ActivePane::Sessions => ActivePane::Pool,
                };
                None
            }
            KeyCode::Char('p') => {
                self.status_message = Some(PROBING_POOL.into());
                Some(TuiAction::ProbeNow)
            }
            // spec[impl ui.action.gesture]
            KeyCode::Char('r') if self.active_pane == ActivePane::Pool => self.try_open_reset_url(),
            KeyCode::Char('o')
                if modifiers.is_empty() && self.opencode == crate::OpenCodeLaunch::Offered =>
            {
                self.opencode = crate::OpenCodeLaunch::Requested;
                self.should_quit = true;
                None
            }
            KeyCode::Char('g') => {
                self.toggle_graphics();
                None
            }
            KeyCode::Char('q') => {
                self.should_quit = true;
                None
            }
            _ => None,
        }
    }

    fn toggle_graphics(&mut self) {
        self.graphics_mode = match self.graphics_mode {
            GraphicsMode::KittyGraphics => GraphicsMode::UnicodeTruecolor,
            GraphicsMode::UnicodeTruecolor => GraphicsMode::KittyGraphics,
        };
        self.status_message = Some(format!(
            "Switched graphics mode to {}",
            self.graphics_mode.badge()
        ));
    }

    pub(crate) fn can_reset(&self, account: &AccountRecord) -> bool {
        observed_usage(account, self.pool_now_secs())
            .is_some_and(|usage| usage.earned_reset_available)
    }

    fn try_open_reset_url(&mut self) -> Option<TuiAction> {
        let selected = self.selected_account_record()?;
        if !self.can_reset(selected) {
            // A persistent notice would hide the shortcut when a live reading restores it.
            self.status_message = None;
            return None;
        }

        let meta_key = format!("reset_url:{}", selected.id.0);
        let url = self
            .snapshot
            .metadata
            .get(&meta_key)
            .cloned()
            .unwrap_or_else(|| default_reset_url(selected.provider).to_string());

        self.status_message = Some(format!("Opening earned reset for {}", selected.label));
        Some(TuiAction::OpenResetUrl(url))
    }
}

// A refreshed snapshot can retain the previous reading after sign-out.
// Use the same observation for the meters, earned reset, and keyboard action.
pub(crate) fn observed_usage(account: &AccountRecord, now: u64) -> Option<&UsageSnapshot> {
    account.usage.as_ref().filter(|usage| {
        usage.observed_at_secs > 0
            && usage.observed_at_secs <= now
            && !matches!(account.readiness, AccountReadiness::SignedOut)
    })
}

fn default_reset_url(provider: ProviderKind) -> &'static str {
    match provider {
        ProviderKind::Claude => "https://claude.ai/settings/usage",
        ProviderKind::Codex => "https://chatgpt.com/codex/settings/usage",
        ProviderKind::Antigravity => "https://aistudio.google.com/usage",
    }
}

#[cfg(test)]
mod side_panel {
    use super::*;
    use ratatui::layout::Rect;

    fn working_list() -> (TuiState, Rect) {
        let mut state = TuiState::new(
            PoolSnapshot::default(),
            GraphicsMode::UnicodeTruecolor,
            "",
            "",
        );
        state.workspace = WorkspaceTab::Sessions;
        let area = Rect::new(0, 0, 52, 24);
        state.set_terminal_width(area.width);
        (state, area)
    }

    // spec[verify summary.media.render]
    #[test]
    fn visible_icons_include_a_valid_ninth_candidate_on_idle_refresh() {
        use sha2::{Digest, Sha256};
        let (mut state, mut area) = working_list();
        area.height = 60;
        state.graphics_mode = GraphicsMode::KittyGraphics;
        let png = tiny_skia::Pixmap::new(128, 128)
            .unwrap()
            .encode_png()
            .unwrap();
        let valid = format!("{:x}", Sha256::digest(&png));
        let rows = (1..=9)
            .map(|n| {
                let mut task = working_row(&n.to_string(), 10 - n);
                let sha = if n == 9 {
                    valid.clone()
                } else {
                    format!("{n:064x}")
                };
                task.facets.insert(
                    "session-art".into(),
                    serde_json::json!({"icon_sha256":sha, "fallback_glyph":"R"}),
                );
                task
            })
            .collect();
        state.update_tasks(rows);
        state.visual_update(area, false);
        let Some(TuiAction::LoadIcons(visible)) = state.icon_update(area) else {
            panic!()
        };
        assert_eq!(visible.last(), Some(&valid));
        assert_eq!(visible.len(), 9);
        for sha in &visible[..8] {
            state.cache_icon(sha.clone(), &png); // Wrong digest, keep the glyph.
        }
        state.visual_update(area, false);
        assert_eq!(state.icon_update(area), None);
        state.visual_update(area, true);
        assert_eq!(
            state.icon_update(area),
            Some(TuiAction::LoadIcons(visible.clone()))
        );
        let short = Rect { height: 18, ..area };
        assert!(!state.missing_icons(short).contains(&valid));
        state.handle_key(KeyCode::End);
        let after = state.missing_icons(short);
        assert!(after.contains(&valid) && !after.contains(&visible[0]));
        state.cache_icon(valid, &png);
        assert_eq!(state.missing_icons(area), visible[..8]);
        state.graphics_mode = GraphicsMode::UnicodeTruecolor;
        assert!(state.missing_icons(area).is_empty());
    }

    #[test]
    fn reordering_visible_sessions_can_finish_the_same_slot_request() {
        let (mut state, area) = working_list();
        state.update_tasks(vec![working_row("a", 3), working_row("b", 2)]);
        state.visual_update(area, false);
        let ids = state.last_visible.ids_for(Some("studio"));
        let request = state.session_slot_read(Some("studio"), &ids);
        state.handle_key(KeyCode::Down);
        state.visual_update(area, false);
        assert_ne!(ids, state.last_visible.ids_for(Some("studio")));
        assert!(state.finish_session_slots(&request, BTreeMap::new()));
        assert!(request != state.session_slot_read(Some("other"), &ids));
        state.handle_key(KeyCode::Enter);
        state.visual_update(area, false);
        assert!(!state.finish_session_slots(&request, BTreeMap::new()));
    }

    #[test]
    fn delayed_visual_cannot_follow_a_reused_id_or_replace_another_viewport() {
        let (mut state, area) = working_list();
        let first = working_row("a", 1);
        let values = || BTreeMap::from([("badge".into(), ViewNode::DefaultSlot)]);
        let batch = || BTreeMap::from([("a".into(), values()), ("".into(), values())]);
        state.update_tasks(vec![first.clone()]);
        state.visual_update(area, true);
        let request = state.session_slot_read(Some("studio"), &["a".into()]);
        let mut replacement = first;
        replacement.session_id = Some(vapor_proto::SessionId("replacement".into()));
        state.update_tasks(vec![replacement.clone()]);
        state.finish_session_slots(&request, batch());
        assert!(state.slot(Some(&replacement), "badge").is_none());
        assert!(state.slot(None, "badge").is_some());
        let request = state.session_slot_read(Some("studio"), &["a".into()]);
        state.workspace = WorkspaceTab::Forum;
        state.visual_update(area, false);
        state.finish_session_slots(&request, BTreeMap::new());
        assert!(state.slot(None, "badge").is_some());
    }

    fn working_row(id: &str, updated: u64) -> TaskRecord {
        serde_json::from_value(serde_json::json!({
            "id": id, "state":"working", "title":id, "project":"App", "provider":"codex",
            "prompt":"Check the app.", "cwd":"/demo", "rex_session":"desk", "headline":"Reading files",
            "created_at_secs":1, "updated_at_secs":updated, "host_id":"studio",
            "session_id": (id != "c").then(|| format!("s{id}")),
            "facets": {"vapor.native_session": {
                "provider": "codex", "id":format!("11111111-1111-1111-1111-11111111111{id}")
            }}
        })).unwrap()
    }

    // spec[verify session.grid.activity]
    #[test]
    fn working_rows_can_trade_places_without_dropping_a_pending_summary() {
        let (mut state, area) = working_list();
        let mut b = working_row("b", 22);
        let visible = |state: &TuiState| state.visible_sessions(area).ids_for(Some("studio"));
        state.update_tasks(vec![working_row("a", 39), b.clone(), working_row("c", 21)]);
        assert_eq!(visible(&state), ["a", "b", "c"]);
        let first = state.summary_query("studio", &visible(&state)).unwrap();
        assert!(first.query.tasks[1].reply_excerpt);
        assert!(!first.query.tasks[2].reply_excerpt);
        state.update_tasks(vec![working_row("a", 39), b.clone(), working_row("c", 23)]);
        assert_eq!(visible(&state), ["a", "c", "b"]);
        let moved = state.summary_query("studio", &visible(&state)).unwrap();
        assert!(first.is_current(&state));
        assert!(first == moved);
        assert!(state.apply_session_summaries(
            &first,
            Some(SessionSummaries {
                host_id: "studio".into(),
                sessions: vec![],
            })
        ));

        // Even inside one time bucket, changing a wrapper retires the old read.
        b.session_id = Some(vapor_proto::SessionId("other".into()));
        state.update_tasks(vec![working_row("a", 39), b, working_row("c", 23)]);
        let replaced = state.summary_query("studio", &visible(&state)).unwrap();
        assert!(!moved.is_current(&state));
        assert!(replaced != moved);
        state.summary_query("studio", &["a".into()]).unwrap();
        assert!(!replaced.is_current(&state));
    }

    // spec[verify session.grid.activity]
    #[test]
    fn working_rows_stay_bound_when_the_selection_is_outside_the_read() {
        let mut unbound = working_row("a", 39);
        unbound.facets.clear();
        // A remote selection can have the same ID as a local row.
        let mut remote = working_row("c", 39);
        remote.host_id = Some(HostId("laptop".into()));
        for (selected, expected_first) in
            [(remote, "b"), (unbound, "b"), (working_row("f", 39), "f")]
        {
            let (mut state, area) = working_list();
            let read_at = |state: &mut TuiState, t| {
                state.update_tasks(vec![
                    selected.clone(),
                    working_row("b", 22),
                    working_row("c", t),
                ]);
                let task = state.selected_task().unwrap();
                assert_eq!(task.id, selected.id);
                assert_eq!(task.host_id, selected.host_id);
                let ids = state.visible_sessions(area).ids_for(Some("studio"));
                let order = if t < 22 { ["b", "c"] } else { ["c", "b"] };
                assert_eq!(ids[ids.len() - 2..], order);
                state.summary_query("studio", &ids).unwrap()
            };
            let first = read_at(&mut state, 21);
            let moved = read_at(&mut state, 23);
            assert!(first.is_current(&state), "selected {}", selected.id);
            assert!(first == moved);
            assert_eq!(first.query.tasks[0].task_id, expected_first);
        }
    }

    // spec[verify session.grid.activity]
    #[test]
    fn summary_reads_follow_rows_without_repeating_on_idle_paints() {
        let mut state = TuiState::new(
            PoolSnapshot::default(),
            GraphicsMode::UnicodeTruecolor,
            "",
            "",
        );
        state.workspace = WorkspaceTab::Sessions;
        let area = Rect::new(0, 0, 54, 15);
        state.set_terminal_width(area.width);
        assert!(state.visual_update(area, false).is_none());
        let rows = (1..=8).map(|i| serde_json::from_value(serde_json::json!({
            "id":i.to_string(), "state":"working", "title":"Review", "project":"Website", "provider":"codex",
            "prompt":"Review the page.", "cwd":"/demo", "rex_session":"desk", "headline":"Reading files",
            "created_at_secs":1, "updated_at_secs":3, "host_id":"studio", "session_id":format!("s{i}"),
        })).unwrap()).collect();
        state.update_tasks(rows);
        let Some(TuiAction::LoadSummaries(first)) = state.visual_update(area, false) else {
            panic!()
        };
        // The final line contains a fourth title. Its activity is below the fold.
        assert_eq!(first.ids_for(Some("studio")), ["1", "2", "3", "4"]);
        assert!(state.visual_update(area, false).is_none());
        assert_eq!(
            state.visual_update(area, true),
            Some(TuiAction::LoadVisuals(first))
        );
        assert!(state.visual_update(area, false).is_none());
        for _ in 0..4 {
            state.handle_key(KeyCode::Down);
        }
        let Some(TuiAction::LoadSummaries(next)) = state.visual_update(area, false) else {
            panic!()
        };
        assert_eq!(next.ids_for(Some("studio"))[0], "5");
        state.handle_key(KeyCode::Enter);
        let Some(TuiAction::LoadSummaries(detail)) = state.visual_update(area, false) else {
            panic!()
        };
        assert_eq!(detail.ids_for(Some("studio")), ["5"]);
        state.handle_key(KeyCode::Char('n'));
        assert!(state.visual_update(area, false).is_none());
        state.handle_key(KeyCode::Esc);
        assert_eq!(
            state.visual_update(area, false),
            Some(TuiAction::LoadSummaries(detail))
        );
        state.handle_key(KeyCode::Char('2'));
        assert!(state.visual_update(area, false).is_none());
        assert!(state.visual_update(area, true).is_none());
    }
}
