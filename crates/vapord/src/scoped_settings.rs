//! The `routing.scoped` switch: placement and the model route read the global
//! definition's resolved settings instead of today's files.
//!
//! Off (the default), nothing here runs and the daemon reads `routing.toml` (or
//! `routing.json`) and `mission-routing.json` as it always has. On, each read of
//! routing settings first carries today's three files into the global definition in
//! `vapor.db`: seeded on first use, and appended as a new version whenever the files
//! change while every version so far came from them. Placement and the model route then
//! read the definition's resolved settings. If the files hold a value no setting carries
//! unchanged, the seeding refuses, names the file and key, and this read falls back to
//! the files.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use vapor_core::RoutingConfig;
use vapor_core::mission_routing::MissionRoutingPreferences;
use vapor_core::settings::{self, Layer, TodayApprovals, TodayConfig};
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
    let mission_routing = vapor_providers::mission_routing::preference_path(home)
        .symlink_metadata()
        .is_ok()
        .then(|| vapor_providers::mission_routing::load_preferences(home));
    let approvals = match std::fs::read_to_string(home.join(".config/vapor/approvals.json")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(Err(e.to_string())),
        Ok(text) => Some(serde_json::from_str::<TodayApprovals>(&text).map_err(|e| e.to_string())),
    };
    Files {
        routing: crate::state::load_routing_config(home).1,
        mission_routing,
        approvals,
    }
}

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
        let set_by: BTreeMap<&str, Layer> = keys
            .iter()
            .filter_map(|k| self.set_by.get(*k).map(|l| (*k, *l)))
            .collect();
        json!({"config": {"global": self.global}, "set_by": set_by})
    }
}

/// The switch and the last snapshot.
#[derive(Default)]
pub(crate) struct ScopedNotes {
    on: AtomicBool,
    snapshot: Mutex<Option<Arc<Snapshot>>>,
    /// The last refusal written to the log, so one is not repeated on every dispatch.
    refused: Mutex<Option<String>>,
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

fn seed(files: &Files) -> Result<settings::SeededGlobal, String> {
    let mission_routing = match &files.mission_routing {
        // Today's model route stops on a file it cannot read: so does the seeding, and
        // the read falls back to the file, which gives today's error.
        Some(Err(e)) => return Err(format!("mission_routing: the file cannot be used ({e})")),
        Some(Ok(prefs)) => Some(prefs),
        None => None,
    };
    let approvals = files
        .approvals
        .as_ref()
        .map(|r| r.as_ref().map_err(String::as_str));
    settings::seed_global(&TodayConfig {
        routing: Some(&files.routing),
        mission_routing,
        approvals,
    })
    .map_err(|r| r.to_string())
}

/// Carries the files into the global definition when they changed and every version so
/// far came from them, then reads the newest version.
fn sync(db: &VaporStore, files: Files, now: u64) -> Result<Snapshot, String> {
    let seeded = seed(&files)?;
    let mut head = db.definition_head(GLOBAL_OWNER)?;
    for _ in 0..3 {
        let carry = match &head {
            None => true,
            Some(h) => h.cause == SEEDED_CAUSE && h.body != seeded.bytes,
        };
        if !carry {
            break;
        }
        let diff = head
            .as_ref()
            .and_then(|h| serde_json::from_slice::<Value>(&h.body).ok())
            .map(|before| settings::json_patch(&before, &seeded.document).to_string())
            .filter(|d| d.len() <= settings::MAX_DIFF_BYTES);
        let appended = db.definition_append(&NewDefinitionVersion {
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
        })?;
        head = match appended {
            Some(written) => Some(written),
            // Another writer moved the head: read it and decide again.
            None => db.definition_head(GLOBAL_OWNER)?,
        };
    }
    let head = head.ok_or("the global definition could not be written")?;
    let document: Value = serde_json::from_slice(&head.body).map_err(|e| e.to_string())?;
    let resolved = settings::resolve_global(&document);
    let mut keys: Vec<&str> = settings::PLACEMENT_KEYS.to_vec();
    keys.push(settings::CLASS_ORDERS_KEY);
    Ok(Snapshot {
        files,
        global: head.hash,
        placement: settings::placement(&resolved)?,
        preferences: settings::class_orders(&resolved)?,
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

    /// The settings placement and the model route read, from the global definition, or
    /// `None` while the switch is off or when the seeding refused, in which case the
    /// caller reads the files as it always has. Blocking: reads files and the store.
    pub(crate) fn scoped_snapshot_blocking(&self, home: &Path) -> Option<Arc<Snapshot>> {
        if !self.routing_scoped() {
            return None;
        }
        let notes = self.scoped_notes();
        let files = read_files(home);
        let db = match self.vapor_store() {
            Ok(db) => db,
            Err(e) => {
                self.log_refusal(format!("the store is unavailable: {e}"));
                return None;
            }
        };
        let mut slot = notes.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = slot.as_ref()
            && cached.files == files
            && db
                .definition_head(GLOBAL_OWNER)
                .ok()
                .flatten()
                .is_some_and(|h| h.hash == cached.global)
        {
            return Some(Arc::clone(cached));
        }
        match sync(&db, files, Self::now_secs()) {
            Ok(snapshot) => {
                let snapshot = Arc::new(snapshot);
                *slot = Some(Arc::clone(&snapshot));
                *notes.refused.lock().unwrap_or_else(|e| e.into_inner()) = None;
                Some(snapshot)
            }
            Err(why) => {
                *slot = None;
                drop(slot);
                self.log_refusal(why);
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

    fn log_refusal(&self, why: String) {
        let mut last = self
            .scoped_notes()
            .refused
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if last.as_deref() != Some(why.as_str()) {
            eprintln!(
                "vapord: routing.scoped: reading the settings files instead of the global definition: {why}"
            );
            *last = Some(why);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
