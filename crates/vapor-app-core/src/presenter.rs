// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The old terminal's session list and its keys. The daemon uses `trail_session_id` and
//! `matches_query`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use vapor_proto::{LandingPhase, TaskRecord, TaskState, ViewportClass};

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

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::{AttentionKind, HostId, ProviderKind, TaskAttention, TaskOrigin};

    fn session(id: &str, title: &str, state: TaskState, updated: u64) -> TaskRecord {
        TaskRecord {
            id: id.to_string(),
            prompt: format!("@vapor {title}"),
            title: title.to_string(),
            provider: ProviderKind::Claude,
            cwd: "/Users/dev/src/vapor".to_string(),
            project: "vapor".to_string(),
            rex_session: "vapor".to_string(),
            rex_window: Some("main".to_string()),
            rex_block: Some("blk-1".to_string()),
            account_id: None,
            session_id: None,
            pid: None,
            state,
            headline: "Working".to_string(),
            created_at_secs: 1000,
            updated_at_secs: updated,
            host_id: None,
            tier: None,
            model: None,
            attention: None,
            origin: TaskOrigin::Dispatch,
            facets: BTreeMap::new(),
        }
    }

    #[test]
    fn an_idle_session_whose_pull_request_lands_is_working() {
        let mut task = session("t1", "ship it", TaskState::Idle, 10);
        assert_eq!(SessionBucket::classify(&task), SessionBucket::Ready);
        let mut phase = |phase: &str, state: TaskState| {
            task.state = state;
            task.facets.insert(
                vapor_proto::LANDING_FACET.into(),
                serde_json::json!({
                    "repo": "vaportown/vapor", "pr": 84, "phase": phase,
                    "url": "https://github.com/vaportown/vapor/pull/84",
                    "checks_passed": 1, "checks_total": 2,
                }),
            );
            SessionBucket::classify(&task)
        };
        for held in ["checking", "failed", "merging"] {
            assert_eq!(
                phase(held, TaskState::Idle),
                SessionBucket::Working,
                "{held}"
            );
        }
        for over in ["merged", "advisory", "abandoned", "a-later-phase"] {
            assert_eq!(phase(over, TaskState::Idle), SessionBucket::Ready, "{over}");
        }
        // The landing changes nothing for a session that is not idle.
        assert_eq!(phase("checking", TaskState::Exited), SessionBucket::Recent);
        assert_eq!(phase("merged", TaskState::Working), SessionBucket::Working);
    }

    #[test]
    fn a_refresh_selects_one_session_even_if_hosts_reuse_an_id() {
        let mut a = session("same", "First", TaskState::Working, 110);
        let mut b = session("same", "Second", TaskState::Working, 100);
        a.host_id = Some(HostId("studio".into()));
        b.host_id = Some(HostId("laptop".into()));
        let selected = |view: &SessionPresentation| {
            let rows = &view.sections[0].rows;
            rows.iter().map(|r| r.selected).collect::<Vec<_>>()
        };
        let mut browser = SessionBrowser::new();
        let first = browser.present(&[a.clone(), b.clone()], ViewportClass::Compact);
        assert_eq!(selected(&first), [true, false]);
        browser.select_record(&b);
        let moved = browser.present(&[a.clone(), b.clone()], ViewportClass::Compact);
        assert_eq!(selected(&moved), [false, true]);
        b.updated_at_secs = 120;
        let refreshed = browser.present(&[a, b.clone()], ViewportClass::Compact);
        assert_eq!(selected(&refreshed), [true, false]);
        assert_eq!(refreshed.sections[0].rows[0].task, b);
    }

    #[test]
    fn a_newer_session_leaves_the_selection_where_it_was() {
        let mut waiting = session("t-1", "Fix auth", TaskState::Waiting, 100);
        waiting.attention = Some(TaskAttention {
            kind: AttentionKind::Permission,
            message: "Approve command".into(),
            since_secs: 99,
        });
        let mut rows = vec![
            waiting,
            session("t-2", "Build SQLite", TaskState::Working, 200),
        ];
        let mut browser = SessionBrowser::new();
        browser.select_task_id(Some("t-2".into()));
        browser.present(&rows, ViewportClass::Compact);
        rows.push(session("t-4", "New session", TaskState::Working, 500));
        let view = browser.present(&rows, ViewportClass::Compact);
        assert_eq!(view.selected_task_id.as_deref(), Some("t-2"));
        assert_eq!(view.sections[0].bucket, SessionBucket::NeedsYou);
        let empty = browser.present(&[], ViewportClass::Compact);
        assert!(empty.selected_task_id.is_none());
    }

    #[test]
    fn modified_keys_keep_their_meaning_in_each_mode() {
        let intent = |key: &str, ctrl, meta, mode| {
            resolve_key_intent(&KeyStroke {
                key: key.into(),
                ctrl,
                meta,
                alt: false,
                shift: false,
                mode,
            })
        };
        assert_eq!(
            intent(" ", true, false, InputMode::Composer),
            KeyIntent::ToggleVoiceDictation
        );
        assert_eq!(
            intent("k", false, true, InputMode::Normal),
            KeyIntent::OpenSearch
        );
    }
}
