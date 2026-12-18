// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Shared client brain (`AppCoreStore`), Embedded TypeScript + pure-compute WASM sandbox,
//! first-party `.ts` plugins (`@vapor/bonsai-namer`, `@vapor/forum`), procedural `128×128` icons,
//! and C-ABI / Swift FFI surface for `vapor-tui`, `Vapor.app`, and `VaporIOS`.

#[cfg(feature = "surface")]
uniffi::setup_scaffolding!();
#[cfg(feature = "surface")]
pub mod bindings;
#[cfg(feature = "plugins")]
pub mod builtin_plugins;
pub mod ffi;
#[cfg(feature = "plugins")]
pub mod forum_page;
pub mod icons;
pub mod local_apps;
pub mod markdown;
#[cfg(feature = "native-session")]
pub mod network_session;
pub mod sessions_table;
pub mod workflow_preview;
#[cfg(feature = "native-session")]
pub use network_session::{
    SurfaceHttpReply, SurfaceRequestOptions, SurfaceSession, surface_request,
    surface_request_with_options,
};
#[cfg(feature = "surface")]
pub mod mobile_replica;
pub mod pool_projection;
#[cfg(feature = "plugins")]
mod presentation_limits;
pub mod presenter;
pub mod project_labels;
#[cfg(feature = "sealed-files")]
pub mod sealed_files;
#[cfg(feature = "surface")]
pub mod session_projection;
#[cfg(feature = "plugins")]
pub mod ts_runtime;
#[cfg(feature = "plugins")]
pub mod ts_strip;
/// The remote view transport for the Mac and iPhone viewers. Off by default: the
/// framework links it only when built with the `view` feature.
#[cfg(feature = "view")]
pub use vapor_view as view;
#[cfg(feature = "plugins")]
pub mod wasm_compute;
#[cfg(feature = "view")]
mod watch;
#[cfg(feature = "view")]
mod watch_ffi;

use std::path::Path;
use std::sync::{Arc, Mutex};

#[cfg(feature = "plugins")]
use serde_json::Value;
#[cfg(feature = "plugins")]
use vapor_proto::{ForumSnapshot, NameTaskOutput, ViewNode};
use vapor_proto::{
    HostId, PoolEvent, PoolSnapshot, ProjectInfo, TaskRecord, ThemeTokens, ViewportClass,
};
use vapor_store::VaporStore;

#[cfg(feature = "plugins")]
pub use builtin_plugins::{BONSAI_NAMER_TS, FORUM_PLUGIN_TS};
pub use icons::{
    AvatarKind, ProceduralIcon, SESSION_FALLBACK_GLYPHS, generate_identity_icon_png,
    generate_procedural_icon_png, parse_hex_rgba, render_canvas2d_pixmap,
};
pub use presenter::{
    FoldedProjectGroup, InputMode, KeyIntent, KeyStroke, PresentedSessionRow,
    PresentedSessionSection, SessionBrowser, SessionBucket, SessionPresentation, WorkspaceTab,
    fold_project_worktrees, resolve_key_intent,
};
#[cfg(feature = "plugins")]
pub use ts_runtime::{
    DEFAULT_MAX_MEMORY_BYTES, DEFAULT_SLOT_FUEL, DEFAULT_SLOT_TIMEOUT, PluginFailure,
    TsPluginEngine, TsSandboxLimits, compose_slot_advice,
};
#[cfg(feature = "plugins")]
pub use ts_strip::strip_typescript;
pub use vapor_proto::{WorkspacePage, valid_workspace_page_id};
#[cfg(feature = "plugins")]
pub use wasm_compute::WasmComputeInstance;

struct CoreInner {
    live_tasks: Option<Vec<TaskRecord>>,
    #[cfg(feature = "surface")]
    projection: session_projection::Projection,
    snapshot: PoolSnapshot,
    projects: Vec<ProjectInfo>,
    browser: SessionBrowser,
    #[cfg(feature = "plugins")]
    ts_engine: TsPluginEngine,
}

/// Thread-safe unified client state store shared across `vapor-tui`, `Vapor.app`, and `VaporIOS`.
#[derive(Clone)]
pub struct AppCoreStore {
    db: VaporStore,
    inner: Arc<Mutex<CoreInner>>,
}

impl std::fmt::Debug for AppCoreStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppCoreStore").finish_non_exhaustive()
    }
}

impl AppCoreStore {
    /// Creates an in-memory [`AppCoreStore`] preloaded with `@vapor/bonsai-namer` and `@vapor/forum`.
    pub fn new_in_memory(device_id: &str) -> Result<Self, String> {
        let db = VaporStore::open_in_memory(device_id)?;
        Self::from_store(db)
    }

    /// Opens an [`AppCoreStore`] backed by an on-disk SQLite `vapor.db`.
    pub fn open(db_path: &Path, device_id: &str) -> Result<Self, String> {
        let db = VaporStore::open(db_path, device_id)?;
        Self::from_store(db)
    }

    /// Wraps an existing [`VaporStore`] and initializes built-in `.ts` plugins (`@vapor/bonsai-namer`, `@vapor/forum`).
    pub fn from_store(db: VaporStore) -> Result<Self, String> {
        #[cfg(feature = "plugins")]
        let ts_engine = {
            let mut ts_engine = TsPluginEngine::new();
            ts_engine.register_ts_plugin("@vapor/bonsai-namer", BONSAI_NAMER_TS)?;
            ts_engine.register_ts_plugin("@vapor/forum", FORUM_PLUGIN_TS)?;
            for plugin in db.list_registered_plugins()? {
                ts_engine.register_installed_plugin(&plugin)?;
            }
            ts_engine
        };

        Ok(Self {
            db,
            inner: Arc::new(Mutex::new(CoreInner {
                snapshot: PoolSnapshot::default(),
                projects: Vec::new(),
                live_tasks: None,
                #[cfg(feature = "surface")]
                projection: session_projection::Projection::default(),
                browser: SessionBrowser::new(),
                #[cfg(feature = "plugins")]
                ts_engine,
            })),
        })
    }

    /// Returns the underlying SQLite [`VaporStore`].
    #[must_use]
    pub fn store(&self) -> &VaporStore {
        &self.db
    }

    /// Returns the canonical Obsidian Swiss-Grid design tokens.
    #[must_use]
    pub fn theme_tokens(&self) -> ThemeTokens {
        ThemeTokens::obsidian_swiss_grid()
    }

    /// Replaces the live [`PoolSnapshot`].
    pub fn apply_snapshot(&self, snapshot: PoolSnapshot) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.snapshot = snapshot;
    }

    /// Returns the current [`PoolSnapshot`].
    pub fn snapshot(&self) -> PoolSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot
            .clone()
    }

    /// Replaces the known project list and folds git worktrees on presentation.
    pub fn set_projects(&self, projects: Vec<ProjectInfo>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.projects = projects;
    }

    /// Returns git-worktree-folded project groups.
    pub fn folded_projects(&self) -> Vec<FoldedProjectGroup> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        fold_project_worktrees(&guard.projects)
    }

    /// Applies a local typed event or a host-stamped native relay envelope.
    pub fn apply_event_json(&self, raw: &str) -> Result<(), String> {
        let (event, host) = pool_projection::decode(raw, None)?;
        self.apply_host_event(event, host.as_ref())
    }

    /// Applies an incremental [`PoolEvent`] to the live pool and task projection.
    pub fn apply_event(&self, event: PoolEvent) -> Result<(), String> {
        self.apply_host_event(event, None)
    }

    fn apply_host_event(&self, event: PoolEvent, host: Option<&HostId>) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if pool_projection::is_task_event(&event) {
            pool_projection::apply_tasks(self.live_tasks(&mut guard)?, event, host)?;
            #[cfg(feature = "surface")]
            guard.projection.invalidate();
        } else {
            pool_projection::apply(&mut guard.snapshot, event, host)?;
        }
        Ok(())
    }

    fn live_tasks<'a>(&self, state: &'a mut CoreInner) -> Result<&'a mut Vec<TaskRecord>, String> {
        if state.live_tasks.is_none() {
            state.live_tasks = Some(self.db.list_tasks()?);
        }
        Ok(state.live_tasks.as_mut().expect("initialized above"))
    }

    /// Replaces the client projection without publishing a remote snapshot as local edits.
    pub fn replace_tasks(&self, tasks: Vec<TaskRecord>) -> Result<(), String> {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        state.live_tasks = Some(tasks);
        #[cfg(feature = "surface")]
        state.projection.invalidate();
        Ok(())
    }

    /// Ensures `task.facets["session-art"]` and its `128×128` PNG blob in `_vapor_blobs` exist.
    pub fn ensure_session_art(&self, task: &mut TaskRecord) -> Result<(), String> {
        if !task.facets.contains_key("session-art") {
            let icon = generate_procedural_icon_png(&task.id, None, 128)?;
            let sha = self
                .db
                .put_blob("image/png", &icon.png_bytes, task.updated_at_secs)?;
            task.facets.insert(
                "session-art".to_string(),
                serde_json::json!({
                    "icon_sha256": sha,
                    "fallback_glyph": icon.fallback_glyph,
                    "accent_hex": icon.accent_hex,
                }),
            );
        }
        Ok(())
    }

    /// Updates the multi-word search filter on `SessionBrowser`.
    pub fn set_search_query(&self, query: impl Into<String>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.browser.set_query(query);
    }

    pub fn search_query(&self) -> String {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .browser
            .query()
            .to_string()
    }

    /// Moves session selection by `delta` (`+1` down, `-1` up), keeping selection stable by ID.
    pub fn move_session_selection(&self, delta: isize) -> Option<String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let CoreInner {
            browser,
            live_tasks,
            ..
        } = &mut *guard;
        let offline;
        let tasks = match live_tasks.as_deref() {
            Some(rows) => rows,
            None => {
                offline = self.db.list_tasks().unwrap_or_default();
                &offline
            }
        };
        browser.move_selection(tasks, delta)
    }

    /// Selects a specific task ID in `SessionBrowser`.
    pub fn select_task(&self, id: Option<String>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.browser.select_task_id(id);
    }

    /// Presents grouped sessions (`Needs you` / `Working` / `Ready` / `Recent`) for `viewport`.
    pub fn present_sessions(&self, viewport: ViewportClass) -> SessionPresentation {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let CoreInner {
            browser,
            live_tasks,
            ..
        } = &mut *guard;
        let offline;
        let tasks = match live_tasks.as_deref() {
            Some(rows) => rows,
            None => {
                offline = self.db.list_tasks().unwrap_or_default();
                &offline
            }
        };
        browser.present(tasks, viewport)
    }
}

#[cfg(feature = "plugins")]
impl AppCoreStore {
    /// Registers or hot-reloads a TypeScript plugin (`definePlugin({ ... })`).
    pub fn register_ts_plugin(&self, id: &str, ts_source: &str) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.ts_engine.register_ts_plugin(id, ts_source)
    }

    /// Lists renderer-backed pages available to this local device.
    pub fn workspace_pages(&self) -> Vec<WorkspacePage> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ts_engine
            .workspace_pages()
    }

    /// Lists loaded TypeScript plugin IDs.
    pub fn list_ts_plugin_ids(&self) -> Vec<String> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ts_engine
            .plugin_ids()
    }

    /// Runs `nameTask` across loaded TS plugins (e.g. `@vapor/bonsai-namer`) and stores any generated
    /// `128×128` PNG icon in `_vapor_blobs`.
    pub fn name_task_with_plugins(
        &self,
        ctx_json: &Value,
    ) -> Result<Option<NameTaskOutput>, String> {
        let out = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.ts_engine.evaluate_name_task(ctx_json)?
        };
        if let Some(sha) = out
            .as_ref()
            .and_then(|res| res.facets.get("session-art"))
            .and_then(|art| art["icon_sha256"].as_str())
            && let Some(id) = ctx_json.pointer("/task/id").and_then(Value::as_str)
            && let Ok(icon) = generate_procedural_icon_png(id, None, 128)
            && sha == icon.sha256
        {
            // A storage error must not discard the title that the namer supplied.
            let _ = self.db.put_blob("image/png", &icon.png_bytes, 0);
        }
        Ok(out)
    }

    /// Evaluates registered UI slot lenses (`:before` / `:after` / `:around` / `:replace`) for `slot_id`,
    /// failing open to `default_node` if a user plugin throws or exceeds fuel.
    pub fn evaluate_slot(
        &self,
        slot_id: &str,
        entity_json: &Value,
        default_node: ViewNode,
    ) -> ViewNode {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .ts_engine
            .evaluate_slot(slot_id, entity_json, default_node.clone())
            .unwrap_or(default_node)
    }

    /// Evaluates a declarative workspace page (such as `"forum"` from `@vapor/forum`).
    pub fn evaluate_page(&self, page_id: &str, state_json: &Value) -> Result<ViewNode, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.ts_engine.evaluate_page(page_id, state_json)
    }

    /// Evaluates the `@vapor/forum` page directly from the SQLite Forum snapshot for `project`.
    pub fn present_forum_page(
        &self,
        project: &str,
        focused_thread_id: Option<&str>,
    ) -> Result<(ForumSnapshot, ViewNode, u64), String> {
        let snap = self.db.forum_snapshot(project)?;
        let snapshot_state = forum_page::index_state(&snap);
        let focused = if let Some(thread) = focused_thread_id {
            Some(forum_page::thread_state(&self.db, project, thread, None)?)
        } else {
            None
        };
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let badge = guard
            .ts_engine
            .evaluate_badge_count("@vapor/forum", &snapshot_state)?;
        let node = guard
            .ts_engine
            .evaluate_page("forum", focused.as_ref().unwrap_or(&snapshot_state))?;
        Ok((snap, node, badge))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::ffi::CString;
    #[cfg(feature = "plugins")]
    use std::time::Duration;
    use vapor_proto::{AttentionKind, ProviderKind, TaskAttention, TaskOrigin, TaskState};

    #[cfg(feature = "plugins")]
    use vapor_proto::{ForumDecisionStatus, ForumQuestionAudience, UiSlotId};

    pub(super) fn mk_task(id: &str, title: &str, state: TaskState, updated: u64) -> TaskRecord {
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
        use crate::presenter::SessionBucket;
        let mut task = mk_task("t1", "ship it", TaskState::Idle, 10);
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
    fn session_art_follows_the_id_through_renames_and_distinguishes_matching_titles() {
        let core = AppCoreStore::new_in_memory("test-dev").unwrap();
        let art = |id, title| {
            let mut task = mk_task(id, title, TaskState::Working, 100);
            core.ensure_session_art(&mut task).unwrap();
            task.facets.remove("session-art").unwrap()
        };
        assert_eq!(art("t-1", "First"), art("t-1", "Renamed"));
        assert_ne!(art("t-1", "First"), art("t-2", "First"));
    }

    #[cfg(feature = "plugins")]
    #[test]
    fn bonsai_namer_and_around_slot_lens_wrap_default_slot_in_icon_tile() {
        let core = AppCoreStore::new_in_memory("test-dev").unwrap();
        let mut task = mk_task("t-1", "vapor", TaskState::Working, 100);
        let ctx = serde_json::json!({
            "reason": "terminal_title",
            "task": task,
            "signals": {
                "terminal_title": "✳ Fix router header parsing | vapor",
                "prompt": "@vapor fix router",
                "cwd": "/Users/dev/src/vapor/",
                "state": "working"
            }
        });

        let named = core.name_task_with_plugins(&ctx).unwrap().expect("named");
        assert_eq!(named.title.as_deref(), Some("Fix router header parsing"));
        let art = named.facets.get("session-art").expect("session-art facet");
        let sha = art["icon_sha256"].as_str().expect("icon_sha256");
        assert_eq!(sha.len(), 64);
        // Blob was stored in _vapor_blobs!
        let blob = core.store().get_blob(sha).unwrap().expect("png blob");
        assert_eq!(&blob.data[..8], b"\x89PNG\r\n\x1a\n");

        task.facets = named.facets.clone();
        let default_badge = ViewNode::BadgePill {
            label: "CLAUDE".into(),
            accent_hex: "#e85d2a".into(),
        };
        let wrapped = core.evaluate_slot(
            UiSlotId::SESSION_ROW_LEADING_VISUAL,
            &serde_json::to_value(&task).unwrap(),
            default_badge.clone(),
        );
        match wrapped {
            ViewNode::IconTile {
                icon_sha256,
                child: Some(inner),
                ..
            } => {
                assert_eq!(icon_sha256.as_deref(), Some(sha));
                assert_eq!(*inner, default_badge);
            }
            other => panic!("expected IconTile wrapping DefaultSlot, got {other:?}"),
        }
    }

    #[cfg(feature = "plugins")]
    #[test]
    fn forum_ts_plugin_renders_sections_threads_and_owner_badge() {
        let core = AppCoreStore::new_in_memory("test-dev").unwrap();
        let (thr, _) = core
            .store()
            .forum_post(
                "vapor",
                None,
                "Unified Store Rollout",
                "coord",
                "Syncing WAL outbox with D1",
                200,
            )
            .unwrap();
        core.store()
            .forum_decide(
                "vapor",
                "Obsidian Tokens",
                "Use #141414 panel across TUI, Mac, and iOS",
                ForumDecisionStatus::Kept,
                "owner",
                205,
            )
            .unwrap();
        core.store()
            .forum_ask_question(
                "vapor",
                ForumQuestionAudience::Owner,
                "worker-a",
                "Approve R2 10GB cap?",
                210,
            )
            .unwrap();

        let claim = vapor_proto::forum_claim::ClaimCommand {
            project: "vapor".into(),
            work_item_id: format!("claim.{}.review", core.store().device_id()),
            request_id: "first".into(),
            expected_fence: 0,
            operation: vapor_proto::forum_claim::ClaimOperation::Claim {
                title: "Review import support".into(),
                advisory_paths: vec![],
                depends_on: vec![],
                lease_secs: 60,
            },
        };
        core.store()
            .person_forum_claim("test-dev", &claim, || 200)
            .unwrap();
        let (_snap, page_node, badge) = core.present_forum_page("vapor", None).unwrap();
        assert_eq!(badge, 1);
        match page_node {
            ViewNode::SectionList { sections } => {
                assert_eq!(sections.len(), 5);
                assert_eq!(sections[2].id, "fenced_tasks");
                assert!(sections[2].items.is_empty());
                assert_eq!(sections[3].id, "expired_claims");
                assert_eq!(sections[3].items[0].badge.as_deref(), Some("EXPIRED"));
                assert_eq!(
                    sections[3].items[0].subtitle.as_deref(),
                    Some("person · fence 1 · due 1970-01-01 00:04:20 UTC")
                );
                assert_eq!(sections[0].items.len(), 1);
                assert_eq!(sections[1].items[0].badge.as_deref(), Some("NEEDS OWNER"));
            }
            other => panic!("expected SectionList, got {other:?}"),
        }

        let (_, thread_node, _) = core.present_forum_page("vapor", Some(&thr.id)).unwrap();
        assert!(matches!(thread_node, ViewNode::ThreadView { .. }));
    }

    #[cfg(feature = "plugins")]
    #[test]
    fn long_forum_thread_opens_in_a_bounded_page() {
        let core = AppCoreStore::new_in_memory("fixture").unwrap();
        let body = "The project review reports a measured observation. ".repeat(67);
        let (thread, _) = core
            .store()
            .forum_post("lab", None, "Reviews", "Reviewer", &body, 1)
            .unwrap();
        for time in 2..=52 {
            core.store()
                .forum_post("lab", Some(&thread.id), "", "Reviewer", &body, time)
                .unwrap();
        }
        let (_, page, _) = core.present_forum_page("lab", Some(&thread.id)).unwrap();
        assert!(matches!(&page, ViewNode::ThreadView { posts, .. } if !posts.is_empty()));
        assert!(serde_json::to_vec(&page).unwrap().len() <= 128 * 1024);
    }

    #[cfg(feature = "plugins")]
    #[test]
    fn plugin_enums_reverse_map_numbers_and_leave_string_aliases_one_way() {
        let result = TsPluginEngine::eval_ts_to_json(
            r#"enum Mode { Read = "read", Copy = Read, Start = 4, Next }
               [Mode.Copy, "read" in Mode, Mode.Next, Mode[5]];"#,
            TsSandboxLimits::default(),
        )
        .unwrap();
        assert_eq!(result, serde_json::json!(["read", false, 5, "Next"]));
    }

    #[cfg(feature = "plugins")]
    #[test]
    fn ts_sandbox_enforces_fuel_cap_memory_cap_zero_io_and_wasi_free_wasm() {
        // 1. Infinite loop killed by instruction fuel cap.
        let inf = TsPluginEngine::eval_ts_to_json(
            "let x: number = 0; while (true) { x++; } x;",
            TsSandboxLimits {
                max_fuel: 500,
                timeout: Duration::from_millis(50),
                max_memory_bytes: 1024 * 1024,
            },
        );
        assert!(inf.unwrap_err().contains("fuel limit"));

        // 2. Runaway allocation killed by memory cap.
        let mem = TsPluginEngine::eval_ts_to_json(
            "const s: string = 'abcdefgh'.repeat(2000); s;",
            TsSandboxLimits {
                max_fuel: 10_000,
                timeout: Duration::from_millis(50),
                max_memory_bytes: 4096,
            },
        );
        assert!(mem.unwrap_err().contains("memory limit"));

        // 3. Zero ambient OS/network globals.
        let globals = TsPluginEngine::eval_ts_to_json(
            "({ fetchType: typeof fetch, processType: typeof process, denoType: typeof Deno })",
            TsSandboxLimits::default(),
        )
        .unwrap();
        assert_eq!(
            globals,
            serde_json::json!({
                "fetchType": "undefined",
                "processType": "undefined",
                "denoType": "undefined"
            })
        );

        // 4. WASI-free pure-compute WASM (`(module (func (export "add") (param i32 i32) (result i32) local.get 0 local.get 1 i32.add))`).
        let wasm_add_bytes: Vec<u8> = vec![
            0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // magic + v1
            0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f, // type (i32,i32)->i32
            0x03, 0x02, 0x01, 0x00, // func 0 -> type 0
            0x07, 0x07, 0x01, 0x03, b'a', b'd', b'd', 0x00, 0x00, // export "add"
            0x0a, 0x09, 0x01, 0x07, 0x00, 0x20, 0x00, 0x20, 0x01, 0x6a,
            0x0b, // local.get 0 + local.get 1
        ];
        let ts_wasm = format!(
            "const bytes: number[] = {:?}; const mod = WebAssembly.instantiate(bytes); mod.instance.exports.add(19, 23);",
            wasm_add_bytes
        );
        let sum = TsPluginEngine::eval_ts_to_json(&ts_wasm, TsSandboxLimits::default()).unwrap();
        assert_eq!(sum, serde_json::json!(42));

        // 5. WASM module with WASI import section is rejected!
        let wasm_with_import: Vec<u8> = vec![
            0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // magic
            0x02, 0x07, 0x01, 0x01, b'w', 0x01, b'f', 0x00, 0x00, // 1 import -> forbidden!
        ];
        assert!(WasmComputeInstance::instantiate(&wasm_with_import).is_err());
    }

    #[test]
    fn navigation_refresh_selects_one_session_even_if_hosts_reuse_an_id() {
        let mut a = mk_task("same", "First", TaskState::Working, 110);
        let mut b = mk_task("same", "Second", TaskState::Working, 100);
        a.host_id = Some(vapor_proto::HostId("studio".into()));
        b.host_id = Some(vapor_proto::HostId("laptop".into()));
        let mut browser = SessionBrowser::new();
        let initial = browser.present(&[a.clone(), b.clone()], ViewportClass::Compact);
        assert_eq!(
            initial.sections[0]
                .rows
                .iter()
                .filter(|r| r.selected)
                .count(),
            1
        );
        assert!(initial.sections[0].rows[0].selected);
        browser.move_in_view(&initial, 1);
        let moved = browser.present(&[a.clone(), b.clone()], ViewportClass::Compact);
        assert!(!moved.sections[0].rows[0].selected);
        assert!(moved.sections[0].rows[1].selected);
        b.updated_at_secs = 120;
        let refreshed = browser.present(&[a, b.clone()], ViewportClass::Compact);
        assert!(refreshed.sections[0].rows[0].selected);
        assert_eq!(refreshed.sections[0].rows[0].task, b);
        assert!(!refreshed.sections[0].rows[1].selected);
    }

    #[test]
    fn session_browser_selection_stability_worktree_folding_keys_and_c_abi() {
        let core = AppCoreStore::new_in_memory("ffi-dev").unwrap();
        let mut t1 = mk_task("t-1", "Fix auth", TaskState::Waiting, 100);
        t1.attention = Some(TaskAttention {
            kind: AttentionKind::Permission,
            message: "Approve command".into(),
            since_secs: 99,
        });
        let t2 = mk_task("t-2", "Build SQLite", TaskState::Working, 200);
        let t3 = mk_task("t-3", "Ready session", TaskState::Idle, 150);
        core.replace_tasks(vec![t1, t2, t3]).unwrap();

        core.select_task(Some("t-2".into()));
        // Insert a newer task — selected_task_id MUST stay anchored on "t-2"!
        let t4 = mk_task("t-4", "Brand new session", TaskState::Working, 500);
        core.apply_event(PoolEvent::TaskUpdated(t4)).unwrap();
        let pres = core.present_sessions(ViewportClass::from_width_pt(400.0));
        assert_eq!(pres.viewport, ViewportClass::Compact);
        assert_eq!(pres.selected_task_id.as_deref(), Some("t-2"));
        assert_eq!(pres.sections[0].bucket, SessionBucket::NeedsYou);

        core.replace_tasks(Vec::new()).unwrap();
        assert!(
            core.present_sessions(ViewportClass::Compact)
                .selected_task_id
                .is_none()
        );
        assert_eq!(core.store().outbox_len().unwrap(), 0);

        // Worktree folding
        core.set_projects(vec![
            ProjectInfo {
                facets: Default::default(),
                facet_id: String::new(),
                name: "vapor".into(),
                path: "/src/vapor".into(),
                active_rex_session: true,
                host_id: None,
                worktree_of: None,
            },
            ProjectInfo {
                facets: Default::default(),
                facet_id: String::new(),
                name: "vapor-wt-1".into(),
                path: "/work/vapor-wt-1".into(),
                active_rex_session: false,
                host_id: None,
                worktree_of: Some("vapor".into()),
            },
        ]);
        let folded = core.folded_projects();
        assert_eq!(folded.len(), 1);
        assert_eq!(folded[0].worktrees.len(), 1);

        // KeyIntent resolution (`Ctrl+Space` voice dictation, `⌘K` search, `.` menu)
        assert_eq!(
            resolve_key_intent(&KeyStroke {
                key: " ".into(),
                ctrl: true,
                meta: false,
                alt: false,
                shift: false,
                mode: InputMode::Composer,
            }),
            KeyIntent::ToggleVoiceDictation
        );
        assert_eq!(
            resolve_key_intent(&KeyStroke {
                key: "k".into(),
                meta: true,
                ctrl: false,
                alt: false,
                shift: false,
                mode: InputMode::Normal,
            }),
            KeyIntent::OpenSearch
        );

        // C-ABI round-trip smoke check
        unsafe {
            let h = ffi::vapor_core_new(std::ptr::null(), std::ptr::null());
            assert!(!h.is_null());
            let c_pres = ffi::vapor_core_present_sessions_json(h, 800.0);
            assert!(!c_pres.is_null());
            ffi::vapor_core_string_free(c_pres);

            let seed = CString::new("vapor:session-1").unwrap();
            let mut png_len = 0usize;
            let png_ptr = ffi::vapor_core_generate_procedural_icon_png(
                seed.as_ptr(),
                std::ptr::null(),
                128,
                &mut png_len,
            );
            assert!(!png_ptr.is_null() && png_len > 64);
            ffi::vapor_core_bytes_free(png_ptr, png_len);
            ffi::vapor_core_free(h);
        }
    }
}
