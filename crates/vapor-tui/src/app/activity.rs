// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A count belongs to one observation of the selected local working session.
//! Selecting it again cannot resurrect a previous observation.

use super::{InputMode, ProviderKind, SessionSource, TaskRecord, TuiState, unique_session};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use vapor_proto::{LeaseToken, LiveActivity, TaskState, session_approval::Subject};

#[derive(Clone, PartialEq, Eq)]
pub struct ToolRead {
    pub subject: Subject,
    pub wrapper: u32,
    pub profile: PathBuf,
    pub thread: String,
    pub cwd: String,
    pub activity: LiveActivity,
    pub lease_host: String,
    source: SessionSource,
    lease: (LeaseToken, u64),
    updated: u64,
    expires: u64,
    detail: bool,
    started: Instant,
}

#[derive(Default, Clone)]
pub(super) struct Activity {
    unfocused: bool,
    needs_pool: bool,
    needs_tasks: bool,
    read: Option<ToolRead>,
    label: Option<String>,
}

impl std::fmt::Debug for Activity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Activity").finish_non_exhaustive()
    }
}

fn one<T>(mut matches: impl Iterator<Item = T>) -> Option<T> {
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

impl TuiState {
    fn reading_activity(&self) -> bool {
        !self.activity.unfocused
            && !self.activity.needs_pool
            && !self.activity.needs_tasks
            && self.showing_sessions()
            && self.editor == InputMode::Normal
            && !self.replying()
            && self.original.is_none()
            && self.chapters.is_none()
            && self.guide.is_none()
            && !self.panel_focused()
    }

    fn tool_read(&self, host: &str, started: Instant) -> Option<ToolRead> {
        if !self.reading_activity() {
            return None;
        }
        let task = self.selected_task()?;
        let session = task.session_id.as_ref()?;
        let account = task.account_id.as_ref()?;
        let native = task.facets.get(vapor_proto::NATIVE_SESSION_FACET)?;
        let activity = LiveActivity::from_label(&task.headline)?;
        let local = |h: &vapor_proto::HostId| h.0 == host;
        if task.provider != ProviderKind::Codex
            || task.state != TaskState::Working
            || task.attention.is_some()
            || task.facets.contains_key(vapor_proto::LOST_FACET)
            || !task.host_id.as_ref().is_some_and(local)
            || matches!(
                activity,
                LiveActivity::Working | LiveActivity::Thinking | LiveActivity::CallingTools
            )
            || !task.cwd.starts_with('/')
            || native.get("provider")? != "codex"
            || native.get("account_id")?.as_str()? != account.0
            || unique_session(&self.tasks, host, &task.id).is_none()
            || one(self
                .tasks
                .iter()
                .filter(|t| t.session_id.as_ref() == Some(session)))
            .is_none()
        {
            return None;
        }
        let thread = native
            .get("id")?
            .as_str()
            .filter(|s| vapor_proto::is_conversation_id(s))?;
        let lease = one(self
            .snapshot
            .leases
            .iter()
            .filter(|l| &l.session_id == session))?;
        let owner = one(self.snapshot.accounts.iter().filter(|a| &a.id == account))?;
        let profile = PathBuf::from(owner.config_dir.as_ref()?);
        let now = self.pool_now_secs();
        if owner.provider != task.provider
            || lease.provider != task.provider
            || !owner.host_id.as_ref().is_none_or(local)
            || !owner.pinned_host.as_ref().is_none_or(local)
            || !profile.is_absolute()
            || &lease.account_id != account
            || now == 0
            || lease.acquired_at_secs > now
            || lease.expires_at_secs <= now
        {
            return None;
        }
        let subject = Subject {
            host_id: host.into(),
            task_id: task.id.clone(),
            session_id: session.0.clone(),
            created_at_secs: task.created_at_secs,
        };
        subject.valid().then_some(ToolRead {
            subject,
            wrapper: task.pid.filter(|&pid| pid != 0)?,
            profile,
            thread: thread.into(),
            cwd: task.cwd.clone(),
            activity,
            lease_host: lease.host_id.0.clone(),
            source: SessionSource::capture(task),
            lease: (lease.token, lease.acquired_at_secs),
            updated: task.updated_at_secs,
            expires: lease.expires_at_secs,
            detail: self.detail_open,
            started,
        })
    }

    pub fn begin_tool_read(&mut self, host: &str) -> Option<ToolRead> {
        self.clear_activity();
        let read = self.tool_read(host, Instant::now())?;
        self.activity.read = Some(read.clone());
        Some(read)
    }

    pub fn clear_activity(&mut self) {
        self.activity.read = None;
        self.activity.label = None;
    }

    pub(crate) fn pause_activity(&mut self) {
        self.clear_activity();
        self.activity.needs_pool = true;
        self.activity.needs_tasks = true;
    }

    pub(crate) fn activity_snapshot(&mut self, pool: bool) {
        if pool {
            self.activity.needs_pool = false;
        } else {
            self.activity.needs_tasks = false;
        }
    }

    pub(crate) fn activity_focus(&mut self, focused: bool) {
        self.clear_activity();
        self.activity.unfocused = !focused;
        if !focused {
            self.panel.close_browser();
        }
    }

    pub(super) fn terminal_focused(&self) -> bool {
        !self.activity.unfocused
    }

    pub(super) fn check_activity(&mut self) {
        if let Some(read) = &self.activity.read
            && self.tool_read(&read.subject.host_id, read.started).as_ref() != Some(read)
        {
            self.clear_activity();
        }
    }

    pub(crate) fn check_activity_focus(&mut self) {
        if let Some(read) = &self.activity.read
            && (!self.reading_activity()
                || self.detail_open != read.detail
                || self.pool_now_secs() >= read.expires
                || read.started.elapsed() >= Duration::from_secs(2))
        {
            self.clear_activity();
        }
    }

    // spec[impl session.activity.tools-summarized] spec[impl session.live.freshness]
    pub fn finish_tool_read(&mut self, read: &ToolRead, count: Option<u8>) {
        self.check_activity();
        if self.activity.read.as_ref() == Some(read) {
            self.activity.label = count
                .filter(|n| (2..=64).contains(n))
                .map(|n| format!("{} ×{n}", read.activity.label()));
        }
    }

    pub(crate) fn counted_activity(&self, task: &TaskRecord) -> Option<&str> {
        let read = self.activity.read.as_ref()?;
        (read.source.matches(task)
            && self.pool_now_secs() < read.expires
            && read.started.elapsed() < Duration::from_secs(2)
            && self.detail_open == read.detail
            && self.reading_activity()
            && self.selected_task().is_some_and(|t| read.source.matches(t))
            && task.state == TaskState::Working
            && task.attention.is_none()
            && task.headline == read.activity.label())
        .then_some(self.activity.label.as_deref()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GraphicsMode, app::WorkspaceTab};
    use ratatui::{Terminal, backend::TestBackend};
    use serde_json::json;

    fn fixture() -> (TuiState, TaskRecord) {
        let account = "codex:fixture";
        let pool = serde_json::from_value(json!({"generated_at_secs":11,
            "accounts":[{"id":account,"label":"Local","provider":"codex","config_dir":std::path::absolute("profile").unwrap(),"readiness":"ready",
                "active_sessions":1,"active_frontier_sessions":1,"supports_images":true}],
            "leases":[{"token":7,"account_id":account,"host_id":"local","session_id":"wrapper","provider":"codex",
                "tier":"frontier","acquired_at_secs":1,"expires_at_secs":19}],"metadata":{}})).unwrap();
        let task: TaskRecord = serde_json::from_value(json!({
            "id":"a","state":"working","title":"Check","project":"App","provider":"codex",
            "prompt":"Check the app.","cwd":"/work","rex_session":"desk","headline":"Running commands",
            "created_at_secs":1,"updated_at_secs":10,"host_id":"studio","pid":33,"account_id":account,
            "session_id":"wrapper","facets":{"vapor.native_session":{"provider":"codex","account_id":account,
                "id":"11111111-2222-4333-8444-555555555555"}}
        })).unwrap();
        let mut state = TuiState::new(pool, GraphicsMode::UnicodeTruecolor, "", "");
        state.workspace = WorkspaceTab::Sessions;
        state.set_terminal_width(110);
        state.update_tasks(vec![task.clone()]);
        (state, task)
    }

    fn frame(state: &TuiState, width: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        terminal.draw(|f| crate::ui::draw_frame(f, state)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect()
    }

    // spec[verify session.activity.tools-summarized] spec[verify session.activity.no-arguments]
    #[test]
    fn selected_tool_counts_use_only_fixed_labels_in_the_list_and_detail() {
        for width in [30, 110] {
            let (mut state, task) = fixture();
            state.set_terminal_width(width);
            let before = frame(&state, width);
            assert!(before.contains("Running commands") && !before.contains('×'));
            let read = state.begin_tool_read("studio").unwrap();
            state.finish_tool_read(&read, Some(2));
            let after = frame(&state, width);
            assert!(after.contains("Running commands ×2"), "{after}");
            assert!(!after.contains("profile") && !after.contains("11111111-"));
            assert_eq!(state.selected_task(), Some(&task));
            state.activity_focus(false);
            state.activity_focus(true);
            state.finish_tool_read(&read, Some(2));
            assert_eq!(frame(&state, width), before);
        }
    }

    // spec[verify session.live.freshness]
    #[test]
    fn reconnect_needs_a_fresh_task_and_pool_before_collecting_again() {
        let (mut s, task) = fixture();
        let read = s.begin_tool_read("studio").unwrap();
        s.finish_tool_read(&read, Some(2));
        let mut projection = crate::surface_feed::SurfaceProjection::default();
        let mut frame = |s: &mut TuiState, value| {
            projection
                .receive(s, &serde_json::to_vec(&value).unwrap())
                .unwrap();
        };
        frame(&mut s, json!({"kind":"reconnecting"}));
        s.finish_tool_read(&read, Some(2));
        assert!(s.counted_activity(&task).is_none());
        assert!(s.begin_tool_read("studio").is_none());
        frame(
            &mut s,
            json!({"kind":"http","status":200,"resource":"tasks","body":[task]}),
        );
        assert!(s.begin_tool_read("studio").is_none());
        let pool = s.snapshot.clone();
        frame(
            &mut s,
            json!({"kind":"http","status":200,"resource":"snapshot","body":pool}),
        );
        assert!(s.begin_tool_read("studio").is_some());
        s.finish_tool_read(&read, Some(2));
        assert!(s.counted_activity(&task).is_none());
    }

    #[test]
    fn a_relative_profile_cannot_authorize_a_tool_read() {
        let (mut state, _) = fixture();
        let read = state.begin_tool_read("studio").unwrap();
        assert!(read.profile.is_absolute());
        state.change_pool(|p| p.accounts[0].config_dir = Some("profile".into()));
        assert!(state.begin_tool_read("studio").is_none());
    }

    // spec[verify session.live.freshness]
    #[test]
    fn tool_counts_retire_on_contact_or_identity_changes_even_after_returning() {
        let (mut state, task) = fixture();
        assert!(state.begin_tool_read("remote").is_none());
        for kind in [
            "idle",
            "lease",
            "session",
            "attention",
            "account",
            "missing",
            "foreign",
            "duplicate",
            "profile",
            "label",
            "clock",
            "focus",
        ] {
            let mut s = state.clone();
            let read = s.begin_tool_read("studio").unwrap();
            s.finish_tool_read(&read, Some(3));
            assert!(s.counted_activity(&task).is_some());
            let mut row = task.clone();
            let mut rows = Vec::new();
            match kind {
                "idle" => row.state = TaskState::Idle,
                "lease" => {
                    s.change_pool(|p| p.leases[0].token.0 += 1);
                }
                "profile" => {
                    let other = std::path::absolute("replacement").unwrap();
                    s.change_pool(|p| p.accounts[0].config_dir = Some(other.display().to_string()));
                }
                "clock" => {
                    s.change_pool(|p| p.generated_at_secs = 19);
                }
                "attention" => row.state = TaskState::Waiting,
                "session" => row.session_id = Some(vapor_proto::SessionId("other".into())),
                "account" => row.account_id = None,
                "missing" => row.facets.clear(),
                "duplicate" => rows.push(row.clone()),
                "foreign" => row.host_id = None,
                "label" => row.headline = "Thinking".into(),
                "focus" => {
                    s.workspace = WorkspaceTab::Pool;
                    s.check_activity_focus();
                }
                _ => unreachable!(),
            }
            rows.push(row);
            s.update_tasks(rows);
            s.workspace = WorkspaceTab::Sessions;
            s.update_snapshot(state.snapshot.clone());
            s.update_tasks(vec![task.clone()]);
            s.finish_tool_read(&read, Some(2));
            assert_eq!(s.counted_activity(&task), None, "{kind}");
        }
    }
}
