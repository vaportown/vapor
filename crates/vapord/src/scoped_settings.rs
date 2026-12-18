// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The `routing.scoped` switch: placement and the model route read the global
//! definition's resolved settings instead of today's files.
//!
//! Off (the default), nothing here runs and the daemon reads `routing.toml` (or
//! `routing.json`) and `mission-routing.json` as it always has. On, each read of
//! routing settings first carries today's three files into the global definition in
//! `vapor.db`: seeded on first use, and appended as a new version whenever the files
//! change while every version so far came from them. Placement and the model route then
//! read the definition's resolved settings. Once a version comes from another writer, the
//! files are no longer carried or read. If the files hold a value no setting carries
//! unchanged, the seeding refuses, names the file and key, and this read falls back to
//! the files; `GET /v2/meta` names the file while it does.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use vapor_core::RoutingConfig;
use vapor_core::mission_routing::MissionRoutingPreferences;
use vapor_core::settings::{self, Layer, TodayApprovals, TodayConfig};
use vapor_proto::AccountRecord;
use vapor_proto::missions::WorkClass;
use vapor_providers::mission_routing::{ModelRoute, RoutePreview};
use vapor_store::VaporStore;
use vapor_store::definitions::{GLOBAL_OWNER, NewDefinitionVersion};

use crate::state::DaemonState;

/// The environment variable that turns the switch on at start: `1`, `on`, `true`, or
/// `yes`. Anything else, or nothing, leaves it off.
pub const ROUTING_SCOPED_ENV: &str = "VAPOR_ROUTING_SCOPED";

/// The switch's name, listed in `GET /v2/meta` while it is on.
pub const ROUTING_SCOPED_FEATURE: &str = "routing.scoped";

/// The facet on a session record that says which settings its routing read.
pub(crate) const SETTINGS_FACET: &str = "vapor.settings";

/// The cause of a version carried from today's files.
const SEEDED_CAUSE: &str = "convert";

pub(crate) fn enabled(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

/// Today's three files, read as today's readers read them.
#[derive(Debug, Clone, PartialEq)]
struct Files {
    /// After today's fail-open: an unreadable or malformed file is the default.
    routing: RoutingConfig,
    /// `None` when there is no file.
    mission_routing: Option<Result<MissionRoutingPreferences, String>>,
    /// `None` when there is no file.
    approvals: Option<Result<TodayApprovals, String>>,
}

fn read_files(home: &Path) -> Files {
    use std::io::Read;
    let mission_routing = vapor_providers::mission_routing::preference_path(home)
        .symlink_metadata()
        .is_ok()
        .then(|| vapor_providers::mission_routing::load_preferences(home));
    // Capped as the other two readers are, and opened only when it is a regular file:
    // opening a pipe would wait for a writer with the cache lock held.
    let path = home.join(".config/vapor/approvals.json");
    if std::fs::metadata(&path).is_ok_and(|m| !m.is_file()) {
        return Files {
            routing: crate::state::load_routing_config(home).1,
            mission_routing,
            approvals: Some(Err(APPROVALS_NOT_A_FILE.into())),
        };
    }
    let mut text = String::new();
    let approvals = match std::fs::File::open(&path)
        .and_then(|f| f.take(MAX_APPROVALS_BYTES + 1).read_to_string(&mut text))
    {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(Err(e.to_string())),
        Ok(n) if n as u64 > MAX_APPROVALS_BYTES => Some(Err("over 64 KiB".into())),
        Ok(_) => Some(serde_json::from_str::<TodayApprovals>(&text).map_err(|e| e.to_string())),
    };
    Files {
        routing: crate::state::load_routing_config(home).1,
        mission_routing,
        approvals,
    }
}

const MAX_APPROVALS_BYTES: u64 = 64 * 1024;

/// Why `approvals.json` was not read: something other than a regular file is there.
const APPROVALS_NOT_A_FILE: &str = "not a regular file";

/// What placement and the model route read from one version of the global definition.
#[derive(Debug)]
pub(crate) struct Snapshot {
    files: Files,
    /// The version's hash.
    pub(crate) global: String,
    pub(crate) placement: RoutingConfig,
    pub(crate) preferences: MissionRoutingPreferences,
    /// The nearest layer of every key placement and the model route read.
    set_by: BTreeMap<String, Layer>,
}

impl Snapshot {
    /// The record a routing decision carries: the definition it read and the scope that
    /// supplied each key it used.
    pub(crate) fn record(&self, keys: &[&str]) -> Value {
        let mut set_by = serde_json::Map::new();
        for k in keys {
            if let Some(layer) = self.set_by.get(*k) {
                set_by.insert((*k).to_owned(), json!(layer));
            }
        }
        json!({"config": {"global": self.global}, "set_by": set_by})
    }
}

/// Why a read fell back to the files.
#[derive(Debug, Clone, PartialEq)]
struct Fallback {
    /// Names the file or the cause, never a value: shown in `GET /v2/meta`.
    shown: String,
    /// For the log.
    detail: String,
}

impl Fallback {
    fn new(shown: impl Into<String>, detail: impl std::fmt::Display) -> Self {
        Self {
            shown: shown.into(),
            detail: detail.to_string(),
        }
    }
}

/// A test's stand-in for the model route's harness probes: given the family orders the
/// route read (`None` for the preferences file), the routes it finds.
#[cfg(test)]
pub(crate) type FakeRoutes = Arc<
    dyn Fn(WorkClass, Option<&MissionRoutingPreferences>) -> Result<Vec<ModelRoute>, String>
        + Send
        + Sync,
>;

/// The switch and the last snapshot.
#[derive(Default)]
pub(crate) struct ScopedNotes {
    on: AtomicBool,
    snapshot: Mutex<Option<Arc<Snapshot>>>,
    /// Why the last read fell back, while it did.
    fallback: Mutex<Option<Fallback>>,
    #[cfg(test)]
    pub(crate) fake_routes: Mutex<Option<FakeRoutes>>,
}

impl ScopedNotes {
    pub(crate) fn from_env() -> Self {
        let notes = Self::default();
        notes.on.store(
            enabled(std::env::var(ROUTING_SCOPED_ENV).ok().as_deref()),
            Ordering::Relaxed,
        );
        notes
    }
}

fn seed(files: &Files) -> Result<settings::SeededGlobal, Fallback> {
    let mission_routing = match &files.mission_routing {
        // Today's model route stops on a file it cannot read: so does the seeding, and
        // the read falls back to the file, which gives today's error.
        Some(Err(e)) => return Err(Fallback::new("mission-routing.json cannot be read", e)),
        Some(Ok(prefs)) => Some(prefs),
        None => None,
    };
    if let Some(Err(e)) = &files.approvals
        && e == APPROVALS_NOT_A_FILE
    {
        return Err(Fallback::new("approvals.json is not a regular file", e));
    }
    let approvals = files
        .approvals
        .as_ref()
        .map(|r| r.as_ref().map_err(String::as_str));
    settings::seed_global(&TodayConfig {
        routing: Some(&files.routing),
        mission_routing,
        approvals,
    })
    .map_err(|r| {
        let file = match r.source.as_str() {
            "routing" => "routing.toml",
            "mission_routing" => "mission-routing.json",
            "approvals" => "approvals.json",
            _ => "the settings files",
        };
        Fallback::new(
            format!("{file} holds a value no setting carries unchanged"),
            r,
        )
    })
}

/// Admission and the wrapper must interpret the recorded document the same way. The
/// settings resolver supplies defaults for an omitted key, including on malformed
/// input; a damaged routing branch is not an instruction to select those defaults.
pub(crate) fn resolved_definition(body: &[u8]) -> Result<settings::Resolved, String> {
    if body.len() > settings::MAX_DEFINITION_BYTES {
        return Err("global definition exceeds its size limit".into());
    }
    let doc: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    if doc.get("vapor").and_then(Value::as_str) != Some(settings::DEFINITION_FORMAT) {
        return Err("invalid global definition format".into());
    }
    let resolved = settings::resolve_global(&doc);
    if resolved.problems.iter().any(|p| {
        p.path.is_empty()
            || p.path == "/route"
            || p.path == settings::CLASS_ORDERS_KEY
            || p.path.starts_with("/route/class_orders/")
    }) {
        return Err("invalid routing settings in global definition".into());
    }
    Ok(resolved)
}

/// Carries the files into the global definition when they changed and every version so
/// far came from them, then reads the newest version. Once another writer writes a
/// version, the files are no longer carried and are not read.
fn sync(db: &VaporStore, files: Files, now: u64) -> Result<Snapshot, Fallback> {
    let unreadable = |e: String| Fallback::new("the global definition cannot be read", e);
    let mut head = db.definition_head(GLOBAL_OWNER).map_err(unreadable)?;
    let seeded = match &head {
        Some(h) if h.cause != SEEDED_CAUSE => None,
        _ => Some(seed(&files)?),
    };
    if let Some(seeded) = &seeded {
        for _ in 0..3 {
            // A save that leaves the settings as they were adds no version.
            if head
                .as_ref()
                .is_some_and(|h| h.cause != SEEDED_CAUSE || h.body == seeded.bytes)
            {
                break;
            }
            let diff = head
                .as_ref()
                .and_then(|h| serde_json::from_slice::<Value>(&h.body).ok())
                .map(|before| settings::json_patch(&before, &seeded.document).to_string())
                .filter(|d| d.len() <= settings::MAX_DIFF_BYTES);
            let appended = db
                .definition_append(&NewDefinitionVersion {
                    owner: GLOBAL_OWNER,
                    expected_revision: head.as_ref().map(|h| h.revision),
                    body: &seeded.bytes,
                    author: "host",
                    author_session: None,
                    cause: SEEDED_CAUSE,
                    reason: "Carried from routing.toml, mission-routing.json, and approvals.json.",
                    diff: diff.as_deref(),
                    decision: None,
                    created: now,
                })
                .map_err(unreadable)?;
            head = match appended {
                Some(written) => Some(written),
                // Another writer moved the head: read it and decide again.
                None => db.definition_head(GLOBAL_OWNER).map_err(unreadable)?,
            };
        }
    }
    let head = head.ok_or_else(|| unreadable("no version was written".into()))?;
    // A version carried from other files, after three lost appends, is not these files'.
    if head.cause == SEEDED_CAUSE && seeded.is_none_or(|s| s.bytes != head.body) {
        return Err(Fallback::new(
            "the global definition holds other files' settings",
            "another reader carried other files three times",
        ));
    }
    if vapor_store::definitions::definition_hash(&head.body) != head.hash {
        return Err(unreadable(
            "stored global definition differs from its hash".into(),
        ));
    }
    let resolved = resolved_definition(&head.body).map_err(unreadable)?;
    let mut keys: Vec<&str> = settings::PLACEMENT_KEYS.to_vec();
    keys.push(settings::CLASS_ORDERS_KEY);
    Ok(Snapshot {
        files,
        global: head.hash,
        placement: settings::placement(&resolved).map_err(unreadable)?,
        preferences: settings::class_orders(&resolved).map_err(unreadable)?,
        set_by: settings::set_by_keys(&resolved, &keys),
    })
}

impl DaemonState {
    fn scoped_notes(&self) -> &ScopedNotes {
        self.runtime_scoped()
    }

    /// Whether the `routing.scoped` switch is on.
    pub fn routing_scoped(&self) -> bool {
        self.scoped_notes().on.load(Ordering::Relaxed)
    }

    /// Turns the `routing.scoped` switch on or off for this daemon. It starts as
    /// `VAPOR_ROUTING_SCOPED` sets it.
    pub fn set_routing_scoped(&self, on: bool) {
        self.scoped_notes().on.store(on, Ordering::Relaxed);
    }

    /// While the switch is on and its last read fell back to the files: why, naming the
    /// file or the cause and no value.
    pub(crate) fn routing_scoped_fallback(&self) -> Option<String> {
        if !self.routing_scoped() {
            return None;
        }
        let fallback = self.scoped_notes().fallback.lock();
        let fallback = fallback.unwrap_or_else(|e| e.into_inner());
        fallback.as_ref().map(|f| f.shown.clone())
    }

    /// The settings placement and the model route read, from the global definition, or
    /// `None` while the switch is off or when the read fell back, in which case the
    /// caller reads the files as it always has. Blocking: reads files and the store.
    pub(crate) fn scoped_snapshot_blocking(&self, home: &Path) -> Option<Arc<Snapshot>> {
        if !self.routing_scoped() {
            return None;
        }
        let notes = self.scoped_notes();
        let db = match self.vapor_store() {
            Ok(db) => db,
            Err(e) => {
                self.note_fallback(Fallback::new("the store is unavailable", e));
                return None;
            }
        };
        // Files are read under the lock, so a reader that read older files never
        // carries them after one that read newer files.
        let mut slot = notes.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        let files = read_files(home);
        if let Some(cached) = slot.as_ref()
            && cached.files == files
            && db
                .definition_head_hash(GLOBAL_OWNER)
                .ok()
                .flatten()
                .as_deref()
                == Some(cached.global.as_str())
        {
            return Some(Arc::clone(cached));
        }
        match sync(&db, files, Self::now_secs()) {
            Ok(snapshot) => {
                let snapshot = Arc::new(snapshot);
                *slot = Some(Arc::clone(&snapshot));
                *notes.fallback.lock().unwrap_or_else(|e| e.into_inner()) = None;
                Some(snapshot)
            }
            Err(why) => {
                *slot = None;
                drop(slot);
                self.note_fallback(why);
                None
            }
        }
    }

    /// [`Self::scoped_snapshot_blocking`] on the blocking pool.
    pub(crate) async fn scoped_snapshot(&self) -> Option<Arc<Snapshot>> {
        if !self.routing_scoped() {
            return None;
        }
        let (state, home) = (self.clone(), self.effective_home_dir());
        crate::blocking::run(move || state.scoped_snapshot_blocking(&home))
            .await
            .ok()
            .flatten()
    }

    pub(crate) async fn catalog_accounts(&self) -> Vec<AccountRecord> {
        // The public snapshot omits the sign-in state below a temporary limit.
        vapor_providers::mission_routing::local_catalogs(
            &self.accounts().await,
            Some(self.host_id()),
            &crate::state::local_hostname(),
        )
        .into_iter()
        .cloned()
        .collect()
    }

    pub(crate) async fn ready_catalog_accounts(&self) -> Vec<AccountRecord> {
        let mut accounts = self.catalog_accounts().await;
        let now = Self::now_secs();
        accounts.retain(|a| crate::trail::local_ready(a, self.host_id(), now));
        accounts
    }

    /// Read both parts of the preview under the same version of the family orders.
    pub(crate) async fn model_preview(
        &self,
        cwd: PathBuf,
        class: WorkClass,
    ) -> Result<RoutePreview, String> {
        let accounts = self.catalog_accounts().await;
        let scoped = self.scoped_snapshot().await;
        let orders = scoped.as_ref().map(|s| s.preferences.clone());
        #[cfg(test)]
        if let Some(fake) = self.scoped_notes().fake_routes.lock().unwrap().clone() {
            return Ok(RoutePreview {
                routes: fake(class, orders.as_ref()).unwrap_or_default(),
                waiting: Vec::new(),
            });
        }
        let home = self.effective_home_dir();
        crate::blocking::run(move || {
            vapor_providers::mission_routing::preview(
                &home,
                &cwd,
                class,
                &accounts,
                orders.as_ref(),
            )
            .unwrap_or_default()
        })
        .await
        .map_err(|e| e.to_string())
    }

    /// Recheck eligible models for admission, modulating family preferences
    /// under pool fuel pressure. Return the settings version used for selection.
    pub(crate) async fn model_routes_under_pressure(
        &self,
        cwd: PathBuf,
        class: WorkClass,
        accounts: Vec<AccountRecord>,
        pressure: vapor_proto::FuelPressureBand,
    ) -> Result<(Result<Vec<ModelRoute>, String>, Option<Arc<Snapshot>>), String> {
        let scoped = self.scoped_snapshot().await;
        let base_orders = scoped.as_ref().map(|s| s.preferences.clone());
        #[cfg(test)]
        if let Some(fake) = self.scoped_notes().fake_routes.lock().unwrap().clone() {
            let orders = if pressure == vapor_proto::FuelPressureBand::Abundant {
                base_orders
            } else {
                let prefs = base_orders.unwrap_or_default();
                let modulated = vapor_core::fuel_governor::modulate_family_order(
                    prefs.order(class),
                    class,
                    pressure,
                );
                Some(vapor_core::mission_routing::MissionRoutingPreferences::fixed_order(modulated))
            };
            return Ok((fake(class, orders.as_ref()), scoped));
        }
        let home = self.effective_home_dir();
        let routes = crate::blocking::run(move || {
            let orders = if pressure == vapor_proto::FuelPressureBand::Abundant {
                base_orders
            } else {
                let prefs = match base_orders {
                    Some(prefs) => prefs,
                    None => vapor_providers::mission_routing::load_preferences(&home)
                        .unwrap_or_default(),
                };
                let modulated = vapor_core::fuel_governor::modulate_family_order(
                    prefs.order(class),
                    class,
                    pressure,
                );
                Some(vapor_core::mission_routing::MissionRoutingPreferences::fixed_order(modulated))
            };
            // A preview can predate a newly available family or a withdrawn release.
            // Recheck before picking a provider, then retain the native update retry.
            let prefs = match &orders {
                Some(prefs) => prefs,
                None => &vapor_providers::mission_routing::load_preferences(&home)?,
            };
            let routes = vapor_providers::mission_routing::resolve_for_admission(
                &home, &cwd, class, &accounts, prefs,
            );
            if routes.as_ref().is_ok_and(|r| !r.is_empty()) {
                return routes;
            }
            vapor_providers::mission_routing::resolve_ordered(
                &home,
                &cwd,
                class,
                &accounts,
                true,
                orders.as_ref(),
            )
        })
        .await
        .map_err(|e| e.to_string())?;
        Ok((routes, scoped))
    }

    fn note_fallback(&self, why: Fallback) {
        let mut last = self
            .scoped_notes()
            .fallback
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if last.as_ref() != Some(&why) {
            eprintln!(
                "vapord: routing.scoped: reading the settings files instead of the global definition: {}: {}",
                why.shown, why.detail
            );
            *last = Some(why);
        }
    }
}

#[cfg(test)]
mod scenario_tests;

#[cfg(test)]
mod tests {
    use super::*;

    // spec[ref routing.router.single] A preview is advisory even for an unpinned Mission.
    #[tokio::test]
    #[ignore = "after the timed run: re-runs this binary as a child (scripts/long-tests.sh)"]
    async fn mission_selection_uses_the_release_available_after_preview() {
        use vapor_proto::{AccountId, AccountReadiness, ProviderKind};
        const HOME: &str = "VAPOR_TEST_MISSION_CATALOG_HOME";
        let Some(root) = std::env::var_os(HOME).map(PathBuf::from) else {
            let dir = tempfile::tempdir().unwrap();
            vapor_test_support::write_executable(
                dir.path().join("agy"),
                r#"#!/bin/sh
[ "$1" = models ] || exit 2
if [ -f "$HOME/new" ]; then
    printf 'gemini-11-carbon-high\tCarbon\n'
else
    printf 'gemini-9-neon-high\tNeon\n'
fi
"#,
                0o700,
            );
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "scoped_settings::tests::mission_selection_uses_the_release_available_after_preview",
                    "--include-ignored",
                    "--nocapture",
                ])
                .env("HOME", dir.path())
                .env(HOME, dir.path())
                .env("PATH", dir.path())
                .env_remove("VAPOR_AGY_BIN")
                .env_remove("OH_AGY_BIN")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout} {}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };
        let profile = root.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&profile).unwrap();
        let state = DaemonState::new(Default::default(), None, None)
            .with_home_dir(root.clone())
            .with_plugins(crate::plugins::PluginRegistry::load_from_dir(
                &root.join("none"),
            ));
        let account = AccountRecord {
            id: AccountId("antigravity:local".into()),
            label: "fixture".into(),
            provider: ProviderKind::Antigravity,
            host_id: None,
            pinned_host: None,
            config_dir: Some(profile.to_string_lossy().to_string()),
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
            facets: BTreeMap::new(),
        };
        let admit_neon = || {
            crate::model_dispatch::admit(
                &state,
                root.clone(),
                WorkClass::Taste,
                vapor_proto::dispatch::ModelChoice::Neon,
                None,
                None,
            )
        };
        state.ledger().write().await.upsert_account(account.clone());
        assert!(admit_neon().await.is_ok());
        let preview = state
            .model_preview(root.clone(), WorkClass::Taste)
            .await
            .unwrap();
        assert_eq!(preview.routes[0].model, "gemini-9-neon-high");
        let mut active = account.clone();
        active.id = AccountId("antigravity:named".into());
        active.facets.insert(
            vapor_proto::EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({"state":"active"}),
        );
        active.readiness = AccountReadiness::Held {
            reason: "manual".into(),
        };
        state.ledger().write().await.upsert_account(active.clone());
        let preview = state
            .model_preview(root.clone(), WorkClass::Taste)
            .await
            .unwrap();
        assert!(preview.routes.is_empty() && preview.waiting.is_empty());
        assert!(
            admit_neon().await.is_err(),
            "a legacy alias bypassed the held login"
        );
        assert!(state.ready_catalog_accounts().await.is_empty());
        active.readiness = AccountReadiness::Ready;
        state.ledger().write().await.upsert_account(active.clone());
        let ready = state.ready_catalog_accounts().await;
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].id, active.id);
        assert!(admit_neon().await.is_ok());
        std::fs::write(root.join("new"), "").unwrap();
        let (routes, _) = state
            .model_routes_under_pressure(
                root,
                WorkClass::Taste,
                ready,
                vapor_proto::FuelPressureBand::Abundant,
            )
            .await
            .unwrap();
        assert_eq!(routes.unwrap()[0].model, "gemini-11-carbon-high");
    }

    #[test]
    fn the_switch_is_off_unless_turned_on() {
        for (value, on) in [
            (None, false),
            (Some(""), false),
            (Some("0"), false),
            (Some("off"), false),
            (Some("maybe"), false),
            (Some("1"), true),
            (Some(" On "), true),
            (Some("TRUE"), true),
            (Some("yes"), true),
        ] {
            assert_eq!(enabled(value), on, "{value:?}");
        }
    }
}
