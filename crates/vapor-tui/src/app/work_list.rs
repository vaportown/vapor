// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The session browser owns session selection and drafts. Mission rows
//! carry their own kind, host, id and revision through each painted frame.
use super::{SessionSource, TuiAction, TuiState, unique_session};
use vapor_app_core::WorkspaceTab;
use vapor_proto::missions::{
    Mission,
    local::{KeptMission, KeptPage},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    kept: bool,
    host: String,
    id: String,
    revision: u64,
}

#[derive(Clone, Default)]
enum Focus {
    #[default]
    Session,
    Mission(Target),
    Withdrawn,
}

#[derive(Clone, Default)]
pub(crate) struct List {
    focus: Focus,
    pub(crate) kept: Option<KeptPage>,
    cursors: Vec<String>,
    pub(super) returning: bool,
}

impl std::fmt::Debug for List {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("List").finish_non_exhaustive()
    }
}

/// A single terminal cell string, shared by the CLI and interactive list.
pub fn label(text: &str) -> String {
    crate::forum_panel::clean(text, false)
}

pub const ARCHIVE_TITLE: &str = "Archived Missions";

/// Ending prevents another pass. Keep the Mission in view until the host
/// releases its last reservation, then retain it as read-only history.
pub fn archived(m: &Mission) -> bool {
    m.status == vapor_proto::missions::MissionStatus::Ended && m.active_run_id.is_none()
}

/// Group one page for display. The host order supplies the next cursor.
pub fn scheduled_in_display_order(missions: &[Mission]) -> impl Iterator<Item = &Mission> {
    missions
        .iter()
        .filter(|m| !archived(m))
        .chain(missions.iter().filter(|m| archived(m)))
}

/// The CLI expands the schedule when no pending work takes precedence.
// spec[impl mission.reader.latest]
pub fn scheduled_status(m: &Mission) -> Option<&'static str> {
    use vapor_proto::missions::MissionStatus;
    Some(match m.status {
        MissionStatus::Ended if m.active_run_id.is_some() => "ended, pass open",
        MissionStatus::Ended => "ended",
        MissionStatus::Paused if m.active_run_id.is_some() => "paused, pass open",
        MissionStatus::Paused => "paused",
        MissionStatus::Active if m.active_run_id.is_some() => "pass reserved",
        MissionStatus::Active
            if m.pending_wake && m.balance_microfuel < m.brief.estimate_microfuel =>
        {
            "waiting for fuel"
        }
        MissionStatus::Active if m.pending_wake => "wake pending",
        MissionStatus::Active => return None,
    })
}

#[derive(Clone, Copy)]
pub enum Row<'a> {
    Scheduled(&'a Mission),
    Kept(&'a str, &'a KeptMission),
}

impl<'a> Row<'a> {
    pub fn host(self) -> &'a str {
        match self {
            Self::Scheduled(m) => &m.host,
            Self::Kept(host, _) => host,
        }
    }
    pub fn id(self) -> &'a str {
        match self {
            Self::Scheduled(m) => &m.id,
            Self::Kept(_, m) => &m.id,
        }
    }
    pub fn title(self) -> &'a str {
        match self {
            Self::Scheduled(m) => &m.brief.title,
            Self::Kept(_, m) => &m.title,
        }
    }
    pub fn project(self) -> &'a str {
        match self {
            Self::Scheduled(m) => &m.brief.project,
            Self::Kept(_, m) => m.project.as_deref().unwrap_or(""),
        }
    }
    pub fn status(self) -> &'a str {
        match self {
            Self::Scheduled(m) => crate::workspace::mission_status(m),
            Self::Kept(_, m) => &m.status,
        }
    }
    pub fn kind(self) -> &'static str {
        match self {
            Self::Scheduled(m) if archived(m) => "Archived Mission",
            Self::Scheduled(_) => "Mission",
            Self::Kept(..) => "Kept Mission",
        }
    }
    fn revision(self) -> u64 {
        match self {
            Self::Scheduled(m) => m.revision,
            Self::Kept(_, m) => m.revision,
        }
    }
    pub(crate) fn target(self) -> Target {
        Target {
            kept: matches!(self, Self::Kept(..)),
            host: self.host().into(),
            id: self.id().into(),
            revision: self.revision(),
        }
    }
    pub(crate) fn has_previous(self, state: &TuiState) -> bool {
        match self {
            Self::Kept(..) => !state.work.cursors.is_empty(),
            Self::Scheduled(_) => !state.mission_cursors.is_empty(),
        }
    }
    pub(crate) fn next_id(self, state: &TuiState) -> Option<&str> {
        match self {
            Self::Kept(..) => state.work.kept.as_ref()?.next.as_deref(),
            Self::Scheduled(_) if state.mission_has_next => Some(&state.missions.last()?.id),
            Self::Scheduled(_) => None,
        }
    }
    pub(crate) fn selected(self, state: &TuiState) -> bool {
        matches!(&state.work.focus, Focus::Mission(t) if self.matches(t))
    }
    fn matches(self, t: &Target) -> bool {
        t.kept == matches!(self, Self::Kept(..))
            && t.host == self.host()
            && t.id == self.id()
            && t.revision == self.revision()
    }
    fn matches_query(self, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        let value = format!(
            "{} {} {} {} {}",
            self.kind(),
            self.title(),
            self.project(),
            self.host(),
            self.status()
        )
        .to_lowercase();
        query
            .split_whitespace()
            .all(|word| value.contains(&word.to_lowercase()))
    }
}

/// Bind a paged read to both cursors. If the person moves, a late
/// page must not select a different row on the new screen.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Read {
    turn: Option<(Target, bool)>,
    scheduled: Vec<String>,
    kept: Vec<String>,
    host: Option<String>,
    kept_host: Option<String>,
}

impl Read {
    pub fn scheduled(&self) -> (Option<&str>, Option<&str>) {
        (
            self.host.as_deref(),
            self.scheduled.last().map(String::as_str),
        )
    }

    pub fn kept(&self) -> (Option<&str>, Option<&str>) {
        (
            self.kept_host.as_deref(),
            self.kept.last().map(String::as_str),
        )
    }

    fn current(&self, state: &TuiState) -> bool {
        state
            .work_read(self.turn.as_ref().map(|(_, forward)| *forward))
            .as_ref()
            == Some(self)
    }
}

impl TuiState {
    pub fn work_read(&self, forward: Option<bool>) -> Option<Read> {
        if !self.showing_sessions() {
            return None;
        }
        let mut request = Read {
            scheduled: self.mission_cursors.clone(),
            kept: self.work.cursors.clone(),
            host: self.missions.first().map(|m| m.host.clone()),
            kept_host: self.work.kept.as_ref().map(|p| p.host_id.clone()),
            turn: None,
        };
        if let Some(forward) = forward {
            let row = self.work_selection()?;
            let stack = match row {
                Row::Scheduled(_) => &mut request.scheduled,
                Row::Kept(..) => &mut request.kept,
            };
            if forward {
                stack.push(row.next_id(self)?.to_owned());
            } else {
                stack.pop()?;
            }
            request.turn = Some((row.target(), forward));
        }
        Some(request)
    }

    pub fn receive_work(
        &mut self,
        request: Read,
        scheduled: Option<vapor_proto::missions::MissionList>,
        kept: Option<KeptPage>,
    ) {
        if !request.current(self) {
            return;
        }
        let scheduled = scheduled.filter(|page| {
            !page.missions.is_empty()
                && request.host.as_ref().is_none_or(|host| *host == page.host)
                && page.missions.iter().all(|m| m.host == page.host)
        });
        let kept = kept.filter(|page| {
            !page.missions.is_empty()
                && request
                    .kept_host
                    .as_ref()
                    .is_none_or(|host| *host == page.host_id)
        });
        let (missions, next, cursors) = scheduled
            .map(|page| (page.missions, page.next_cursor.is_some(), request.scheduled))
            .unwrap_or_default();
        self.replace_mission_page(missions, cursors, next);
        self.work.cursors = request.kept;
        self.replace_kept_page(kept);
        if let Some((target, forward)) = request.turn {
            let selected = {
                let mut matching = self.work_rows().filter(|r| {
                    matches!(r, Row::Kept(..)) == target.kept && r.host() == target.host
                });
                if forward {
                    matching.next()
                } else {
                    matching.last()
                }
                .map(Row::target)
            };
            if let Some(target) = selected {
                self.select_work_mission(&target);
            } else {
                self.status_message = Some("Page unavailable. Select a row.".into());
            }
        }
    }
}

// spec[impl list.one]
impl TuiState {
    pub(crate) fn work_rows(&self) -> impl Iterator<Item = Row<'_>> {
        self.work
            .kept
            .iter()
            .flat_map(|p| p.missions.iter().map(|m| Row::Kept(&p.host_id, m)))
            .chain(scheduled_in_display_order(&self.missions).map(Row::Scheduled))
            .filter(|r| !self.showing_archive() && r.matches_query(&self.sessions.query))
    }

    pub(crate) fn has_work_missions(&self) -> bool {
        !self.showing_archive()
            && (!self.missions.is_empty()
                || self
                    .work
                    .kept
                    .as_ref()
                    .is_some_and(|p| !p.missions.is_empty()))
    }

    pub(crate) fn work_count(&self) -> usize {
        self.sessions.total_matching + self.work_rows().count()
    }

    pub(crate) fn mission_focused(&self) -> bool {
        !matches!(self.work.focus, Focus::Session)
    }

    pub(crate) fn work_selection(&self) -> Option<Row<'_>> {
        let Focus::Mission(target) = &self.work.focus else {
            return None;
        };
        let mut matches = self.work_rows().filter(|row| row.matches(target));
        let row = matches.next()?;
        matches.next().is_none().then_some(row)
    }

    pub(super) fn focus_session(&mut self) {
        self.work.focus = Focus::Session;
        self.work.returning = false;
    }

    pub(super) fn recheck_work(&mut self) {
        if self.workspace == WorkspaceTab::Sessions {
            self.frame.borrow_mut().clear();
        }
        // A missing target keeps all session actions disarmed until the
        // person selects a visible row. Never adopt its old neighbour.
        if self.mission_focused() && self.work_selection().is_none() {
            self.work.focus = Focus::Withdrawn;
            self.detail_open = false;
        } else if !self.mission_focused() && self.sessions.total_matching == 0 {
            let first = self.work_rows().next().map(Row::target);
            if let Some(target) = first {
                self.work.focus = Focus::Mission(target);
            }
        }
    }

    pub(crate) fn select_work_mission(&mut self, target: &Target) -> bool {
        if self.work_rows().filter(|row| row.matches(target)).count() != 1 {
            return false;
        }
        self.close_original();
        self.detail_reader.clear();
        self.detail_open = false;
        self.status_message = None;
        self.work.focus = Focus::Mission(target.clone());
        self.recheck_reply();
        true
    }

    pub(crate) fn open_work_mission(&mut self) -> Option<TuiAction> {
        match self.work_selection()? {
            Row::Scheduled(m) => {
                let (index, _) = self.unique_mission(&m.host, &m.id)?;
                self.mission_selection = index;
                self.workspace = WorkspaceTab::Missions;
                self.mission_detail = true;
                self.mission_history.clear();
                self.page_scroll.set(0);
                self.work.returning = true;
                self.frame.borrow_mut().clear();
                self.refresh_passes()
            }
            Row::Kept(..) => {
                self.detail_open = true;
                self.frame.borrow_mut().clear();
                None
            }
        }
    }

    pub(crate) fn can_jump_to_kept(&self) -> bool {
        self.kept_session().is_some_and(|(target, source)| {
            self.frame
                .borrow()
                .contains(&crate::pointer::WidgetId::WorkSession(
                    target,
                    Box::new(source),
                ))
        })
    }

    pub(crate) fn kept_session(&self) -> Option<(Target, SessionSource)> {
        let row = self.work_selection()?;
        let Row::Kept(host, m) = row else {
            return None;
        };
        let subject = m.subject.as_ref()?;
        let task = unique_session(&self.tasks, host, &subject.task_id)?;
        (host == subject.host_id
            && task.session_id.as_ref()?.0 == subject.session_id
            && task.created_at_secs == subject.created_at_secs)
            .then(|| (row.target(), SessionSource::capture(task)))
    }

    pub(crate) fn jump_from_kept(&mut self) {
        let Some((_, source)) = self.kept_session() else {
            return;
        };
        if self.can_jump_to_kept() {
            self.open_linked_session(&source);
        }
    }

    pub fn replace_kept_page(&mut self, page: Option<KeptPage>) {
        let page = page.filter(|p| {
            self.allow_session_input
                && self.manual_missions
                && self.kept.owner().is_some_and(|host| {
                    super::kept::valid_page(p, host, self.work.cursors.last().map(String::as_str))
                })
        });
        if page.is_none() {
            self.work.cursors.clear();
        }
        if self.work.kept != page {
            self.work.kept = page;
            self.recheck_work();
        }
    }
}
