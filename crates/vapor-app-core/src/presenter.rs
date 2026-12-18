// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Cross-surface `SessionBrowser`, `ProjectCatalog` git-worktree folder, and modal `KeyIntent`
//! resolver shared across `vapor-tui`, `Vapor.app`, and `VaporIOS`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use vapor_proto::{LandingPhase, ProjectInfo, TaskRecord, TaskState, ViewportClass};

/// Top-level workspace navigation tab shared across TUI, Mac, and iOS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceTab {
    Sessions,
    Pool,
    Forum,
    Plugins,
    Missions,
}

impl WorkspaceTab {
    pub const ALL: [Self; 5] = [
        Self::Sessions,
        Self::Pool,
        Self::Forum,
        Self::Plugins,
        Self::Missions,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sessions => "Sessions",
            Self::Pool => "Pool",
            Self::Forum => "Forum",
            Self::Plugins => "Plugins",
            Self::Missions => "Missions",
        }
    }

    #[must_use]
    pub const fn number_shortcut(self) -> char {
        match self {
            Self::Sessions => '1',
            Self::Pool => '2',
            Self::Forum => '3',
            Self::Plugins => '4',
            Self::Missions => '5',
        }
    }
}

/// Canonical session status bucket matching `Vapor.app` (`Needs you` / `Working` / `Ready` / `Recent`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "surface", derive(uniffi::Enum))]
pub enum SessionBucket {
    NeedsYou,
    Working,
    Ready,
    Recent,
}

impl SessionBucket {
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::NeedsYou => "Needs you",
            Self::Working => "Working",
            Self::Ready => "Ready",
            Self::Recent => "Recent",
        }
    }

    #[must_use]
    pub fn classify(task: &TaskRecord) -> Self {
        if task.attention.is_some() && !matches!(task.state, TaskState::Exited | TaskState::Failed)
        {
            Self::NeedsYou
        } else if matches!(
            task.state,
            TaskState::Launching | TaskState::Working | TaskState::Waiting
        ) || (task.state == TaskState::Idle && lands(task))
        {
            Self::Working
        } else if task.state == TaskState::Idle {
            Self::Ready
        } else {
            Self::Recent
        }
    }
}

/// Whether `vapord` lands the session's pull request and has work left on it:
/// the checks run, one failed and the session is asked to fix it, or the merge
/// is queued. Such a session waits on the landing, not on the person.
fn lands(task: &TaskRecord) -> bool {
    task.landing().is_some_and(|landing| {
        matches!(
            landing.phase,
            LandingPhase::Checking | LandingPhase::Failed | LandingPhase::Merging
        )
    })
}

/// Presented session row with stable visual metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresentedSessionRow {
    pub task: TaskRecord,
    pub bucket: SessionBucket,
    pub selected: bool,
    pub icon_sha256: Option<String>,
    pub fallback_glyph: String,
    #[serde(default)]
    pub project_label: String,
    pub accent_hex: String,
}

/// Presented bucket section (`Needs you`, `Working`, `Ready`, `Recent`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresentedSessionSection {
    pub bucket: SessionBucket,
    pub title: String,
    pub rows: Vec<PresentedSessionRow>,
}

/// Complete cross-surface presentation model returned to TUI, macOS, and iOS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPresentation {
    pub viewport: ViewportClass,
    pub query: String,
    pub total_matching: usize,
    pub selected_task_id: Option<String>,
    pub sections: Vec<PresentedSessionSection>,
}

/// Trail keys one conversation by its provider and native UUID. A wrapper can be reused.
#[must_use]
pub fn trail_session_id(provider: &str, native: &str) -> Option<String> {
    use sha2::{Digest, Sha256};
    if !matches!(provider, "claude" | "codex" | "antigravity")
        || !vapor_proto::is_conversation_id(native)
    {
        return None;
    }
    let hash = Sha256::digest(format!("{provider}:{native}").as_bytes());
    let hex = format!("{hash:x}");
    Some(format!("{provider}:{}", &hex[..24]))
}

#[test]
fn trail_ids_bind_the_provider_and_native_conversation() {
    let native = "11111111-1111-1111-1111-111111111111";
    assert_eq!(
        trail_session_id("codex", native).as_deref(),
        Some("codex:22635b11502532f4bbc60355")
    );
    assert_eq!(
        trail_session_id("claude", native).as_deref(),
        Some("claude:82ad9c90e8efc1122ff0194a")
    );
    assert_eq!(
        trail_session_id("antigravity", native).as_deref(),
        Some("antigravity:ae0a806e592265ccb592c316")
    );
    assert_eq!(
        trail_session_id("codex", "22222222-2222-2222-2222-222222222222").as_deref(),
        Some("codex:be091036101ef54cb90cfb22")
    );
    assert_eq!(trail_session_id("other", native), None);
    assert_eq!(trail_session_id("codex", "bad"), None);
}

/// Shared order for the full presenter and clients that already own their rows.
pub(crate) struct SessionArrangement<'a> {
    pub(crate) sections: [(SessionBucket, Vec<&'a TaskRecord>); 4],
    pub(crate) labels: BTreeMap<&'a str, String>,
    selected: Option<&'a TaskRecord>,
}

/// Stateful `SessionBrowser` providing multi-word search and selection stability across live updates.
#[derive(Debug, Clone, Default)]
pub struct SessionBrowser {
    query: String,
    selected_task_id: Option<String>,
    selected_host: Option<vapor_proto::HostId>,
}

impl SessionBrowser {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into();
    }

    #[must_use]
    pub fn selected_task_id(&self) -> Option<&str> {
        self.selected_task_id.as_deref()
    }

    pub fn select_task_id(&mut self, id: Option<String>) {
        self.selected_task_id = id;
        self.selected_host = None;
    }

    /// Session identifiers are unique only within the host that issued them.
    pub fn select_record(&mut self, task: &TaskRecord) {
        if !self.is_selected(task) {
            self.selected_task_id = Some(task.id.clone());
            self.selected_host.clone_from(&task.host_id);
        }
    }

    #[must_use]
    pub fn is_selected(&self, task: &TaskRecord) -> bool {
        self.selected_task_id.as_ref() == Some(&task.id) && self.selected_host == task.host_id
    }

    /// Moves selection by `delta` (`+1` next, `-1` previous) in visual bucket display order.
    pub fn move_selection(&mut self, tasks: &[TaskRecord], delta: isize) -> Option<String> {
        let view = self.present(tasks, ViewportClass::Regular);
        self.move_in_view(&view, delta)
    }

    /// Follow the rows the person sees, including any private search matches.
    pub fn move_in_view(&mut self, view: &SessionPresentation, delta: isize) -> Option<String> {
        let ordered = view
            .sections
            .iter()
            .flat_map(|s| s.rows.iter().map(|r| &r.task))
            .collect::<Vec<_>>();
        if ordered.is_empty() {
            self.select_task_id(None);
            return None;
        }
        let index = ordered
            .iter()
            .position(|t| self.is_selected(t))
            .unwrap_or(0);
        let next = index.saturating_add_signed(delta).min(ordered.len() - 1);
        self.select_record(ordered[next]);
        self.selected_task_id.clone()
    }

    /// Presents `tasks` grouped into `Needs you` / `Working` / `Ready` / `Recent`, keeping
    /// `selected_task_id` stable across live task reordering or insertions.
    pub fn present(
        &mut self,
        tasks: &[TaskRecord],
        viewport: ViewportClass,
    ) -> SessionPresentation {
        self.present_with_titles(tasks, viewport, |_| None)
    }

    /// Match a private title without copying it into a session record.
    pub fn present_with_titles<'a>(
        &mut self,
        tasks: &[TaskRecord],
        viewport: ViewportClass,
        title: impl Fn(&TaskRecord) -> Option<&'a str>,
    ) -> SessionPresentation {
        let arrangement = self.arrange(tasks, viewport, title);
        let total_matching = arrangement
            .sections
            .iter()
            .map(|(_, rows)| rows.len())
            .sum();
        let mut sections = Vec::new();
        for (kind, items) in arrangement.sections {
            if items.is_empty() {
                continue;
            }
            let rows = items
                .into_iter()
                .map(|task| {
                    let (icon_sha256, fallback_glyph, accent_hex) = extract_session_art(task);
                    PresentedSessionRow {
                        selected: arrangement
                            .selected
                            .is_some_and(|selected| std::ptr::eq(selected, task)),
                        project_label: arrangement.labels[task.project.as_str()].clone(),
                        task: task.clone(),
                        bucket: kind,
                        icon_sha256,
                        fallback_glyph,
                        accent_hex,
                    }
                })
                .collect();
            sections.push(PresentedSessionSection {
                bucket: kind,
                title: kind.title().to_string(),
                rows,
            });
        }

        SessionPresentation {
            viewport,
            query: self.query.clone(),
            total_matching,
            selected_task_id: self.selected_task_id.clone(),
            sections,
        }
    }

    pub(crate) fn arrange<'rows, 'titles>(
        &mut self,
        tasks: &'rows [TaskRecord],
        viewport: ViewportClass,
        title: impl Fn(&TaskRecord) -> Option<&'titles str>,
    ) -> SessionArrangement<'rows> {
        let tokens: Vec<String> = self
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();

        let mut buckets: [Vec<&TaskRecord>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
        for task in tasks {
            if !tokens.is_empty()
                && !matches_with_title(task, &tokens, title(task).unwrap_or_default())
            {
                continue;
            }
            let b = SessionBucket::classify(task);
            let idx = match b {
                SessionBucket::NeedsYou => 0,
                SessionBucket::Working => 1,
                SessionBucket::Ready => 2,
                SessionBucket::Recent => 3,
            };
            buckets[idx].push(task);
        }

        for list in &mut buckets {
            list.sort_by(|a, b| {
                b.updated_at_secs
                    .cmp(&a.updated_at_secs)
                    .then_with(|| a.id.cmp(&b.id))
            });
        }

        buckets[0].sort_by(|a, b| {
            a.attention
                .as_ref()
                .map(|v| v.since_secs)
                .cmp(&b.attention.as_ref().map(|v| v.since_secs))
                .then_with(|| a.id.cmp(&b.id))
        });

        let matching = buckets.iter().flatten().copied();
        let chosen = matching
            .clone()
            .find(|task| self.is_selected(task))
            // The public SDK also accepts an unqualified ID. Resolve it to
            // one displayed row, then keep the complete key through refresh.
            .or_else(|| {
                matching
                    .clone()
                    .find(|task| self.selected_task_id.as_ref() == Some(&task.id))
            })
            .or_else(|| matching.into_iter().next());
        if let Some(task) = chosen {
            self.select_record(task);
        } else {
            self.select_task_id(None);
        }

        let max_label = match viewport {
            ViewportClass::Compact => 12,
            ViewportClass::Regular => 18,
        };
        let labels = crate::project_labels::project_labels(
            tasks.iter().map(|task| task.project.as_str()),
            max_label,
        );
        let [needs_you, working, ready, recent] = buckets;
        SessionArrangement {
            selected: chosen,
            labels,
            sections: [
                (SessionBucket::NeedsYou, needs_you),
                (SessionBucket::Working, working),
                (SessionBucket::Ready, ready),
                (SessionBucket::Recent, recent),
            ],
        }
    }
}

pub fn matches_query(task: &TaskRecord, tokens: &[String]) -> bool {
    matches_with_title(task, tokens, "")
}

fn matches_with_title(task: &TaskRecord, tokens: &[String], title: &str) -> bool {
    if tokens.is_empty() {
        return true;
    }
    use vapor_proto::AttentionKind;
    let attention = task.attention.as_ref();
    let kind = attention
        .map(|a| match a.kind {
            AttentionKind::Permission => "Permission",
            AttentionKind::Question => "Question",
            AttentionKind::Auth => "Sign-in",
            AttentionKind::Limit => "Limit",
            AttentionKind::Error => "Error",
        })
        .unwrap_or_default();
    let hay = [
        title,
        task.title.as_str(),
        task.project.as_str(),
        task.prompt.as_str(),
        task.headline.as_str(),
        task.provider.as_str(),
        task.cwd.as_str(),
        task.model.as_deref().unwrap_or_default(),
        attention.map(|a| a.message.as_str()).unwrap_or_default(),
        kind,
        task.account_id
            .as_ref()
            .map(|a| a.0.as_str())
            .unwrap_or_default(),
        task.host_id
            .as_ref()
            .map(|h| h.0.as_str())
            .unwrap_or_default(),
    ]
    .join("\n")
    .to_lowercase();
    tokens.iter().all(|tok| hay.contains(tok))
}

fn extract_session_art(task: &TaskRecord) -> (Option<String>, String, String) {
    if let Some(art) = task.facets.get("session-art") {
        let sha = art
            .get("icon_sha256")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let glyph = art
            .get("fallback_glyph")
            .and_then(|v| v.as_str())
            .unwrap_or("\u{f06a9}")
            .to_string();
        let hex = art
            .get("accent_hex")
            .and_then(|v| v.as_str())
            .unwrap_or("#e85d2a")
            .to_string();
        return (sha, glyph, hex);
    }
    let default_hex = match task.provider {
        vapor_proto::ProviderKind::Claude => "#e85d2a",
        vapor_proto::ProviderKind::Codex => "#3db89a",
        vapor_proto::ProviderKind::Antigravity => "#8b7cf6",
    };
    (None, "\u{f06a9}".to_string(), default_hex.to_string())
}

// =============================================================================
// ProjectCatalog Git-Worktree Folding
// =============================================================================

/// Repository group folding short-lived linked git worktrees under their parent repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldedProjectGroup {
    pub repo_name: String,
    pub primary: ProjectInfo,
    pub worktrees: Vec<ProjectInfo>,
}

/// Folds linked git worktrees (`worktree_of: Some(repo)`) under their parent repository.
#[must_use]
pub fn fold_project_worktrees(projects: &[ProjectInfo]) -> Vec<FoldedProjectGroup> {
    let mut primaries = BTreeMap::new();
    let mut worktrees: BTreeMap<_, Vec<ProjectInfo>> = BTreeMap::new();

    for p in projects {
        if let Some(ref parent) = p.worktree_of {
            worktrees
                .entry((parent.clone(), p.host_id.clone()))
                .or_default()
                .push(p.clone());
        } else {
            primaries.insert((p.name.clone(), p.host_id.clone()), p.clone());
        }
    }

    // Ensure orphan worktrees whose main checkout wasn't listed still get a group header.
    for (repo, wts) in &worktrees {
        if !primaries.contains_key(repo)
            && let Some(first) = wts.first()
        {
            primaries.insert(
                repo.clone(),
                ProjectInfo {
                    facets: Default::default(),
                    facet_id: String::new(),
                    name: repo.0.clone(),
                    path: first.path.clone(),
                    active_rex_session: wts.iter().any(|w| w.active_rex_session),
                    host_id: first.host_id.clone(),
                    worktree_of: None,
                },
            );
        }
    }

    primaries
        .into_iter()
        .map(|(group, primary)| {
            let mut wts = worktrees.remove(&group).unwrap_or_default();
            wts.sort_by(|a, b| a.name.cmp(&b.name));
            FoldedProjectGroup {
                repo_name: group.0,
                primary,
                worktrees: wts,
            }
        })
        .collect()
}

// =============================================================================
// Unified KeyIntent Resolver
// =============================================================================

/// Active modal input context when resolving a keystroke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    #[default]
    Normal,
    Search,
    Composer,
    ContextMenu,
}

/// Platform-neutral keystroke descriptor from AppKit, UIKit, or Crossterm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyStroke {
    /// Key name: `"j"`, `"k"`, `"/"`, `"."`, `" "`, `"Enter"`, `"Esc"`, `"Tab"`, `"Up"`, `"Down"`, `"Backspace"`, etc.
    pub key: String,
    #[serde(default)]
    pub meta: bool,
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub alt: bool,
    #[serde(default)]
    pub shift: bool,
    #[serde(default)]
    pub mode: InputMode,
}

/// Canonical semantic action emitted by [`resolve_key_intent`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "intent", content = "arg", rename_all = "snake_case")]
pub enum KeyIntent {
    ProbePool,
    OpenContextMenu,
    SwitchTab(WorkspaceTab),
    CyclePane,
    Quit,
    SelectNext,
    ToggleVoiceDictation,
    OpenComposer,
    Noop,
    Backspace,
    Dismiss,
    InsertText(String),
    ToggleGraphics,
    SelectPrev,
    OpenSearch,
    Confirm,
}

include!("workspace_keys.rs");

#[test]
fn sessions_never_route_an_edit_title_shortcut() {
    assert_eq!(normal_key("r"), KeyIntent::Noop);
    assert_eq!(meta_key("r"), KeyIntent::Noop);
}

/// Resolves a platform [`KeyStroke`] into a deterministic [`KeyIntent`].
#[must_use]
pub fn resolve_key_intent(stroke: &KeyStroke) -> KeyIntent {
    let k = stroke.key.as_str();

    // Global chords active in every mode (including inside Composer / Search!).
    if stroke.ctrl && (k == " " || k == "Space" || k == "\0") {
        return KeyIntent::ToggleVoiceDictation;
    }
    if stroke.meta {
        return meta_key(&k.to_ascii_lowercase());
    }

    match stroke.mode {
        InputMode::Search | InputMode::Composer => match k {
            "Esc" | "Escape" => KeyIntent::Dismiss,
            "Enter" | "Return" => KeyIntent::Confirm,
            "Backspace" => KeyIntent::Backspace,
            "Down" if stroke.mode == InputMode::Search => KeyIntent::SelectNext,
            "Up" if stroke.mode == InputMode::Search => KeyIntent::SelectPrev,
            _ if !stroke.ctrl && !stroke.alt && k.chars().count() == 1 => {
                KeyIntent::InsertText(k.to_string())
            }
            _ => KeyIntent::Noop,
        },
        InputMode::ContextMenu => match k {
            "j" | "Down" => KeyIntent::SelectNext,
            "k" | "Up" => KeyIntent::SelectPrev,
            "Enter" | "Return" => KeyIntent::Confirm,
            "Esc" | "Escape" | "." | "q" => KeyIntent::Dismiss,
            _ => KeyIntent::Noop,
        },
        InputMode::Normal => normal_key(k),
    }
}
