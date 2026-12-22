// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Finds the accounts and models that can run a session. The `routing.scoped` switch
//! that lived here is gone, so its names answer as though it is off.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;
use vapor_core::RoutingConfig;
use vapor_core::mission_routing::MissionRoutingPreferences;
use vapor_core::settings;
use vapor_proto::AccountRecord;
use vapor_proto::missions::WorkClass;
use vapor_providers::mission_routing::{ModelRoute, RoutePreview};

use crate::state::DaemonState;

pub const ROUTING_SCOPED_FEATURE: &str = "routing.scoped";

/// The facet on a session record that says which settings its routing read.
pub(crate) const SETTINGS_FACET: &str = "vapor.settings";

pub(crate) fn enabled(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

/// Never made. Callers still name it.
#[derive(Debug)]
pub(crate) struct Snapshot {
    pub(crate) placement: RoutingConfig,
    pub(crate) preferences: MissionRoutingPreferences,
}

impl Snapshot {
    pub(crate) fn record(&self, _keys: &[&str]) -> Value {
        Value::Null
    }
}

pub(crate) fn resolved_definition(_body: &[u8]) -> Result<settings::Resolved, String> {
    Err("scoped settings were removed".into())
}

#[derive(Default)]
pub(crate) struct ScopedNotes;

impl ScopedNotes {
    pub(crate) fn from_env() -> Self {
        Self
    }
}

impl DaemonState {
    pub fn routing_scoped(&self) -> bool {
        false
    }

    pub(crate) fn routing_scoped_fallback(&self) -> Option<String> {
        None
    }

    pub(crate) async fn scoped_snapshot(&self) -> Option<Arc<Snapshot>> {
        None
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    // A preview is advisory even for an unpinned Mission.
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
