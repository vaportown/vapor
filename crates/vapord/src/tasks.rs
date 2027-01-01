// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! SQLite-backed `TaskStore` for dispatched Rex tasks.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use vapor_store::VaporStore;

use crate::home::needs::lost::{BEGAN, RETRY};
use crate::home::sessions::state_of;
use vapor_proto::connection::{CONNECTION_FACET, FOLDER_FACET, SPACE_FACET, Selection};
use vapor_proto::home::SessionState;
use vapor_proto::{
    AccountId, AdoptSessionRequest, AttachTaskRequest, AttentionKind, HostId, LOST_FACET,
    ModelTier, NATIVE_SESSION_FACET, PoolEvent, ProviderKind, SessionActivity, SessionId,
    TaskOrigin, TaskRecord, TaskState,
};

/// Tracks dispatched Rex tasks and updates their lifecycle from `PoolEvent`s.
#[derive(Debug, Default)]
pub struct TaskStore {
    tasks: BTreeMap<String, TaskRecord>,
    dirty: BTreeSet<String>,
    pub(crate) controlling_panes: BTreeSet<String>,
    /// A confirmed archive or automatic finish has reserved these sessions.
    /// New work must commit before the last snapshot or get a conflict.
    pub(crate) archiving_sessions: BTreeSet<String>,
}

/// Opening the pane again does not mean that the person has seen it.
const CUT_OFF: &str = "vapor.cut_off";
const EXIT_CODE: &str = "vapor.exit_code";
const STATE_SINCE: &str = "vapor.state_since_secs";
/// A login switch can return to the owner of the last saved turn before
/// any replacement saves its own. Keep this through daemon restarts.
const WAITING_FOR_CONVERSATION: &str = "vapor.waiting_for_conversation";
/// [usage.login] A copied transcript keeps old calls, but the new process
/// can't have started any of its helpers before it took over.
const HELPERS_SINCE: &str = "vapor.helpers_since_secs";

pub(crate) fn helpers_since(task: &TaskRecord) -> u64 {
    task.facets
        .get(HELPERS_SINCE)
        .and_then(serde_json::Value::as_u64)
        .unwrap_or_default()
        .max(task.created_at_secs)
}

/// What Home showed at dispatch when another client starts in place of the default.
/// The wrapper needs the original choice to return to it after a switch.
pub(crate) const STAND_IN: &str = "vapor.stand_in";

/// The two times agree at a state change and on records from earlier releases.
pub(crate) fn state_since(task: &TaskRecord) -> u64 {
    task.facets
        .get(STATE_SINCE)
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(task.updated_at_secs)
}

/// A fresh lease must advance the record's time for automatic summaries. Save
/// the start of the state the first time an update would overwrite it.
fn record_update(task: &mut TaskRecord, before: SessionState, at: u64) {
    if before == SessionState::Closed || before != state_of(task) {
        task.facets.remove(STATE_SINCE);
    } else if at != task.updated_at_secs {
        task.facets
            .entry(STATE_SINCE.into())
            .or_insert_with(|| task.updated_at_secs.into());
    }
    task.updated_at_secs = at;
}

/// Older records kept the exit code only in the headline.
pub(crate) fn exit_code(task: &TaskRecord) -> Option<i32> {
    match task.facets.get(EXIT_CODE) {
        Some(code) => code.as_i64()?.try_into().ok(),
        None => task
            .headline
            .strip_prefix("Exited with status ")?
            .parse()
            .ok(),
    }
}

fn matches_pin(task: &TaskRecord, selection: &Selection, space: &str, folder: &str) -> bool {
    task.provider == selection.source.provider()
        && task
            .account_id
            .as_ref()
            .is_some_and(|a| a.0 == selection.token())
        && vapor_proto::is_conversation_id(space)
        && folder.len() == 64
        && folder.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A terminal session has no saved prompt. A complete connection pin can
/// locate its conversation even if only the exit receipt reached the daemon.
pub(crate) fn leaves_nothing(task: &TaskRecord) -> bool {
    if task.origin != TaskOrigin::Terminal || task.facets.contains_key(NATIVE_SESSION_FACET) {
        return false;
    }
    let field = |key| task.facets.get(key).and_then(serde_json::Value::as_str);
    let (Some(saved), Some(space), Some(folder)) = (
        task.facets.get(CONNECTION_FACET),
        field(SPACE_FACET),
        field(FOLDER_FACET),
    ) else {
        return true;
    };
    task.session_id.is_none()
        || task.facets.contains_key(vapor_proto::RESUME_FACET)
        || !serde_json::from_value(saved.clone())
            .is_ok_and(|selection| matches_pin(task, &selection, space, folder))
}

pub(crate) fn cut_off(task: &TaskRecord) -> bool {
    task.facets.contains_key(CUT_OFF)
        || task.rex_block.is_some()
            && task
                .facets
                .get(LOST_FACET)
                .is_some_and(|lost| lost["working"] == true || lost["waiting"] == true)
}

/// Keep this separate from the loss record. Recovery can act on "working", but
/// neither an open request nor a mark on the list authorizes another turn.
pub(crate) fn back_in_rex(task: &mut TaskRecord) {
    if task.state == TaskState::Launching || state_of(task) == SessionState::Closed {
        task.facets.remove(STATE_SINCE);
    }
    task.facets.remove(EXIT_CODE);
    if task.facets.contains_key(LOST_FACET) && cut_off(task) {
        task.facets.insert(CUT_OFF.into(), true.into());
    }
    task.facets.remove(LOST_FACET);
}

pub(crate) fn seen(task: &mut TaskRecord, block: &str) {
    if task.rex_block.as_deref() == Some(block) && !task.facets.contains_key(LOST_FACET) {
        task.facets.remove(CUT_OFF);
    }
}

/// A wrapper repeats its registration after a daemon restart. Compare the
/// stored values so an omitted pane or a refreshed tier won't reset the age.
fn registration(task: &TaskRecord) -> impl PartialEq + use<> {
    (
        task.session_id.clone(),
        task.pid,
        task.rex_block.clone(),
        task.account_id.clone(),
        task.provider,
        task.facets.get(NATIVE_SESSION_FACET).cloned(),
    )
}

/// The first registration can arrive after discovery or even after the exit.
/// A connection has one conversation and never hands off to another login.
fn refresh_connection(task: &mut TaskRecord, account: &AccountId, native: Option<&str>) {
    if task.account_id.as_ref() == Some(account)
        && !task.facets.contains_key(NATIVE_SESSION_FACET)
        && let Some(id) = native.filter(|id| vapor_proto::is_conversation_id(id))
    {
        task.facets.insert(
            NATIVE_SESSION_FACET.into(),
            serde_json::json!({"provider": task.provider, "id": id, "account_id": account}),
        );
    }
}

/// Either the registration or the handoff can arrive first. Clear the
/// previous login's question and tier only once.
fn switched_to(task: &mut TaskRecord, account: &AccountId, at: u64) {
    if task.account_id.as_ref() == Some(account) {
        return;
    }
    task.facets.insert(HELPERS_SINCE.into(), at.into());
    if task.facets.contains_key(NATIVE_SESSION_FACET) {
        task.facets
            .insert(WAITING_FOR_CONVERSATION.into(), true.into());
    }
    task.facets.remove(STAND_IN);
    task.account_id = Some(account.clone());
    task.tier = None;
    if !matches!(task.state, TaskState::Exited | TaskState::Failed) {
        task.state = TaskState::Working;
        task.attention = None;
        task.headline = format!("Switched to {}", account.0);
    }
}

/// [queue.changed] A replacement wrapper can register on the same login
/// before the daemon notices the old process exited. Its prompt ended too.
fn register_again(task: &mut TaskRecord, account: &AccountId, pid: Option<u32>, at: u64) {
    switched_to(task, account, at);
    // A new local process may resume the same conversation. A retry or
    // a registration without a known local PID proves no replacement.
    if task.pid.zip(pid).is_some_and(|(old, new)| old != new) {
        task.facets.insert(HELPERS_SINCE.into(), at.into());
    }
    if task.pid != pid
        && task.attention.is_some()
        && matches!(task.state, TaskState::Working | TaskState::Waiting)
    {
        task.state = TaskState::Working;
        task.attention = None;
        task.headline = format!("Running on {}", account.0);
    }
    task.pid = pid;
}

/// [usage.line] A login can change before the first look at its transcript.
/// Keep the last conversations so their tokens and mission fuel count too.
pub(crate) const EARLIER: &str = "vapor.earlier_sessions";
const MOST_EARLIER: usize = 16;

fn keep_earlier(task: &mut TaskRecord, new: Option<&serde_json::Value>) {
    let old = task.facets.get(NATIVE_SESSION_FACET);
    let Some(old) = old.filter(|old| {
        new != Some(*old)
            && old["id"]
                .as_str()
                .is_some_and(vapor_proto::is_conversation_id)
    }) else {
        return;
    };
    let old = old.clone();
    let earlier = task.facets.entry(EARLIER.to_owned());
    let earlier = earlier.or_insert_with(|| serde_json::json!([]));
    if let Some(earlier) = earlier.as_array_mut() {
        earlier.retain(|one| *one != old);
        earlier.push(old);
        earlier.drain(..earlier.len().saturating_sub(MOST_EARLIER));
    }
}

/// The switch receipt and the registration can arrive in either order. Compare
/// with the saved conversation, since the active login can already be new.
fn note_registration(
    task: &mut TaskRecord,
    account: &AccountId,
    id: Option<&str>,
    same_wrapper: bool,
) {
    if same_wrapper
        && !id.is_some_and(vapor_proto::is_conversation_id)
        && let Some(owner) = crate::home::actions::subscription_provider(task)
        && crate::home::actions::conversation(task).is_some_and(|(saved, login)| {
            vapor_proto::is_conversation_id(saved)
                && !login.is_empty()
                && (owner != task.provider
                    || login != account.0
                    || task.facets.contains_key(WAITING_FOR_CONVERSATION))
        })
    {
        back_in_rex(task);
        return;
    }
    note_conversation(task, task.provider, account, id);
}

/// A lost wrapper may have selected a new login without saving a turn.
/// Keep the client and login that own the verified recovery record together.
pub(crate) fn restore_login(
    task: &mut TaskRecord,
    provider: ProviderKind,
    account: &AccountId,
    at: u64,
) {
    switched_to(task, account, at);
    task.facets.insert(HELPERS_SINCE.into(), at.into());
    if task.provider != provider {
        task.provider = provider;
        task.model = None;
    }
}

/// Record a conversation or clear it when its own login reports none.
pub(crate) fn note_conversation(
    task: &mut TaskRecord,
    provider: ProviderKind,
    account: &AccountId,
    id: Option<&str>,
) {
    back_in_rex(task);
    task.facets.remove(WAITING_FOR_CONVERSATION);
    let named = |id| serde_json::json!({"provider": provider, "id": id, "account_id": account});
    let new = id.map(named);
    keep_earlier(task, new.as_ref());
    match id.zip(new) {
        Some((id, new)) => {
            task.facets.insert(NATIVE_SESSION_FACET.to_owned(), new);
            // A session opened to resume a conversation resumes the copy the client made
            // of it from here on, so the record names the copy and the harness it is on.
            if provider == ProviderKind::Claude
                && vapor_proto::is_conversation_id(id)
                && let Some(resume) = task
                    .facets
                    .get_mut(vapor_proto::RESUME_FACET)
                    .and_then(serde_json::Value::as_object_mut)
            {
                resume.insert("id".to_owned(), id.into());
                resume.insert("account_id".to_owned(), account.0.clone().into());
            }
        }
        None => {
            task.facets.remove(NATIVE_SESSION_FACET);
        }
    }
}

fn adoption_folder(cwd: &str) -> String {
    Path::new(cwd.trim_end_matches('/'))
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| cwd.to_owned())
}

impl TaskStore {
    /// Creates an empty `TaskStore`.
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_database(db: &VaporStore) -> io::Result<Self> {
        let tasks: BTreeMap<String, TaskRecord> = db
            .list_tasks()
            .map_err(io::Error::other)?
            .into_iter()
            .map(|t| (t.id.clone(), t))
            .collect();
        Ok(Self {
            tasks,
            dirty: BTreeSet::new(),
            controlling_panes: BTreeSet::new(),
            archiving_sessions: BTreeSet::new(),
        })
    }

    pub fn refresh_synced(&mut self, key: &str, row: Option<TaskRecord>) {
        match row {
            Some(row) => {
                self.tasks.insert(key.into(), row);
            }
            None => {
                self.tasks.remove(key);
            }
        }
    }

    /// Captures every dirty task's current state (or `None` for a pending removal)
    /// so persistence can commit without holding the task-table lock.
    pub(crate) fn snapshot_dirty(&self) -> Vec<(String, Option<TaskRecord>)> {
        self.dirty
            .iter()
            .map(|id| (id.clone(), self.tasks.get(id).cloned()))
            .collect()
    }

    /// Clears each dirty id only when the in-memory entry still matches the
    /// snapshot that was written, preserving concurrent updates made during I/O.
    pub(crate) fn clear_persisted(&mut self, committed: &[(String, Option<TaskRecord>)]) {
        for (id, written) in committed {
            if self.tasks.get(id) == written.as_ref() {
                self.dirty.remove(id);
            }
        }
    }

    /// Writes only pending mutations in one transaction. Unrelated rows inserted by other
    /// clients are preserved.
    pub fn flush(&mut self, db: &VaporStore, now: u64) -> io::Result<()> {
        let ops = self.snapshot_dirty();
        if ops.is_empty() {
            return Ok(());
        }
        db.apply_task_batch(&ops, now).map_err(io::Error::other)?;
        self.clear_persisted(&ops);
        Ok(())
    }

    fn newest_first(a: &TaskRecord, b: &TaskRecord) -> std::cmp::Ordering {
        b.updated_at_secs
            .cmp(&a.updated_at_secs)
            .then_with(|| b.created_at_secs.cmp(&a.created_at_secs))
            .then_with(|| a.id.cmp(&b.id))
    }

    /// Lists all retained tasks ordered by most recently updated first.
    pub fn list(&self) -> Vec<TaskRecord> {
        self.list_matching(|_| true)
    }

    pub(crate) fn list_matching(&self, include: impl Fn(&TaskRecord) -> bool) -> Vec<TaskRecord> {
        let mut rows: Vec<_> = self.records().filter(|task| include(task)).collect();
        rows.sort_by(|a, b| Self::newest_first(a, b));
        rows.into_iter().cloned().collect()
    }

    /// The first matching row in list order. A wrapper can have both a
    /// finished record and a running one, so filter before breaking ties.
    pub(crate) fn newest_for_wrapper(
        &self,
        wrapper: &str,
        include: impl Fn(&TaskRecord) -> bool,
    ) -> Option<&TaskRecord> {
        self.records()
            .filter(|task| {
                task.session_id.as_ref().is_some_and(|s| s.0 == wrapper) && include(task)
            })
            .min_by(|a, b| Self::newest_first(a, b))
    }

    pub(crate) fn records(&self) -> impl Iterator<Item = &TaskRecord> {
        self.tasks.values()
    }

    /// The id of the session record a wrapper session belongs to.
    pub fn id_for_session(&self, session_id: &str) -> Option<String> {
        self.tasks
            .values()
            .find(|t| t.session_id.as_ref().is_some_and(|s| s.0 == session_id))
            .map(|t| t.id.clone())
    }

    /// Looks up a task by ID.
    pub fn get(&self, id: &str) -> Option<TaskRecord> {
        self.by_id(id).cloned()
    }

    pub(crate) fn by_id(&self, id: &str) -> Option<&TaskRecord> {
        self.tasks.get(id)
    }

    /// Rex can close the pane before the wrapper reports its exit.
    pub(crate) fn accepts_work(&self, id: &str) -> bool {
        !self.archiving_sessions.contains(id)
            && self
                .by_id(id)
                .is_some_and(|t| crate::home::actions::ended(t).is_none())
    }

    /// Matches the local wrapper and pane that a control request observed. A
    /// second live claimant makes the target ambiguous until one session ends.
    pub(crate) fn current_pane_owner(
        &self,
        expected: &TaskRecord,
        host: &HostId,
    ) -> Option<&TaskRecord> {
        let current = self.tasks.get(&expected.id)?;
        let block = expected
            .rex_block
            .as_deref()
            .filter(|b| !b.trim().is_empty())?;
        if current.host_id.as_ref().is_some_and(|h| h != host)
            || current.host_id != expected.host_id
            || current.origin != expected.origin
            || current.session_id != expected.session_id
            || current.pid != expected.pid
            || current.rex_session != expected.rex_session
            || current.rex_window != expected.rex_window
            || current.rex_block != expected.rex_block
            || self.tasks.values().any(|other| {
                other.id != expected.id
                    && other.host_id.as_ref().is_none_or(|h| h == host)
                    && other.rex_block.as_deref() == Some(block)
                    && !matches!(other.state, TaskState::Exited | TaskState::Failed)
            })
        {
            return None;
        }
        Some(current)
    }

    /// A wrapper may move to another block while Rex acts on the old one. It
    /// cannot register a new owner of that same block until the action returns.
    pub(crate) fn allow_pane_registration(
        &self,
        block: Option<&str>,
        existing: Option<&str>,
    ) -> io::Result<()> {
        if self.controlling_panes.is_empty() {
            return Ok(());
        }
        let target = block.map(str::trim).filter(|b| !b.is_empty()).or_else(|| {
            existing
                .and_then(|id| self.tasks.get(id))
                .and_then(|task| task.rex_block.as_deref())
        });
        if target.is_some_and(|block| self.controlling_panes.contains(block)) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Rex is controlling this pane; retry registration",
            ));
        }
        Ok(())
    }

    /// Inserts or replaces a task, and marks it for persistence.
    pub fn upsert(&mut self, task: TaskRecord) {
        self.dirty.insert(task.id.clone());
        let id = task.id.clone();
        self.tasks.insert(id.clone(), task);
    }

    /// Attaches a live PTY process/session/account to an existing task. The wrapper's
    /// process is watched only when it runs on `host`, this daemon's own installation.
    pub fn attach(
        &mut self,
        id: &str,
        req: &AttachTaskRequest,
        host: Option<&HostId>,
        tier: Option<ModelTier>,
        now_secs: u64,
    ) -> Option<TaskRecord> {
        let provider = self.tasks.get(id)?.provider;
        self.attach_registered(
            id,
            req,
            host,
            tier.map(|tier| (provider, Some(tier))),
            now_secs,
            None,
        )
    }

    pub(crate) fn attach_registered(
        &mut self,
        id: &str,
        req: &AttachTaskRequest,
        host: Option<&HostId>,
        route: Option<(ProviderKind, Option<ModelTier>)>,
        now_secs: u64,
        launch: Option<&vapor_proto::dispatch::Launched>,
    ) -> Option<TaskRecord> {
        use vapor_proto::dispatch::Launched;
        let task = self.tasks.get_mut(id)?;
        // A native resume registers before starting Claude. The first wrapper
        // owns the intent, and a retired intent must refuse a delayed wrapper.
        if task.resumes_native_conversation()
            && (matches!(task.state, TaskState::Exited | TaskState::Failed)
                || task
                    .session_id
                    .as_ref()
                    .is_some_and(|owner| owner != &req.session_id))
        {
            return None;
        }

        // Repeating a registration from the same wrapper and login preserves newer activity.
        let registering_again = task.session_id.as_ref() == Some(&req.session_id);
        if registering_again && task.uses_connection() {
            refresh_connection(task, &req.account_id, req.native_session_id.as_deref());
            self.dirty.insert(task.id.clone());
            return Some(task.clone());
        }
        let before = state_of(task);
        let previous = registration(task);
        let same_login = registering_again && task.account_id.as_ref() == Some(&req.account_id);
        let pid = watched_pid(req.pid, req.host_id.as_ref(), host);
        if registering_again {
            register_again(task, &req.account_id, pid, now_secs);
        } else {
            if task.facets.contains_key(NATIVE_SESSION_FACET) {
                task.facets.insert(HELPERS_SINCE.into(), now_secs.into());
            }
            task.account_id = Some(req.account_id.clone());
            task.pid = pid;
        }
        if let Some(ran) = launch {
            task.facets.remove(STAND_IN);
            task.facets
                .insert(Launched::FACET.into(), serde_json::json!(ran));
        } else if !same_login {
            task.facets.remove(Launched::FACET);
        }
        task.session_id = Some(req.session_id.clone());
        // Only registration proves the wrapper started in the new pane.
        task.facets.remove(RETRY);
        if let Some((provider, tier)) = route {
            task.provider = provider;
            task.tier = tier.or(task.tier);
        }
        // A resume may already have registered its conversation before the child ran.
        if launch.is_none() || !same_login || req.native_session_id.is_some() {
            note_registration(
                task,
                &req.account_id,
                req.native_session_id.as_deref(),
                registering_again,
            );
        }
        if let Some(block) = req
            .rex_block
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            task.rex_block = Some(block.to_string());
        }
        if !registering_again {
            task.state = TaskState::Working;
            task.attention = None;
            task.headline = format!("Running on {}", req.account_id.0);
        }
        if registration(task) != previous {
            record_update(task, before, now_secs);
        }
        self.dirty.insert(task.id.clone());
        Some(task.clone())
    }

    /// Update the same record under the registration lock. A claim before the first
    /// spawn, or a wrapper that predates this field, leaves the last settings intact.
    pub(crate) fn keep_options(
        &mut self,
        mut task: TaskRecord,
        choices: vapor_providers::session_options::Choices,
    ) -> TaskRecord {
        use vapor_proto::dispatch::Started;
        use vapor_providers::session_options::{FACET, LEFT_OUT};
        if let Some(binding) = choices.connection {
            let vapor_proto::connection::Pinned {
                selection,
                space,
                folder_key,
            } = *binding;
            if matches_pin(&task, &selection, &space, &folder_key) {
                task.facets
                    .entry(CONNECTION_FACET.to_owned())
                    .or_insert_with(|| serde_json::json!(selection));
                task.facets
                    .entry(SPACE_FACET.to_owned())
                    .or_insert_with(|| space.into());
                task.facets
                    .entry(FOLDER_FACET.to_owned())
                    .or_insert_with(|| folder_key.into());
                if task.state == TaskState::Working && task.headline.starts_with("Running on ") {
                    task.model = Some(selection.model.clone());
                    task.headline = format!("{} · {}", selection.id, selection.model);
                }
            }
        }
        let left_out = Some(choices.left_out).filter(|names| !names.is_empty());
        let said = [
            (LEFT_OUT, left_out.map(Into::into)),
            (
                Started::FACET,
                choices.choice.map(|choice| choice.kept_up()),
            ),
            (FACET, choices.options.map(|all| serde_json::json!(all))),
        ];
        for (facet, value) in said {
            if let Some(value) = value {
                task.facets.insert(facet.into(), value);
            }
        }
        self.upsert(task.clone());
        task
    }

    /// Adoption keeps the automatic topic of the same wrapper.
    pub(crate) fn adoption_title(&self, req: &AdoptSessionRequest) -> String {
        self.tasks
            .values()
            .find(|task| task.session_id.as_ref() == Some(&req.session_id))
            .map(|task| task.title.clone())
            .unwrap_or_else(|| adoption_folder(&req.cwd))
    }

    /// Registers (or refreshes) the task for a session a person started in their own
    /// terminal. Idempotent per session: an account switch re-adopts the same task.
    pub fn adopt(
        &mut self,
        req: &AdoptSessionRequest,
        host_id: Option<HostId>,
        tier: Option<ModelTier>,
        now_secs: u64,
    ) -> TaskRecord {
        let title = self.adoption_title(req);
        self.adopt_with_title(req, host_id, tier, now_secs, title)
    }

    pub(crate) fn adopt_with_title(
        &mut self,
        req: &AdoptSessionRequest,
        host_id: Option<HostId>,
        tier: Option<ModelTier>,
        now_secs: u64,
        title: String,
    ) -> TaskRecord {
        let clean = |value: &Option<String>| {
            value
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        if let Some(task) = self
            .tasks
            .values_mut()
            .find(|t| t.session_id.as_ref() == Some(&req.session_id))
        {
            if task.uses_connection() {
                if task.provider == req.provider && task.cwd == req.cwd {
                    refresh_connection(task, &req.account_id, req.native_session_id.as_deref());
                }
                self.dirty.insert(task.id.clone());
                return task.clone();
            }
            let before = state_of(task);
            let previous = registration(task);
            task.title = title;
            let pid = watched_pid(req.pid, req.host_id.as_ref(), host_id.as_ref());
            register_again(task, &req.account_id, pid, now_secs);
            task.provider = req.provider;
            note_registration(
                task,
                &req.account_id,
                req.native_session_id.as_deref(),
                true,
            );
            if tier.is_some() {
                task.tier = tier;
            }
            if let Some(block) = clean(&req.rex_block) {
                task.rex_block = Some(block);
            }
            if registration(task) != previous {
                record_update(task, before, now_secs);
            }
            self.dirty.insert(task.id.clone());
            return task.clone();
        }

        let task = TaskRecord {
            id: format!("session-{}", req.session_id.0),
            prompt: String::new(),
            title,
            provider: req.provider,
            cwd: req.cwd.clone(),
            project: adoption_folder(&req.cwd),
            rex_session: clean(&req.rex_session).unwrap_or_default(),
            rex_window: None,
            rex_block: clean(&req.rex_block),
            account_id: Some(req.account_id.clone()),
            session_id: Some(req.session_id.clone()),
            pid: watched_pid(req.pid, req.host_id.as_ref(), host_id.as_ref()),
            state: TaskState::Working,
            headline: format!("Running on {}", req.account_id.0),
            created_at_secs: now_secs,
            updated_at_secs: now_secs,
            host_id,
            tier,
            model: None,
            attention: None,
            origin: TaskOrigin::Terminal,
            facets: BTreeMap::new(),
        };
        let mut task = task;
        note_conversation(
            &mut task,
            req.provider,
            &req.account_id,
            req.native_session_id.as_deref(),
        );
        self.upsert(task.clone());
        task
    }

    /// Marks a session failed when its wrapper vanished without reporting an exit.
    /// One that [`leaves_nothing`] is forgotten.
    pub fn session_lost(&mut self, session_id: &SessionId, now_secs: u64) -> Option<TaskRecord> {
        self.lost_with_recovery(session_id, now_secs, None)
    }

    pub(crate) fn lost_with_recovery(
        &mut self,
        session_id: &SessionId,
        now_secs: u64,
        saved: Option<&str>,
    ) -> Option<TaskRecord> {
        let id = self
            .tasks
            .values()
            .find(|t| {
                t.session_id.as_ref() == Some(session_id)
                    && !matches!(t.state, TaskState::Exited | TaskState::Failed)
            })
            .map(|t| t.id.clone())?;
        let task = self.tasks.get_mut(&id)?;
        let working = task.state == TaskState::Working && task.attention.is_none();
        let waiting = task.state == TaskState::Waiting || task.attention.is_some();
        let limited = task
            .attention
            .as_ref()
            .is_some_and(|attention| attention.kind == AttentionKind::Limit);
        if let (Some(id), Some(account)) = (saved, task.conversation_account()) {
            // The reaper checked this exact conversation under the task lock.
            // Without a saved ID, only the active login could have matched.
            let provider = task.conversation_provider().unwrap_or(task.provider);
            restore_login(task, provider, &account, now_secs);
            note_conversation(task, provider, &account, Some(id));
            // Its pane went away because its program had ended. The person closed nothing.
            task.facets.remove(crate::home::actions::ENDED);
            task.facets.remove(crate::home::finish::FACET);
        }
        task.state = TaskState::Failed;
        task.facets.remove(STATE_SINCE);
        task.attention = None;
        let mut lost = serde_json::json!({
            "at": now_secs, "working": working, "rex_recovery": saved.is_some(),
        });
        if waiting {
            lost["waiting"] = true.into();
        }
        // It has a turn to finish. The recovery goes on with it.
        if limited {
            lost["limit"] = true.into();
        }
        // The recovery decides about the others, and compares their whole record.
        if saved.is_none() {
            lost[BEGAN] = session_id.began().into();
        }
        task.facets.insert(LOST_FACET.to_owned(), lost);
        task.headline = if task.resumable_conversation().is_some() {
            "Cut off".into()
        } else {
            "Session ended unexpectedly".into()
        };
        task.updated_at_secs = now_secs;
        self.dirty.insert(task.id.clone());
        let task = task.clone();
        if leaves_nothing(&task) {
            self.tasks.remove(&id);
        }
        Some(task)
    }

    /// Settles a task whose Rex pane was closed: it finished, it did not fail, and it stays
    /// listed (as closed) whatever started it, so old sessions can be found again.
    /// Returns the task when it changed.
    pub fn close(&mut self, id: &str, headline: &str, now_secs: u64) -> Option<TaskRecord> {
        let task = self.tasks.get_mut(id)?;
        if task.state == TaskState::Exited && task.headline == headline {
            return None;
        }
        task.state = TaskState::Exited;
        task.facets.remove(STATE_SINCE);
        task.attention = None;
        task.headline = headline.to_string();
        task.updated_at_secs = now_secs;
        self.dirty.insert(task.id.clone());
        Some(task.clone())
    }

    /// Removes a task by ID, returning `true` if it existed.
    pub fn remove(&mut self, id: &str) -> bool {
        let removed = self.tasks.remove(id).is_some();
        if removed {
            self.dirty.insert(id.to_owned());
        }
        removed
    }

    /// Apply the wrapper's exit, whether reported live or found after a daemon outage.
    pub(crate) fn session_ended(
        &mut self,
        id: &str,
        exit_code: i32,
        now_secs: u64,
    ) -> Option<TaskRecord> {
        let task = self.tasks.get_mut(id)?;
        // Closing the pane can cause the hangup. Keep the person's action in that case.
        if is_closed(task) {
            return None;
        }
        task.state = if exit_code == 0 {
            TaskState::Exited
        } else {
            TaskState::Failed
        };
        task.attention = None;
        task.facets.remove(STATE_SINCE);
        task.facets.insert(EXIT_CODE.into(), exit_code.into());
        task.headline = vapor_proto::dispatch::exit_message(exit_code).into();
        task.updated_at_secs = now_secs;
        self.dirty.insert(task.id.clone());
        Some(task.clone())
    }

    /// Applies a `PoolEvent` (`LeaseAcquired`, `SessionStarted`, `LimitHit`, `HandoffCommitted`,
    /// `SessionStatus`, `SessionEnded`) to any matching task (by `session_id`), returning the
    /// updated `TaskRecord` if changed.
    pub fn apply_pool_event(&mut self, event: &PoolEvent, now_secs: u64) -> Option<TaskRecord> {
        self.apply_pool_event_with_prompt_change(event, now_secs)
            .map(|(task, _)| task)
    }

    /// [queue.changed] Report a replacement within the same kind of prompt.
    /// A new start time alone can be another report of the same prompt.
    pub(crate) fn apply_pool_event_with_prompt_change(
        &mut self,
        event: &PoolEvent,
        now_secs: u64,
    ) -> Option<(TaskRecord, bool)> {
        let mut replaced = false;
        match event {
            PoolEvent::LeaseAcquired(lease) => {
                let task = self
                    .tasks
                    .values_mut()
                    .find(|t| t.session_id.as_ref() == Some(&lease.session_id))?;
                // A replacement reserves capacity before it can accept the
                // handoff. If admission fails the original client keeps running.
                if task.account_id.as_ref().is_some_and(|active| {
                    active != &lease.account_id || task.provider != lease.provider
                }) {
                    return None;
                }
                let before = state_of(task);
                task.account_id = Some(lease.account_id.clone());
                task.provider = lease.provider;
                task.tier = Some(lease.tier);
                record_update(task, before, lease.acquired_at_secs.max(now_secs));
                self.dirty.insert(task.id.clone());
                Some(task.clone())
            }
            PoolEvent::SessionStarted {
                session_id,
                account_id,
                provider,
                started_at_secs,
                ..
            } => {
                let task = self
                    .tasks
                    .values_mut()
                    .find(|t| t.session_id.as_ref() == Some(session_id))?;
                let before = state_of(task);
                task.account_id = Some(account_id.clone());
                task.provider = *provider;
                task.facets.remove(EXIT_CODE);
                task.state = TaskState::Working;
                task.attention = None;
                task.headline = format!("Running on {}", account_id.0);
                record_update(task, before, (*started_at_secs).max(now_secs));
                self.dirty.insert(task.id.clone());
                Some(task.clone())
            }
            PoolEvent::LimitHit {
                session_id,
                reason,
                resolved_by_reset: false,
                ..
            } => {
                // A limit starts an automatic account switch; the task only needs a person
                // if that switch fails, which the wrapper reports as `SessionStatus`.
                let task = self
                    .tasks
                    .values_mut()
                    .find(|t| t.session_id.as_ref() == Some(session_id))?;
                if matches!(task.state, TaskState::Exited | TaskState::Failed) {
                    return None;
                }
                let before = state_of(task);
                task.state = TaskState::Working;
                task.attention = None;
                task.headline = format!("Switching harness: {reason}");
                record_update(task, before, now_secs);
                self.dirty.insert(task.id.clone());
                Some(task.clone())
            }
            PoolEvent::SessionStatus {
                session_id,
                activity,
                attention,
                detail,
            } => {
                let task = self
                    .tasks
                    .values_mut()
                    .find(|t| t.session_id.as_ref() == Some(session_id))?;
                if matches!(task.state, TaskState::Exited | TaskState::Failed) {
                    return None;
                }
                let (state, attention) = match (activity, attention) {
                    (SessionActivity::NeedsYou, Some(attention)) => {
                        (TaskState::Waiting, Some(attention.clone()))
                    }
                    // "Needs you" without a reason is not actionable; show it as idle.
                    (SessionActivity::NeedsYou | SessionActivity::Idle, _) => {
                        (TaskState::Idle, None)
                    }
                    // An agent can continue its turn while a question waits above the editor.
                    (SessionActivity::Working, attention) => (
                        TaskState::Working,
                        attention
                            .as_ref()
                            .filter(|a| a.kind == AttentionKind::Question)
                            .cloned(),
                    ),
                };
                let headline = match (&attention, detail) {
                    (Some(attention), _) => attention.message.clone(),
                    (None, Some(detail)) => detail.clone(),
                    (None, None) => match state {
                        TaskState::Idle => "Ready".to_string(),
                        // [queue.changed] A prompt ends even when the client
                        // doesn't name the activity that follows it.
                        TaskState::Working if task.attention.is_some() => {
                            vapor_proto::LiveActivity::Working.label().into()
                        }
                        _ => task.headline.clone(),
                    },
                };
                // Registration, SessionStarted, and wrapper switching also set Working.
                // Only a report from the client means the session has actually worked again.
                // [sessions.reopen]
                let switching = detail.as_deref() == Some(vapor_proto::SWITCHING_LOGIN)
                    || headline.starts_with("Switching harness: ");
                let resumed = state == TaskState::Working
                    && detail.as_deref() != Some(vapor_proto::AWAITING_CLIENT)
                    && !switching
                    && task.facets.remove(CUT_OFF).is_some();
                if !resumed
                    && task.state == state
                    && task.attention == attention
                    && task.headline == headline
                {
                    return None;
                }
                replaced = task
                    .attention
                    .as_ref()
                    .zip(attention.as_ref())
                    .is_some_and(|(old, new)| old.kind == new.kind && old.message != new.message);
                let before = state_of(task);
                task.state = state;
                task.attention = attention;
                task.headline = headline;
                record_update(task, before, now_secs);
                self.dirty.insert(task.id.clone());
                Some(task.clone())
            }
            PoolEvent::HandoffCommitted(receipt) => {
                let task = self
                    .tasks
                    .values_mut()
                    .find(|t| t.session_id.as_ref() == Some(&receipt.session_id))?;
                let before = state_of(task);
                switched_to(task, &receipt.to_account, receipt.committed_at_secs);
                task.provider = receipt.to_provider;
                record_update(task, before, receipt.committed_at_secs.max(now_secs));
                self.dirty.insert(task.id.clone());
                Some(task.clone())
            }
            PoolEvent::SessionEnded {
                session_id,
                exit_code,
                ..
            } => {
                let id = self.id_for_session(&session_id.0)?;
                self.session_ended(&id, *exit_code, now_secs)
            }
            _ => None,
        }
        .map(|task| (task, replaced))
    }
}

/// The lines a closed session shows, from `DaemonState`.
pub const CLOSED_IN_REX: &str = "Closed in Rex";
pub const CLOSED_FROM_VAPOR: &str = "Closed from Vapor";
/// Rex started the program of a session again, and its client isn't there yet.
pub(crate) const REOPENING: &str = "Reopening in Rex";

/// Whether a person closed this session's pane (in Rex or from Vapor).
pub fn is_closed(task: &TaskRecord) -> bool {
    task.state == TaskState::Exited
        && (task.headline == CLOSED_IN_REX || task.headline == CLOSED_FROM_VAPOR)
}

/// The pid to watch for a registering wrapper: its own, when it says it runs on this
/// daemon's installation. A pid from another machine, or from a wrapper that does not say
/// where it runs, names nothing here and is not kept.
fn watched_pid(
    pid: u32,
    wrapper_host: Option<&HostId>,
    daemon_host: Option<&HostId>,
) -> Option<u32> {
    match (wrapper_host, daemon_host) {
        (Some(wrapper), Some(daemon)) if wrapper == daemon && pid != 0 => Some(pid),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::{
        AccountId, AttentionKind, HandoffReceipt, ProviderKind, SessionId, SwapEpoch, TaskAttention,
    };

    fn sample_task(id: &str, updated_at: u64, state: TaskState) -> TaskRecord {
        TaskRecord {
            id: id.to_string(),
            prompt: "fix lint".to_string(),
            title: "fix-lint".to_string(),
            provider: ProviderKind::Claude,
            cwd: "/tmp/vapor".to_string(),
            project: "vapor".to_string(),
            rex_session: "vapor".to_string(),
            rex_window: Some("ci".to_string()),
            rex_block: Some("blk-1".to_string()),
            account_id: None,
            session_id: None,
            pid: None,
            state,
            headline: "Launching".to_string(),
            created_at_secs: updated_at,
            updated_at_secs: updated_at,
            host_id: None,
            tier: None,
            model: None,
            attention: None,
            origin: TaskOrigin::Dispatch,
            facets: BTreeMap::new(),
        }
    }

    #[test]
    fn wrapper_matches_keep_list_order_after_live_filter_and_replacement() {
        let mut store = TaskStore::new();
        for (id, wrapper, created, updated, state) in [
            ("unrelated", "other", 9, 10, TaskState::Working),
            ("newest", "same", 2, 9, TaskState::Exited),
            ("old", "same", 1, 7, TaskState::Working),
            ("b", "same", 3, 7, TaskState::Waiting),
            ("a", "same", 3, 7, TaskState::Idle),
            ("failed", "same", 4, 8, TaskState::Failed),
        ] {
            let mut row = sample_task(id, updated, state);
            row.created_at_secs = created;
            row.session_id = Some(SessionId(wrapper.into()));
            store.upsert(row);
        }
        let live = |t: &TaskRecord| !matches!(t.state, TaskState::Exited | TaskState::Failed);
        let ids = |rows: Vec<TaskRecord>| rows.into_iter().map(|t| t.id).collect::<Vec<_>>();
        assert_eq!(
            ids(store.list()),
            ["unrelated", "newest", "failed", "a", "b", "old"]
        );
        assert_eq!(
            ids(store.list_matching(live)),
            ["unrelated", "a", "b", "old"]
        );
        assert_eq!(
            store.newest_for_wrapper("same", |_| true).unwrap().id,
            "newest"
        );
        assert_eq!(store.newest_for_wrapper("same", live).unwrap().id, "a");
        assert!(store.newest_for_wrapper("missing", live).is_none());
        store.refresh_synced("a", Some(sample_task("a", 12, TaskState::Working)));
        assert_eq!(store.newest_for_wrapper("same", live).unwrap().id, "b");
        store.refresh_synced("b", None);
        assert_eq!(store.newest_for_wrapper("same", live).unwrap().id, "old");
    }

    #[test]
    fn a_resumed_session_follows_the_copy_its_client_made() {
        let (from, copy) = (
            "0f8e6c1a-1111-4222-8333-444455556666",
            "0f8e6c1a-9999-4222-8333-444455556666",
        );
        let mut task = sample_task("t", 1, TaskState::Launching);
        task.facets.insert(
            vapor_proto::RESUME_FACET.into(),
            serde_json::json!({"from": "lost", "id": from, "account_id": "claude:a"}),
        );
        let (b, c) = (AccountId("claude:b".into()), AccountId("claude:c".into()));
        note_conversation(&mut task, ProviderKind::Claude, &b, Some(copy));
        assert_eq!(
            task.facets[vapor_proto::RESUME_FACET],
            serde_json::json!({"from": "lost", "id": copy, "account_id": "claude:b"})
        );
        assert_eq!(task.facets[NATIVE_SESSION_FACET]["id"], copy);
        // Nothing that is not a Claude conversation id replaces it, and a switch that
        // names none leaves it.
        note_conversation(&mut task, ProviderKind::Claude, &c, Some("../x"));
        note_conversation(&mut task, ProviderKind::Claude, &c, None);
        assert_eq!(task.facets[vapor_proto::RESUME_FACET]["id"], copy);
        assert_eq!(
            task.facets[vapor_proto::RESUME_FACET]["account_id"],
            "claude:b"
        );
        // A session not opened to resume one gets no resume record.
        let mut plain = sample_task("p", 1, TaskState::Launching);
        note_conversation(&mut plain, ProviderKind::Claude, &b, Some(copy));
        assert!(!plain.facets.contains_key(vapor_proto::RESUME_FACET));
        // [usage.line] Preserve the earlier conversation for accounting, even
        // if the next wrapper has no ID. Never retain malformed paths.
        assert_eq!(
            task.facets[EARLIER],
            serde_json::json!([{
                "provider": "claude", "id": copy, "account_id": "claude:b"
            }])
        );
    }

    #[test]
    fn lifecycle_transitions_from_attach_and_pool_events() {
        let mut store = TaskStore::new();
        store.upsert(sample_task("task-1", 100, TaskState::Launching));

        let attached = store
            .attach(
                "task-1",
                &AttachTaskRequest {
                    native_session_id: None,
                    pid: 1234,
                    host_id: Some(this_host()),
                    session_id: SessionId("sess-1".into()),
                    account_id: AccountId("claude:a".into()),
                    rex_block: Some("blk-9".into()),
                },
                Some(&this_host()),
                Some(ModelTier::Frontier),
                105,
            )
            .expect("attached");
        assert_eq!(attached.tier, Some(ModelTier::Frontier));
        assert_eq!(attached.state, TaskState::Working);
        assert_eq!(attached.updated_at_secs, 105);
        assert_eq!(attached.pid, Some(1234));
        assert_eq!(attached.rex_block.as_deref(), Some("blk-9"));

        let limited = store
            .apply_pool_event(
                &PoolEvent::LimitHit {
                    session_id: SessionId("sess-1".into()),
                    account_id: AccountId("claude:a".into()),
                    provider: ProviderKind::Claude,
                    reason: "5h limit".into(),
                    resolved_by_reset: false,
                },
                110,
            )
            .expect("limit hit");
        assert_eq!(
            limited.state,
            TaskState::Working,
            "a limit starts an automatic switch; it is not a request for the person"
        );
        assert!(limited.headline.contains("5h limit"));
        assert_eq!(limited.attention, None);

        let swapped = store
            .apply_pool_event(
                &PoolEvent::HandoffCommitted(HandoffReceipt {
                    session_id: SessionId("sess-1".into()),
                    swap_epoch: SwapEpoch(1),
                    from_account: AccountId("claude:a".into()),
                    to_account: AccountId("codex:b".into()),
                    to_provider: ProviderKind::Codex,
                    committed_at_secs: 115,
                    reason: None,
                }),
                115,
            )
            .expect("handoff");
        assert_eq!(swapped.state, TaskState::Working);
        assert_eq!(swapped.provider, ProviderKind::Codex);
        assert_eq!(swapped.account_id, Some(AccountId("codex:b".into())));
        assert_eq!(swapped.tier, None);

        let ended = store
            .apply_pool_event(
                &PoolEvent::SessionEnded {
                    session_id: SessionId("sess-1".into()),
                    account_id: AccountId("codex:b".into()),
                    provider: ProviderKind::Codex,
                    cwd: "/tmp/vapor".into(),
                    exit_code: 0,
                    transcript_path: None,
                    duration_secs: 20,
                },
                125,
            )
            .expect("ended");
        assert_eq!(ended.state, TaskState::Exited);
    }

    #[test]
    fn a_dispatched_task_keeps_its_story_when_its_wrapper_registers_again_after_a_switch() {
        let mut store = attached_store();
        store
            .apply_pool_event(
                &PoolEvent::HandoffCommitted(HandoffReceipt {
                    session_id: SessionId("sess-1".into()),
                    swap_epoch: SwapEpoch(1),
                    from_account: AccountId("claude:a".into()),
                    to_account: AccountId("claude:b".into()),
                    to_provider: ProviderKind::Claude,
                    committed_at_secs: 110,
                    reason: None,
                }),
                110,
            )
            .expect("switched");
        // The same wrapper starts the next client.
        assert_eq!(store.get("task-1").unwrap().pid, Some(1234));

        let again = store
            .attach(
                "task-1",
                &AttachTaskRequest {
                    native_session_id: None,
                    pid: 1234,
                    host_id: Some(this_host()),
                    session_id: SessionId("sess-1".into()),
                    account_id: AccountId("claude:b".into()),
                    rex_block: None,
                },
                Some(&this_host()),
                None,
                111,
            )
            .expect("attached again");
        assert_eq!(again.pid, Some(1234));
        assert_eq!(again.account_id, Some(AccountId("claude:b".into())));
        assert_eq!(again.headline, "Switched to claude:b");
    }

    fn this_host() -> HostId {
        HostId("this-installation".into())
    }

    #[test]
    fn a_process_is_watched_only_on_the_daemons_own_installation() {
        let here = this_host();
        let elsewhere = HostId("another-machine".into());
        assert_eq!(watched_pid(77, Some(&here), Some(&here)), Some(77));
        // Another machine's pid names nothing here, or names somebody else's process.
        assert_eq!(watched_pid(77, Some(&elsewhere), Some(&here)), None);
        // A wrapper that does not say where it runs cannot be vouched for.
        assert_eq!(watched_pid(77, None, Some(&here)), None);
        assert_eq!(watched_pid(77, Some(&here), None), None);
        assert_eq!(watched_pid(0, Some(&here), Some(&here)), None);

        let mut store = TaskStore::new();
        let mut request = adopt_request("sess-far", "claude:a");
        request.host_id = Some(elsewhere);
        let task = store.adopt(&request, Some(here), None, 100);
        assert_eq!(task.pid, None);
    }

    fn adopt_request(session: &str, account: &str) -> AdoptSessionRequest {
        AdoptSessionRequest {
            native_session_id: None,
            pid: 4321,
            host_id: Some(this_host()),
            session_id: SessionId(session.into()),
            account_id: AccountId(account.into()),
            provider: ProviderKind::Claude,
            cwd: "/work/acme-api/".into(),
            rex_session: Some("  ".into()),
            rex_block: Some("blk-7".into()),
        }
    }

    fn connection() -> Selection {
        Selection {
            id: "work".into(),
            source: vapor_proto::connection::Source::ClaudeApi,
            model: "example".into(),
            payer: "Work".into(),
            revision: "ab".repeat(32),
        }
    }

    fn choices(space: &str) -> vapor_providers::session_options::Choices {
        vapor_providers::session_options::Choices {
            connection: Some(Box::new(vapor_proto::connection::Pinned {
                selection: connection(),
                space: space.into(),
                folder_key: "cd".repeat(32),
            })),
            ..Default::default()
        }
    }

    // [sessions.reopen]
    #[test]
    fn terminal_adoption_preserves_the_exact_connection_and_private_session_directory() {
        let mut store = TaskStore::new();
        let selection = connection();
        let space = "00000000-0000-4000-8000-000000000001";
        let mut req = adopt_request("one", &selection.token());
        let before = store.adopt(&req, Some(this_host()), None, 100);
        let first = store.keep_options(before, choices(space));
        assert_eq!(first.facets[CONNECTION_FACET], serde_json::json!(selection));
        assert_eq!(first.facets[SPACE_FACET], space);
        // After a restart the daemon may have an exit receipt but no report
        // of the native ID. Closed needs the same pin as after a lost wrapper.
        let mut restarted = TaskStore::new();
        restarted.upsert(first.clone());
        let ended = restarted.session_ended(&first.id, 0, 101).unwrap();
        assert!(!ended.facets.contains_key(LOST_FACET));
        assert!(!leaves_nothing(&ended));
        for key in [CONNECTION_FACET, FOLDER_FACET, SPACE_FACET] {
            let mut partial = ended.clone();
            partial.facets.remove(key);
            assert!(leaves_nothing(&partial));
        }
        let mut wrong = ended.clone();
        wrong.account_id = Some(AccountId("claude:a".into()));
        assert!(leaves_nothing(&wrong));
        restarted.upsert(first);
        let lost = restarted.session_lost(&req.session_id, 101).unwrap();
        assert_eq!(restarted.get(&lost.id), Some(lost));
        req.native_session_id = Some(space.to_owned());
        let refreshed = store.adopt(&req, Some(this_host()), None, 101);
        let kept = store.keep_options(refreshed, choices("00000000-0000-4000-8000-000000000002"));
        assert_eq!(kept.facets[SPACE_FACET], space);
        assert_eq!(kept.facets[NATIVE_SESSION_FACET]["id"], space);
        assert_eq!(
            kept.facets[NATIVE_SESSION_FACET]["account_id"],
            selection.token()
        );
    }

    // [sessions.reopen]
    #[test]
    fn late_connection_reports_can_only_supply_the_first_native_id() {
        let space = "00000000-0000-4000-8000-000000000001";
        let native = "11111111-2222-4333-8444-555555555555";
        for attach in [false, true] {
            let mut store = TaskStore::new();
            if attach {
                store.upsert(sample_task("task-1", 100, TaskState::Launching));
            }
            let register = |store: &mut TaskStore, id: Option<&str>, at| {
                let mut req = adopt_request("one", &connection().token());
                req.native_session_id = id.map(str::to_owned);
                let task = if attach {
                    let request = AttachTaskRequest {
                        pid: req.pid,
                        host_id: req.host_id,
                        session_id: req.session_id,
                        account_id: req.account_id,
                        rex_block: req.rex_block,
                        native_session_id: req.native_session_id,
                    };
                    store
                        .attach("task-1", &request, Some(&this_host()), None, at)
                        .unwrap()
                } else {
                    store.adopt(&req, Some(this_host()), None, at)
                };
                store.keep_options(task, choices(space))
            };
            let first = register(&mut store, None, 101);
            let reported = register(&mut store, Some(native), 102);
            assert_eq!(reported.facets[NATIVE_SESSION_FACET]["id"], native);
            assert_eq!(register(&mut store, None, 103), reported);
            assert_eq!(register(&mut store, Some(space), 104), reported);

            // The exit reached the daemon before the native ID.
            store.upsert(first.clone());
            let mut ended = store.session_ended(&first.id, 0, 105).unwrap();
            ended.facets.insert(
                NATIVE_SESSION_FACET.into(),
                reported.facets[NATIVE_SESSION_FACET].clone(),
            );
            assert_eq!(register(&mut store, Some(native), 106), ended);
            assert_eq!(register(&mut store, None, 107), ended);
        }
    }

    #[test]
    fn registration_time_tracks_the_wrapper_pane_login_and_conversation() {
        let mut store = TaskStore::new();
        let mut req = adopt_request("sess-1", "claude:a");
        let mut register = |req: &AdoptSessionRequest, at| {
            store
                .adopt(req, Some(this_host()), None, at)
                .updated_at_secs
        };
        assert_eq!(register(&req, 100), 100);
        req.pid += 1;
        assert_eq!(register(&req, 101), 101);
        req.rex_block = Some("blk-8".into());
        assert_eq!(register(&req, 102), 102);
        req.account_id = AccountId("claude:b".into());
        assert_eq!(register(&req, 103), 103);
        req.native_session_id = Some("conversation".into());
        assert_eq!(register(&req, 104), 104);
        // An omitted pane keeps the last known location.
        req.rex_block = None;
        assert_eq!(register(&req, 105), 104);
        assert_eq!(state_since(&store.get("session-sess-1").unwrap()), 100);
    }

    #[test]
    fn a_late_handoff_preserves_the_new_clients_question() {
        let mut store = TaskStore::new();
        let first = adopt_request("sess-1", "claude:a");
        let next = adopt_request("sess-1", "claude:b");
        store.adopt(&first, Some(this_host()), Some(ModelTier::Frontier), 110);
        let wait = status(
            SessionActivity::NeedsYou,
            Some((AttentionKind::Question, "Which file?")),
            None,
        );
        store.apply_pool_event(&wait, 111).unwrap();
        let moved = store.adopt(&next, Some(this_host()), None, 112);
        assert_eq!(moved.state, TaskState::Working);
        assert_eq!(moved.tier, None);
        assert_eq!(moved.attention, None);
        let current = store.apply_pool_event(&wait, 113).unwrap();
        let late = PoolEvent::HandoffCommitted(HandoffReceipt {
            session_id: next.session_id,
            swap_epoch: SwapEpoch(1),
            from_account: first.account_id,
            to_account: next.account_id,
            to_provider: next.provider,
            committed_at_secs: 112,
            reason: None,
        });
        let after = store.apply_pool_event(&late, 114).unwrap();
        assert_eq!(after.attention, current.attention);
        assert_eq!(after.state, TaskState::Waiting);
        assert_eq!(state_since(&after), 113);
        assert_eq!(after.updated_at_secs, 114);

        // Both are Waiting in the record, but the screen now shows a usage wait.
        let limit = status(
            SessionActivity::NeedsYou,
            Some((AttentionKind::Limit, "No room")),
            None,
        );
        let waiting = store.apply_pool_event(&limit, 115).unwrap();
        assert_eq!(state_since(&waiting), 115);
    }

    #[test]
    fn adopting_a_terminal_session_creates_one_task_and_tracks_needs_you() {
        let mut store = TaskStore::new();
        let task = store.adopt(
            &adopt_request("sess-1", "claude:a"),
            Some(this_host()),
            None,
            100,
        );
        assert_eq!(task.id, "session-sess-1");
        assert_eq!(task.title, "acme-api");
        assert_eq!(task.project, "acme-api");
        assert_eq!(task.rex_session, "", "blank Rex ids are dropped");
        assert_eq!(task.rex_block.as_deref(), Some("blk-7"));
        assert_eq!(task.origin, TaskOrigin::Terminal);
        assert_eq!(task.state, TaskState::Working);

        // An account switch: the daemon hears of the handoff, and then the wrapper registers
        // the same session again. Still one task, on the new account, with its process.
        let switched = store
            .apply_pool_event(
                &PoolEvent::HandoffCommitted(HandoffReceipt {
                    session_id: SessionId("sess-1".into()),
                    swap_epoch: SwapEpoch(1),
                    from_account: AccountId("claude:a".into()),
                    to_account: AccountId("claude:b".into()),
                    to_provider: ProviderKind::Claude,
                    committed_at_secs: 108,
                    reason: None,
                }),
                108,
            )
            .expect("switched");
        assert_eq!(switched.pid, Some(4321));
        let again = store.adopt(
            &adopt_request("sess-1", "claude:b"),
            Some(this_host()),
            Some(ModelTier::Frontier),
            110,
        );
        assert_eq!(again.id, task.id);
        assert_eq!(again.account_id, Some(AccountId("claude:b".into())));
        assert_eq!(again.tier, Some(ModelTier::Frontier));
        assert_eq!(again.updated_at_secs, switched.updated_at_secs);
        assert_eq!(helpers_since(&again), 108);
        assert_eq!(again.pid, Some(4321));
        assert_eq!(again.headline, "Switched to claude:b");
        assert_eq!(store.list().len(), 1);

        let asked = store
            .apply_pool_event(
                &status(
                    SessionActivity::NeedsYou,
                    Some((AttentionKind::Permission, "trust this folder")),
                    None,
                ),
                120,
            )
            .expect("needs you");
        assert_eq!(asked.state, TaskState::Waiting);
        assert_eq!(asked.origin, TaskOrigin::Terminal);
    }

    #[test]
    fn a_closed_pane_keeps_its_task_as_finished_and_a_late_exit_cannot_fail_it() {
        let mut store = TaskStore::new();
        let task = store.adopt(
            &adopt_request("sess-1", "claude:a"),
            Some(this_host()),
            None,
            100,
        );
        let closed = store.close(&task.id, "Closed in Rex", 200).expect("closed");
        assert_eq!(closed.state, TaskState::Exited);
        assert_eq!(closed.origin, TaskOrigin::Terminal);
        assert_eq!(closed.headline, "Closed in Rex");
        assert!(store.close(&task.id, "Closed in Rex", 201).is_none());

        let hangup = PoolEvent::SessionEnded {
            session_id: SessionId("sess-1".into()),
            account_id: AccountId("claude:a".into()),
            provider: ProviderKind::Claude,
            cwd: "/work".into(),
            exit_code: 129,
            transcript_path: None,
            duration_secs: 3,
        };
        assert!(store.apply_pool_event(&hangup, 202).is_none());
        let kept = store.get(&task.id).expect("still listed");
        assert_eq!(kept.state, TaskState::Exited);
        assert_eq!(kept.headline, "Closed in Rex");
    }

    #[test]
    fn a_lost_session_forgets_terminal_tasks_and_fails_dispatched_ones() {
        let mut store = TaskStore::new();
        store.adopt(
            &adopt_request("sess-1", "claude:a"),
            Some(this_host()),
            None,
            100,
        );
        let lost = store
            .session_lost(&SessionId("sess-1".into()), 200)
            .expect("lost");
        assert_eq!(lost.origin, TaskOrigin::Terminal);
        assert!(store.list().is_empty(), "nobody knows its conversation");
        assert!(
            store
                .session_lost(&SessionId("sess-1".into()), 201)
                .is_none()
        );

        let mut store = attached_store();
        let lost = store
            .session_lost(&SessionId("sess-1".into()), 200)
            .expect("lost");
        assert_eq!(lost.state, TaskState::Failed);
        assert_eq!(lost.headline, "Session ended unexpectedly");
        assert_eq!(store.get("task-1").unwrap().state, TaskState::Failed);
        assert!(
            store
                .session_lost(&SessionId("sess-1".into()), 201)
                .is_none(),
            "a finished task is not reported lost twice"
        );
    }

    #[test]
    fn lost_session_records_whether_it_was_waiting_before_the_sweep() {
        let mut store = TaskStore::new();
        let request = adopt_request("vapor-4321-10", "current");
        let mut task = store.adopt(&request, Some(this_host()), None, 10);
        for before in [
            TaskState::Working,
            TaskState::Waiting,
            TaskState::Idle,
            TaskState::Launching,
        ] {
            task.state = before;
            store.upsert(task.clone());
            let lost = store.session_lost(&request.session_id, 20).unwrap();
            let words = &lost.facets[LOST_FACET];
            assert_eq!(words["working"], before == TaskState::Working);
            assert_eq!(words["at"], 20);
            assert_eq!(words[BEGAN], 10);
            assert!(words.get("limit").is_none());
        }
        // A limit cut its turn off, and the sweep takes the attention away.
        task.state = TaskState::Waiting;
        task.attention = Some(vapor_proto::TaskAttention {
            kind: AttentionKind::Limit,
            message: "No login has room.".into(),
            since_secs: 15,
        });
        store.upsert(task);
        let lost = store.session_lost(&request.session_id, 20).unwrap();
        assert_eq!(lost.facets[LOST_FACET]["limit"], true);
        assert!(lost.attention.is_none());
    }

    #[test]
    fn a_lost_rex_conversation_survives_without_offering_claude_resume() {
        for provider in [ProviderKind::Codex, ProviderKind::Antigravity] {
            let mut store = TaskStore::new();
            let mut request = adopt_request("lost", "current");
            request.provider = provider;
            request.native_session_id = Some("11111111-2222-4333-8444-555555555555".into());
            let task = store.adopt(&request, Some(this_host()), None, 10);
            store
                .lost_with_recovery(
                    &request.session_id,
                    20,
                    request.native_session_id.as_deref(),
                )
                .unwrap();
            let lost = store
                .get(&task.id)
                .expect("keep the interrupted Rex session");
            assert_eq!(lost.state, TaskState::Failed);
            assert_eq!(lost.resumable_conversation(), None);
            assert_eq!(lost.facets[LOST_FACET]["rex_recovery"], true);
            assert!(lost.facets[LOST_FACET].get(BEGAN).is_none());

            // Without opt-in it waits for the person to open it again.
            store.upsert(task.clone());
            let lost = store.session_lost(&request.session_id, 20);
            assert_eq!(store.get(&task.id), lost);
        }
    }

    // [sessions.reopen] [usage.line] The first conversation the replacement
    // reports takes over once. Until then the old client owns the saved ID.
    #[test]
    fn a_blank_replacement_only_keeps_the_previous_id_until_its_own_arrives() {
        use ProviderKind::{Antigravity, Claude, Codex};
        let original_id = "0f8e6c1a-1111-4222-8333-444455556666";
        let replacement_id = "1f8e6c1a-1111-4222-8333-444455556666";
        let providers = [Claude, Codex, Antigravity];
        for (from, to) in providers
            .into_iter()
            .flat_map(|from| providers.map(|to| (from, to)))
        {
            let mut store = TaskStore::new();
            let mut request = adopt_request("switch", &format!("{}:a", from.as_str()));
            request.provider = from;
            request.native_session_id = Some(original_id.into());
            let first = store.adopt(&request, None, None, 100);
            let saved = &first.facets[NATIVE_SESSION_FACET];
            request.account_id = AccountId(format!("{}:b", to.as_str()));
            request.provider = to;
            for (at, native) in [(101, None), (102, Some("")), (103, Some("incomplete"))] {
                request.native_session_id = native.map(str::to_owned);
                let pending = store.adopt(&request, None, None, at);
                assert_eq!(pending.provider, to);
                assert_eq!(
                    pending.conversation_provider(),
                    Some(from),
                    "{from:?} to {to:?}"
                );
                assert_eq!(pending.conversation_account(), first.account_id);
                assert_eq!(pending.facets.get(NATIVE_SESSION_FACET), Some(saved));
                assert!(!pending.facets.contains_key(EARLIER));
            }
            // The replacement can itself hit a limit before its first
            // turn. A fresh client back on the original login still has
            // no conversation, even after a repeated registration.
            for receipt_first in [false, true] {
                let mut back = TaskStore::new();
                back.upsert(store.get(&first.id).unwrap());
                let mut original = request.clone();
                original.provider = from;
                original.account_id = first.account_id.clone().unwrap();
                original.native_session_id = None;
                let receipt = PoolEvent::HandoffCommitted(HandoffReceipt {
                    session_id: request.session_id.clone(),
                    swap_epoch: SwapEpoch(2),
                    from_account: request.account_id.clone(),
                    to_account: original.account_id.clone(),
                    to_provider: from,
                    committed_at_secs: 104,
                    reason: None,
                });
                if receipt_first {
                    back.apply_pool_event(&receipt, 104).unwrap();
                }
                back.adopt(&original, None, None, 105);
                if !receipt_first {
                    back.apply_pool_event(&receipt, 106).unwrap();
                }
                back.adopt(&original, None, None, 107);
                let closed = back.session_ended(&first.id, 0, 108).unwrap();
                assert_eq!(closed.facets.get(NATIVE_SESSION_FACET), Some(saved));
                assert!(!closed.facets.contains_key(EARLIER));
                assert!(!leaves_nothing(&closed));
            }
            let lost = store.session_lost(&request.session_id, 104).unwrap();
            assert_eq!(
                lost.resumable_conversation(),
                (from == Claude).then_some(original_id)
            );
            request.native_session_id = Some(replacement_id.into());
            for at in [105, 106] {
                let current = store.adopt(&request, None, None, at);
                assert_eq!(current.facets[NATIVE_SESSION_FACET]["id"], replacement_id);
                assert_eq!(
                    current.facets[NATIVE_SESSION_FACET]["provider"],
                    to.as_str()
                );
                assert_eq!(current.facets[EARLIER], serde_json::json!([saved]));
            }
            // Once a replacement has saved a turn it can clear its own ID.
            request.native_session_id = None;
            let cleared = store.adopt(&request, None, None, 107);
            assert!(!cleared.facets.contains_key(NATIVE_SESSION_FACET));
        }
    }

    #[test]
    fn a_lost_session_whose_conversation_is_known_can_be_resumed() {
        let conversation = "0f8e6c1a-1111-4222-8333-444455556666";
        // Closed can open the conversation directly.
        let mut store = TaskStore::new();
        store.upsert(sample_task("task-1", 100, TaskState::Launching));
        let mut attach = AttachTaskRequest {
            native_session_id: Some(conversation.into()),
            pid: 1234,
            host_id: Some(this_host()),
            session_id: SessionId("sess-1".into()),
            account_id: AccountId("claude:a".into()),
            rex_block: None,
        };
        let task = store
            .attach("task-1", &attach, Some(&this_host()), None, 105)
            .expect("attached");
        assert_eq!(
            task.facets[NATIVE_SESSION_FACET],
            serde_json::json!({"provider": "claude", "id": conversation, "account_id": "claude:a"})
        );
        assert_eq!(
            task.resumable_conversation(),
            None,
            "a live session is not resumable"
        );
        // After a switch the session runs another conversation on another account.
        attach.account_id = AccountId("claude:b".into());
        attach.native_session_id = Some("1f8e6c1a-1111-4222-8333-444455556666".into());
        store.attach("task-1", &attach, Some(&this_host()), None, 106);
        let lost = store
            .session_lost(&SessionId("sess-1".into()), 200)
            .expect("lost");
        assert_eq!(lost.state, TaskState::Failed);
        assert_eq!(
            lost.resumable_conversation(),
            Some("1f8e6c1a-1111-4222-8333-444455556666")
        );
        assert_eq!(lost.account_id, Some(AccountId("claude:b".into())));
        assert_eq!(lost.headline, "Cut off");

        // The same client can still clear its own conversation.
        let mut store = TaskStore::new();
        store.upsert(sample_task("task-1", 100, TaskState::Launching));
        attach.native_session_id = Some(conversation.into());
        store.attach("task-1", &attach, Some(&this_host()), None, 105);
        attach.native_session_id = None;
        let task = store
            .attach("task-1", &attach, Some(&this_host()), None, 106)
            .unwrap();
        assert!(!task.facets.contains_key(NATIVE_SESSION_FACET));

        // A session started by hand is kept, not forgotten, when it can be resumed.
        let mut store = TaskStore::new();
        let mut adopt = adopt_request("sess-2", "claude:a");
        adopt.native_session_id = Some(conversation.into());
        store.adopt(&adopt, Some(this_host()), None, 100);
        let lost = store
            .session_lost(&SessionId("sess-2".into()), 200)
            .expect("lost");
        assert_eq!(lost.origin, TaskOrigin::Terminal);
        assert_eq!(lost.resumable_conversation(), Some(conversation));
        assert_eq!(store.list().len(), 1);
        // It came back: no longer lost.
        let back = store.adopt(&adopt, Some(this_host()), None, 300);
        assert_eq!(back.resumable_conversation(), None);

        // Its terminal can be another one than Rex. Vapor reopens it in Rex.
        let mut store = TaskStore::new();
        let mut adopt = adopt_request("sess-3", "claude:a");
        adopt.native_session_id = Some(conversation.into());
        adopt.rex_block = None;
        store.adopt(&adopt, Some(this_host()), None, 100);
        store.session_lost(&SessionId("sess-3".into()), 200);
        assert_eq!(store.list().len(), 1);
    }

    fn attached_store() -> TaskStore {
        let mut store = TaskStore::new();
        store.upsert(sample_task("task-1", 100, TaskState::Launching));
        store
            .attach(
                "task-1",
                &AttachTaskRequest {
                    native_session_id: None,
                    pid: 1234,
                    host_id: Some(this_host()),
                    session_id: SessionId("sess-1".into()),
                    account_id: AccountId("claude:a".into()),
                    rex_block: None,
                },
                Some(&this_host()),
                None,
                105,
            )
            .expect("attached");
        store
    }

    fn status(
        activity: SessionActivity,
        attention: Option<(AttentionKind, &str)>,
        detail: Option<&str>,
    ) -> PoolEvent {
        PoolEvent::SessionStatus {
            session_id: SessionId("sess-1".into()),
            activity,
            attention: attention.map(|(kind, message)| TaskAttention {
                kind,
                message: message.to_string(),
                since_secs: 200,
            }),
            detail: detail.map(str::to_string),
        }
    }

    #[test]
    fn session_status_keeps_a_queued_question_while_work_continues() {
        let mut store = attached_store();
        let report = status(
            SessionActivity::Working,
            Some((AttentionKind::Question, "Open the question")),
            Some("Working"),
        );
        let asked = store.apply_pool_event(&report, 200).unwrap();
        assert_eq!(asked.state, TaskState::Working);
        assert_eq!(
            asked.attention.as_ref().map(|a| a.kind),
            Some(AttentionKind::Question)
        );
        assert!(store.apply_pool_event(&report, 201).is_none());
        let cleared = store
            .apply_pool_event(
                &status(SessionActivity::Working, None, Some("Working")),
                202,
            )
            .unwrap();
        assert_eq!(cleared.state, TaskState::Working);
        assert!(cleared.attention.is_none());
    }

    #[test]
    fn session_status_sets_and_clears_needs_you() {
        let mut store = attached_store();

        let asked = store
            .apply_pool_event(
                &status(
                    SessionActivity::NeedsYou,
                    Some((AttentionKind::Permission, "Allow Bash: cargo test")),
                    None,
                ),
                200,
            )
            .expect("needs you");
        assert_eq!(asked.state, TaskState::Waiting);
        assert_eq!(
            asked.attention.as_ref().map(|a| a.kind),
            Some(AttentionKind::Permission)
        );
        assert_eq!(asked.headline, "Allow Bash: cargo test");

        // The same report again changes nothing, so no duplicate update is broadcast.
        assert!(
            store
                .apply_pool_event(
                    &status(
                        SessionActivity::NeedsYou,
                        Some((AttentionKind::Permission, "Allow Bash: cargo test")),
                        None,
                    ),
                    201,
                )
                .is_none()
        );

        let working = store
            .apply_pool_event(&status(SessionActivity::Working, None, None), 210)
            .expect("working");
        assert_eq!(working.state, TaskState::Working);
        assert_eq!(working.attention, None, "answering clears needs you");
        assert_eq!(working.headline, "Working");

        let idle = store
            .apply_pool_event(&status(SessionActivity::Idle, None, None), 220)
            .expect("idle");
        assert_eq!(idle.state, TaskState::Idle);
        assert_eq!(idle.headline, "Ready");
        assert_eq!(idle.attention, None);

        // "Needs you" with no reason never raises the badge.
        let mut store = attached_store();
        let vague = store
            .apply_pool_event(&status(SessionActivity::NeedsYou, None, None), 230)
            .expect("idle");
        assert_eq!(vague.state, TaskState::Idle);
        assert_eq!(vague.attention, None);
    }

    #[test]
    fn the_exit_code_survives_without_a_status_line_in_closed() {
        for (code, headline) in [
            (0, ""),
            (1, "Ended with an error"),
            (130, "Ended with an error"),
        ] {
            let mut store = attached_store();
            let event = PoolEvent::SessionEnded {
                session_id: SessionId("sess-1".into()),
                account_id: AccountId("claude:a".into()),
                provider: ProviderKind::Claude,
                cwd: "/work".into(),
                exit_code: code,
                transcript_path: None,
                duration_secs: 20,
            };
            let mut ended = store.apply_pool_event(&event, 240).unwrap();
            assert_eq!(ended.headline, headline);
            assert_eq!(exit_code(&ended), Some(code));
            back_in_rex(&mut ended);
            assert_eq!(exit_code(&ended), None);
        }
    }

    #[test]
    fn session_status_never_revives_a_finished_task_and_end_clears_attention() {
        let mut store = attached_store();
        store
            .apply_pool_event(
                &status(
                    SessionActivity::NeedsYou,
                    Some((AttentionKind::Question, "Which database?")),
                    None,
                ),
                200,
            )
            .expect("needs you");
        let ended = store
            .apply_pool_event(
                &PoolEvent::SessionEnded {
                    session_id: SessionId("sess-1".into()),
                    account_id: AccountId("claude:a".into()),
                    provider: ProviderKind::Claude,
                    cwd: "/tmp/vapor".into(),
                    exit_code: 0,
                    transcript_path: None,
                    duration_secs: 20,
                },
                240,
            )
            .expect("ended");
        assert_eq!(ended.state, TaskState::Exited);
        assert_eq!(ended.attention, None);

        assert!(
            store
                .apply_pool_event(&status(SessionActivity::Working, None, None), 250)
                .is_none(),
            "a late status report must not revive a finished task"
        );
        assert_eq!(store.get("task-1").unwrap().state, TaskState::Exited);
    }

    #[test]
    fn keeps_completed_tasks_after_one_hundred_updates() {
        let mut store = TaskStore::new();
        for i in 0..105u64 {
            let state = if i < 10 {
                TaskState::Exited
            } else {
                TaskState::Working
            };
            store.upsert(sample_task(&format!("task-{i:03}"), 1000 + i, state));
        }
        assert_eq!(store.list().len(), 105);
        assert!(store.get("task-000").is_some());
        assert!(store.get("task-004").is_some());
        assert!(store.get("task-005").is_some());
        assert!(store.get("task-104").is_some());
    }

    #[cfg(unix)]
    #[test]
    fn legacy_import_preserves_source_and_only_runs_once() {
        use std::os::unix::fs::PermissionsExt;
        // A fresh folder each run: one named by the process id alone could hold the
        // database a killed earlier run with the same id left, where the import ran.
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let source = dir.join("tasks.json");
        let path = dir.join("vapor.db");
        let original =
            serde_json::to_vec(&[sample_task("legacy", 100, TaskState::Launching)]).unwrap();
        std::fs::write(&source, &original).unwrap();
        let db = VaporStore::open(&path, "test").unwrap();
        assert_eq!(db.import_legacy_tasks_json_once(&source).unwrap(), 1);
        let mut state = TaskStore::from_database(&db).unwrap();
        assert!(state.remove("legacy"));
        state.flush(&db, 200).unwrap();
        drop(db);
        let db = VaporStore::open(&path, "test").unwrap();
        assert_eq!(db.import_legacy_tasks_json_once(&source).unwrap(), 0);
        assert!(
            TaskStore::from_database(&db)
                .unwrap()
                .get("legacy")
                .is_none()
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(std::fs::read(source).unwrap(), original);
        drop(db);
    }

    #[test]
    fn limit_hit_from_idle_or_waiting_transitions_task_to_working_and_clears_attention() {
        let limit_event = |reason: &str| PoolEvent::LimitHit {
            session_id: SessionId("sess-1".into()),
            account_id: AccountId("claude:a".into()),
            provider: ProviderKind::Claude,
            reason: reason.into(),
            resolved_by_reset: false,
        };

        // Starting from Idle (after native idle status arrived before rotation started).
        let mut store = attached_store();
        let idle = store
            .apply_pool_event(&status(SessionActivity::Idle, None, None), 200)
            .expect("idle");
        assert_eq!(idle.state, TaskState::Idle);
        let limited = store
            .apply_pool_event(&limit_event("5h limit"), 210)
            .expect("limit from idle");
        assert_eq!(limited.state, TaskState::Working);
        assert_eq!(limited.attention, None);
        assert_eq!(limited.headline, "Switching harness: 5h limit");
        assert_eq!(state_of(&limited), SessionState::Working);

        // Starting from Waiting with AttentionKind::Limit (rewalk from parked limit).
        let mut store = attached_store();
        let parked = store
            .apply_pool_event(
                &status(
                    SessionActivity::NeedsYou,
                    Some((AttentionKind::Limit, "No login has room")),
                    None,
                ),
                200,
            )
            .expect("parked limit");
        assert_eq!(parked.state, TaskState::Waiting);
        assert!(parked.attention.is_some());
        let limited = store
            .apply_pool_event(&limit_event("weekly limit"), 210)
            .expect("limit from waiting");
        assert_eq!(limited.state, TaskState::Working);
        assert_eq!(limited.attention, None);
        assert_eq!(limited.headline, "Switching harness: weekly limit");
        assert_eq!(state_of(&limited), SessionState::Working);

        // Exited and Failed tasks must remain unchanged.
        for terminal in [TaskState::Exited, TaskState::Failed] {
            let mut store = attached_store();
            let mut task = store.get("task-1").unwrap();
            task.state = terminal;
            task.headline = "Finished".into();
            store.upsert(task);
            assert!(
                store
                    .apply_pool_event(&limit_event("late limit"), 220)
                    .is_none(),
                "{terminal:?} task must ignore LimitHit"
            );
            let after = store.get("task-1").unwrap();
            assert_eq!(after.state, terminal);
            assert_eq!(after.headline, "Finished");
        }
    }

    // [sessions.reopen]
    #[test]
    fn switching_session_status_does_not_clear_cut_off() {
        let mut store = attached_store();
        let mut task = store.get("task-1").unwrap();
        task.facets.insert(CUT_OFF.into(), true.into());
        store.upsert(task);
        assert!(cut_off(&store.get("task-1").unwrap()));

        let switching = store
            .apply_pool_event(
                &status(
                    SessionActivity::Working,
                    None,
                    Some(vapor_proto::SWITCHING_LOGIN),
                ),
                210,
            )
            .expect("switching status");
        assert!(
            cut_off(&switching),
            "wrapper switching status does not prove the client worked again"
        );

        let switching_reason = store
            .apply_pool_event(
                &status(
                    SessionActivity::Working,
                    None,
                    Some("Switching harness: 5h limit"),
                ),
                215,
            )
            .expect("switching reason status");
        assert!(
            cut_off(&switching_reason),
            "switching harness headline must not clear cut_off"
        );

        // Working with detail: None preserves the "Switching harness: ..." headline.
        assert!(
            store
                .apply_pool_event(&status(SessionActivity::Working, None, None), 218)
                .is_none()
        );
        assert!(cut_off(&store.get("task-1").unwrap()));

        // A real client working report clears cut_off.
        let working = store
            .apply_pool_event(
                &status(SessionActivity::Working, None, Some("Running commands")),
                220,
            )
            .expect("client working");
        assert!(!cut_off(&working));
    }
}
